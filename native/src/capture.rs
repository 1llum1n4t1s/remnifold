//! Local transcript capture. Persisted v2 identities deliberately use JavaScript UTF-16 slices.
use crate::common::{
    self, Config, compile_regex, get_project_context, re, sha256, text, truncate_utf16,
};
use anyhow::{Result, bail};
use regex::Regex;
use serde_json::{Value, json};
use std::{
    collections::{BTreeSet, HashMap},
    fs,
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
    sync::{LazyLock, OnceLock},
    time::{Duration, Instant, SystemTime},
};

#[derive(Debug)]
pub struct CaptureFailure(pub &'static str);
impl std::fmt::Display for CaptureFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}
impl std::error::Error for CaptureFailure {}
fn stage<T>(code: &'static str, result: Result<T>) -> Result<T> {
    result.map_err(|e| {
        if e.downcast_ref::<CaptureFailure>().is_some() {
            e
        } else {
            anyhow::Error::new(CaptureFailure(code))
        }
    })
}
pub fn failure_message(error: &anyhow::Error) -> String {
    let (s, c, a) = match error.downcast_ref::<CaptureFailure>().map(|e| e.0) {
        Some("configuration") => ("configuration", "invalid", "repair-required"),
        Some("transcript") => ("transcript", "unavailable", "repair-required"),
        Some("receipt-read") => ("receipt", "read-failed", "repair-required"),
        Some("receipt-invalid") => ("receipt", "invalid", "repair-required"),
        Some("receipt-write") => ("receipt", "write-failed", "repair-required"),
        Some("transport") => ("transport", "request-failed", "retry-or-repair"),
        Some("acknowledgement") => ("transport", "invalid-acknowledgement", "retry-or-repair"),
        Some("payload") => ("payload", "invalid", "repair-required"),
        _ => ("capture", "unknown", "retry-or-repair"),
    };
    format!(
        "Remnifold capture failed; unacknowledged records will be retried. [stage={s}; cause={c}; action={a}]\n"
    )
}
fn strip_tag(s: &str, tag: &str) -> String {
    static TAGS: LazyLock<HashMap<&'static str, OnceLock<Regex>>> = LazyLock::new(|| {
        [
            "recommended_plugins",
            "environment_context",
            "codex_internal_context",
            "remnifold-context",
            "remnifold-recall",
            "remnifold-index",
            "kagayoi-memory-context",
            "kagayoi-memory-recall",
            "kagayoi-memory-index",
            "supermemory-context",
            "supermemory-recall",
            "supermemory-index",
            "system-reminder",
            "supermemory-containers",
            "image",
        ]
        .into_iter()
        .map(|tag| (tag, OnceLock::new()))
        .collect()
    });
    TAGS[tag]
        .get_or_init(|| {
            compile_regex(&format!(
                r"(?is)<{}\b[^>]*>.*?</{}\s*>",
                regex::escape(tag),
                regex::escape(tag)
            ))
        })
        .replace_all(s, "")
        .into_owned()
}

pub fn clean_user_request(value: &str) -> String {
    let mut s = value.replace("\r\n", "\n").trim().to_string();
    let agents = re!(r"(?i)^# AGENTS\.md instructions(?: for [^\n]*)?\s*\n");
    if agents.is_match(&s) {
        return String::new();
    }
    for tag in [
        "recommended_plugins",
        "environment_context",
        "codex_internal_context",
        "remnifold-context",
        "remnifold-recall",
        "remnifold-index",
        "kagayoi-memory-context",
        "kagayoi-memory-recall",
        "kagayoi-memory-index",
        "supermemory-context",
        "supermemory-recall",
        "supermemory-index",
        "system-reminder",
    ] {
        s = strip_tag(&s, tag)
    }
    let mut blocks = Vec::new();
    let mut had = false;
    s = re!(r"(?is)<response-annotations\b[^>]*>(.*?)</response-annotations>")
        .replace_all(&s, |c: &regex::Captures| {
            had = true;
            if let Ok(Value::Array(rows)) = serde_json::from_str::<Value>(&c[1]) {
                for row in rows {
                    let reference = text(&row["text"]).trim();
                    let comment = text(&row["annotation"]).trim();
                    if reference.is_empty() && comment.is_empty() {
                        continue;
                    }
                    let mut parts = vec![format!(
                        "### Feedback on earlier response {}",
                        blocks.len() + 1
                    )];
                    if !reference.is_empty() {
                        parts.push(format!("Referenced assistant response:\n{reference}"))
                    }
                    if !comment.is_empty() {
                        parts.push(format!("User comment:\n{comment}"))
                    }
                    blocks.push(parts.join("\n\n"));
                }
            }
            String::new()
        })
        .into_owned();
    s = re!(r"(?s)\[SUPERMEMORY CONTAINERS\].*?\[END SUPERMEMORY CONTAINERS\]")
        .replace_all(&s, "")
        .into_owned();
    s = strip_tag(&s, "supermemory-containers").trim().to_string();
    if agents.is_match(&s) {
        return String::new();
    }
    if let Some(i) = s.find("## My request:") {
        if had
            || s.starts_with("## Referenced chats with Codex:")
            || s.starts_with("# Files mentioned by the user:")
        {
            s = s[i + 14..].trim().to_string()
        }
    }
    s = strip_tag(&s, "image").trim().to_string();
    if !s.is_empty() {
        blocks.push(if blocks.is_empty() {
            s
        } else {
            format!("### Current user request\n{s}")
        })
    }
    blocks.join("\n\n").trim().to_string()
}

#[derive(Clone, Debug)]
struct Edit {
    start: usize,
    end: usize,
    value: String,
}
fn add_edit(edits: &mut Vec<Edit>, mut start: usize, mut end: usize, value: String) {
    let overlaps: Vec<_> = edits
        .iter()
        .filter(|e| start < e.end && end > e.start)
        .cloned()
        .collect();
    if !overlaps.is_empty() {
        if !value.is_empty() || overlaps.iter().any(|e| !e.value.is_empty()) {
            return;
        }
        for e in &overlaps {
            start = start.min(e.start);
            end = end.max(e.end)
        }
        edits.retain(|e| {
            !overlaps
                .iter()
                .any(|o| o.start == e.start && o.end == e.end)
        });
    }
    edits.push(Edit { start, end, value });
}
fn projection_edits(s: &str, keep: bool) -> Vec<Edit> {
    let mut edits: Vec<Edit> = vec![];
    let mut add = |pattern: &Regex, replacement: Option<&str>| {
        for c in pattern.captures_iter(s) {
            let m = c.get(0).unwrap();
            let value = replacement
                .map(|_| format!("${}", &c[1]))
                .unwrap_or_default();
            add_edit(&mut edits, m.start(), m.end(), value);
        }
    };
    add(
        re!(r"(?is)<skill\b[^>]*>\s*<name>[^<]+</name>\s*<path>[^<]+</path>.*?</skill\s*>"),
        None,
    );
    add(
        re!(
            r#"(?is)<in-app-browser-context\b[^>]*\bsource\s*=\s*["']ambient-ui-state["'][^>]*>.*?</in-app-browser-context\s*>"#
        ),
        None,
    );
    add(
        re!(r"(?is)<external_codex_apps_open_page\b[^>]*>.*?</external_codex_apps_open_page\s*>"),
        None,
    );
    add(
        re!(r"(?i)\[\$([A-Za-z0-9_:-]+)\]\([^\r\n)]*\bSKILL\.md(?:[?#][^\r\n)]*)?\)"),
        if keep { Some("") } else { None },
    );
    if !keep {
        for c in
            re!(r"(?is)<skill\b[^>]*>\s*<name>([A-Za-z0-9_:-]+)</name>\s*<path>").captures_iter(s)
        {
            // Preserve whitespace after the invocation, just as the original zero-width assertion does.
            let p = format!(r"(?im)^[ \t]*[$/]{}(?:\s|$)", regex::escape(&c[1]));
            for m in compile_regex(&p).find_iter(s) {
                let mut end = m.end();
                if let Some(ch) = m.as_str().chars().last() {
                    if ch.is_whitespace() {
                        end -= ch.len_utf8()
                    }
                }
                add_edit(&mut edits, m.start(), end, String::new())
            }
        }
    }
    edits.sort_by_key(|e| e.start);
    edits
}
fn project_slice(s: &str, start: usize, end: usize, edits: &[Edit]) -> String {
    let mut out = String::new();
    let mut cursor = start;
    for e in edits {
        if e.end <= start || e.start >= end {
            continue;
        }
        out.push_str(&s[cursor..cursor.max(e.start)]);
        if e.start >= start {
            out.push_str(&e.value)
        }
        cursor = cursor.max(end.min(e.end));
    }
    out.push_str(&s[cursor..end]);
    out
}
pub fn project_request_text(value: &str, keep_invocation: bool) -> String {
    project_slice(
        value,
        0,
        value.len(),
        &projection_edits(value, keep_invocation),
    )
}
pub fn project_document_content(value: &str) -> String {
    let Some(m) = re!(r"(?m)^### User request\s*\n").find(value) else {
        return value.to_string();
    };
    let start = m.end();
    let end = re!(r"(?m)^### Final assistant response\s*$")
        .find(&value[start..])
        .map(|m| start + m.start())
        .unwrap_or(value.len());
    format!(
        "{}{}{}",
        &value[..start],
        project_request_text(&value[start..end], true),
        &value[end..]
    )
}

// 伏せ済みの値（`[REDACTED]`、`Bearer [REDACTED]`、`Basic [REDACTED]`）。再び数えない。
fn is_redacted_value(value: &str) -> bool {
    let rest = value
        .split_once([' ', '\t'])
        .filter(|(scheme, _)| scheme.eq_ignore_ascii_case("bearer") || scheme.eq_ignore_ascii_case("basic"))
        .map_or(value, |(_, rest)| rest.trim_start_matches([' ', '\t']));
    matches!(rest, "[REDACTED]" | "\"[REDACTED]\"" | "'[REDACTED]'")
}

// クエリの秘密値。`#` を区切りにせず（`password=pa#ss` の `#ss` も値）、`&` と空白だけで終える。
// 先頭の Bearer・Basic（同一行）は値に含める。`include_quoted` が偽なら、引用符・バッククォートで
// 始まる値は代入の規則に任せる。真なら補助として、代入の規則が取りこぼした値（閉じない引用など）も伏せる。
fn redact_query_values(s: &str, include_quoted: bool, count: &mut usize) -> String {
    let re = if !include_quoted {
        re!(r#"(?i)([?&](?:[a-z0-9]+[_-])*(?:api[_-]?key|api[_-]?token|access[_-]?key|access[_-]?token|refresh[_-]?token|authorization|auth[_-]?token|client[_-]?secret|secret|password|private[_-]?key|token)=)((?:(?:Bearer|Basic)[ \t]+)?[^&\s"'`][^&\s]*)"#)
    } else {
        re!(r#"(?i)([?&](?:[a-z0-9]+[_-])*(?:api[_-]?key|api[_-]?token|access[_-]?key|access[_-]?token|refresh[_-]?token|authorization|auth[_-]?token|client[_-]?secret|secret|password|private[_-]?key|token)=)((?:(?:Bearer|Basic)[ \t]+)?[^&\s]+)"#)
    };
    re.replace_all(s, |c: &regex::Captures| {
        if is_redacted_value(&c[2]) {
            return c[0].to_string();
        }
        *count += 1;
        format!("{}[REDACTED]", &c[1])
    })
    .into_owned()
}

pub fn sanitize_text(value: &str, secrets: &[&str], count: &mut usize) -> String {
    let mut s = re!(r"(?is)<private>.*?</private>")
        .replace_all(value, |_: &regex::Captures| {
            *count += 1;
            "[REDACTED]"
        })
        .into_owned();
    s = strip_tag(&s, "system-reminder");
    s=re!(r"(?is)<(?:remnifold|kagayoi-memory|supermemory)-context>.*?</(?:remnifold|kagayoi-memory|supermemory)-context>").replace_all(&s,"").into_owned();
    s = s.replace("\r\n", "\n").trim().to_string();
    for secret in secrets {
        if !secret.is_empty() && s.contains(secret) {
            s = s.replace(secret, "[REDACTED]");
            *count += 1
        }
    }
    static PATTERNS: LazyLock<[(Regex, &str); 2]> = LazyLock::new(|| {
        [
            (
                compile_regex(
                    r"(?s)-----BEGIN(?: [A-Z0-9]+)? PRIVATE KEY-----.*?-----END(?: [A-Z0-9]+)? PRIVATE KEY-----",
                ),
                "[REDACTED]",
            ),
            (
                compile_regex(r"(?i)\bBearer\s+[A-Za-z0-9._~+/=-]{12,}\b"),
                "Bearer [REDACTED]",
            ),
        ]
    });
    for (pattern, r) in PATTERNS.iter() {
        s = pattern
            .replace_all(&s, |_: &regex::Captures| {
                *count += 1;
                (*r).to_string()
            })
            .into_owned()
    }
    static ASSIGNMENTS: LazyLock<[fancy_regex::Regex; 3]> = LazyLock::new(|| {
        let name = r"(?:[a-z0-9]+[_-])*(?:api[_-]?key|api[_-]?token|access[_-]?key|access[_-]?token|refresh[_-]?token|authorization|auth[_-]?token|client[_-]?secret|secret|password|private[_-]?key|token)";
        // 非引用の値は、先頭の認証方式（Bearer・Basic）を含めて 1 つの値として伏せる。
        // 引用符で始まり閉じない値は、行末まで（改行の手前まで）を 1 つの値として伏せる（最後の選択肢）。
        let quoted = r#"(?:"((?:\\[\s\S]|[^"\\])*)"|'((?:\\[\s\S]|''|[^'\\])*)'|((?:(?:Bearer|Basic)[ \t]+)?(?:\[REDACTED\]|[^\s,"'`}\]\)]+))|(["'`][^\n]+))"#;
        let shell = r#"(?:"((?:\\[\s\S]|\x60[\s\S]|[^"\\\x60])*)"|'((?:\\[\s\S]|''|[^'\\])*)'|((?:(?:Bearer|Basic)[ \t]+)?(?:\[REDACTED\]|[^\s,"'`}\]\)]+))|(["'`][^\n]+))"#;
        [
            (format!(r#"(?<![A-Za-z0-9_-])(["'])({name})\1"#), quoted),
            (
                format!(r#"(?<![A-Za-z0-9_"'-])(?<!\$env:)()({name})"#),
                quoted,
            ),
            (format!(r"(?<=\$env:)()({name})"), shell),
        ]
        .map(|(prefix, val)| {
            fancy_regex::Regex::new(&format!("(?i){prefix}(\\s*[:=]\\s*){val}")).unwrap()
        })
    });
    // URL のクエリは代入より先に処理し、秘密値だけを伏せて後続のパラメーターを残す。
    // 値が引用符で始まるものは、引用を扱う代入の規則に任せる（取りこぼしは下の補助の規則が伏せる）。
    s = redact_query_values(&s, false, count);
    for pattern in ASSIGNMENTS.iter() {
        s = pattern
            .replace_all(&s, |c: &fancy_regex::Captures<str>| {
                let q = if c.get(4).is_some() {
                    "\""
                } else if c.get(5).is_some() {
                    "'"
                } else {
                    ""
                };
                let value = c.get(4).or(c.get(5)).or(c.get(6)).or(c.get(7)).unwrap().as_str();
                if is_redacted_value(value) {
                    return c.get(0).unwrap().as_str().to_string();
                }
                *count += 1;
                format!("{}{}{}{}{}[REDACTED]{}", &c[1], &c[2], &c[1], &c[3], q, q)
            })
            .into_owned();
    }
    // 補助: 閉じない引用やバッククォートで始まる値など、代入の規則に当たらなかったクエリ値を伏せる。
    s = redact_query_values(&s, true, count);
    s=re!(r"\b(?:sk-(?:proj-)?[A-Za-z0-9_-]{16,}|sm_[A-Za-z0-9_-]{16,}|gh[pousr]_[A-Za-z0-9_-]{16,}|github_pat_[A-Za-z0-9_]{16,}|xox[baprs]-[A-Za-z0-9-]{10,}|AIza[A-Za-z0-9_-]{20,})\b").replace_all(&s,|_:&regex::Captures|{*count+=1;"[REDACTED]"}).into_owned();
    s.trim().to_string()
}

#[derive(Clone, Debug)]
pub struct Candidate {
    pub file_path: PathBuf,
    pub meta: Value,
    pub size: u64,
    pub modified: SystemTime,
    pub recent: bool,
}
#[derive(Clone, Debug)]
pub struct Turn {
    pub user: String,
    pub assistant: String,
    pub source_timestamp: String,
}
#[derive(Debug)]
pub struct Transcript {
    pub turns: Vec<Turn>,
    pub redactions: usize,
}
pub fn list_jsonl_files(directory: &Path) -> Result<Vec<PathBuf>> {
    if !directory.exists() {
        return Ok(vec![]);
    }
    let mut pending = vec![directory.to_path_buf()];
    let mut files = vec![];
    while let Some(dir) = pending.pop() {
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let ty = entry.file_type()?;
            if ty.is_dir() {
                pending.push(entry.path())
            } else if ty.is_file() && entry.path().extension().is_some_and(|e| e == "jsonl") {
                files.push(entry.path())
            }
        }
    }
    Ok(files)
}
pub fn read_session_meta(path: &Path) -> Result<Option<Value>> {
    for line in BufReader::new(fs::File::open(path)?).lines() {
        let line = line?;
        if !line.contains("session_meta") {
            continue;
        }
        let Ok(row) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if row["type"] != "session_meta" || !row["payload"].is_object() {
            continue;
        }
        let p = &row["payload"];
        let id = text(&p["id"]).trim();
        if id.is_empty() {
            return Ok(None);
        }
        let root = text(&p["session_id"]).trim();
        let parent = text(&p["parent_thread_id"]).trim();
        let agent = text(&p["agent_path"]).trim();
        return Ok(Some(
            json!({"id":id,"rootSessionId":if root.is_empty(){id}else{root},"parentThreadId":parent,"agentRole":text(&p["agent_role"]).trim(),"timestamp":text(&p["timestamp"]),"isSubagent":!parent.is_empty()||(!agent.is_empty()&&agent!="/root")||(!root.is_empty()&&id!=root),"cwd":text(&p["cwd"])}),
        ));
    }
    Ok(None)
}
pub fn choose_candidates(
    files: &[PathBuf],
    root_only: bool,
) -> Result<(Vec<Candidate>, usize, usize)> {
    let mut grouped: HashMap<String, Candidate> = HashMap::new();
    let mut eligible = 0;
    for file in files {
        let Some(meta) = read_session_meta(file)? else {
            continue;
        };
        if root_only && meta["isSubagent"] == true {
            continue;
        }
        let stat = fs::metadata(file)?;
        let modified = stat.modified()?;
        let recent = SystemTime::now()
            .duration_since(modified)
            .unwrap_or_default()
            < Duration::from_secs(600);
        eligible += 1;
        let c = Candidate {
            file_path: file.clone(),
            meta,
            size: stat.len(),
            modified,
            recent,
        };
        let id = text(&c.meta["id"]).to_string();
        if let Some(old) = grouped.get_mut(&id) {
            let active = old.recent || c.recent;
            if c.size > old.size || (c.size == old.size && c.modified > old.modified) {
                *old = c
            }
            old.recent = active
        } else {
            grouped.insert(id, c);
        }
    }
    let mut rows: Vec<_> = grouped.into_values().collect();
    rows.sort_by(|a, b| {
        text(&a.meta["timestamp"])
            .cmp(text(&b.meta["timestamp"]))
            .then(text(&a.meta["id"]).cmp(text(&b.meta["id"])))
    });
    let duplicates = eligible - rows.len();
    let recent = rows.iter().filter(|r| r.recent).count();
    Ok((rows, duplicates, recent))
}
fn extract_blocks(value: &Value, kind: &str) -> String {
    if let Some(s) = value.as_str() {
        return s.to_string();
    }
    value
        .as_array()
        .map(|rows| {
            rows.iter()
                .filter(|r| r["type"] == kind && r["text"].is_string())
                .map(|r| text(&r["text"]))
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default()
}
pub fn parse_task_transcript(path: &Path, secrets: &[&str]) -> Result<Transcript> {
    parse_transcript_reader(BufReader::new(fs::File::open(path)?), secrets)
}
fn parse_transcript_reader(reader: impl BufRead, secrets: &[&str]) -> Result<Transcript> {
    let mut turns: Vec<Turn> = vec![];
    let mut count = 0;
    let mut previous: Option<(bool, String, usize)> = None;
    for (line_index, line) in reader.lines().enumerate() {
        let line = line?;
        let Ok(row) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let p = &row["payload"];
        let final_output = if !text(&p["phase"]).is_empty() {
            p["phase"] == "final_answer"
        } else {
            text(&p["channel"]).is_empty() || p["channel"] == "final"
        };
        let (user, raw) = match (text(&row["type"]), text(&p["type"]), text(&p["role"])) {
            ("event_msg", "user_message", _) if p["message"].is_string() => {
                (true, text(&p["message"]).to_string())
            }
            ("event_msg", "assistant_output_text", _) if p["text"].is_string() && final_output => {
                (false, text(&p["text"]).to_string())
            }
            ("response_item", _, "user") => (true, extract_blocks(&p["content"], "input_text")),
            ("response_item", _, "assistant") if final_output => {
                (false, extract_blocks(&p["content"], "output_text"))
            }
            _ => continue,
        };
        let content = sanitize_text(
            &if user { clean_user_request(&raw) } else { raw },
            secrets,
            &mut count,
        );
        if content.is_empty() {
            continue;
        }
        if previous
            .as_ref()
            .is_some_and(|(u, s, i)| *u == user && *s == content && line_index - i <= 5)
        {
            continue;
        }
        previous = Some((user, content.clone(), line_index));
        let timestamp = text(&row["timestamp"]).to_string();
        if user {
            if let Some(turn) = turns.last_mut().filter(|t| t.assistant.is_empty()) {
                turn.user.push_str("\n\n");
                turn.user.push_str(&content)
            } else {
                turns.push(Turn {
                    user: content,
                    assistant: String::new(),
                    source_timestamp: timestamp,
                })
            }
        } else if let Some(turn) = turns.last_mut() {
            turn.assistant = content;
            if turn.source_timestamp.is_empty() {
                turn.source_timestamp = timestamp
            }
        }
    }
    turns.retain(|t| !t.assistant.is_empty());
    Ok(Transcript {
        turns,
        redactions: count,
    })
}
fn titles(home: &Path, only_id: Option<&str>) -> Result<HashMap<String, String>> {
    let path = home.join("session_index.jsonl");
    let mut out = HashMap::new();
    if path.exists() {
        for line in BufReader::new(fs::File::open(path)?).lines() {
            let Ok(row) = serde_json::from_str::<Value>(&line?) else {
                continue;
            };
            if row["id"].is_string()
                && row["thread_name"].is_string()
                && only_id.is_none_or(|id| text(&row["id"]) == id)
            {
                out.insert(
                    text(&row["id"]).to_string(),
                    text(&row["thread_name"]).to_string(),
                );
            }
        }
    }
    Ok(out)
}

fn utf16_len(s: &str) -> usize {
    s.encode_utf16().count()
}
/// ターン文書とイベント文書で共有するタイトル導出。(伏せ字後の元タイトル, 保存用 safe_title) を返す。
fn derive_titles(transcript: &Transcript, title: &str, fallback: &str) -> (String, String) {
    let title = if title.is_empty() {
        transcript
            .turns
            .first()
            .map(|t| t.user.lines().next().unwrap_or(fallback))
            .unwrap_or(fallback)
    } else {
        title
    };
    let title = sanitize_text(title, &[], &mut 0);
    let projected = project_request_text(&title, false).trim().to_string();
    let safe_title = truncate_utf16(
        if projected.is_empty() {
            fallback
        } else {
            &projected
        },
        200,
    );
    (title, safe_title)
}
pub fn build_turn_documents(
    candidate: &Candidate,
    transcript: &Transcript,
    project: &Value,
    title: &str,
    max_chars: usize,
    container: Option<&str>,
) -> Result<Vec<Value>> {
    // Claude Code 由来の記録は出所を区別する。捕捉キーと customId の形式は共通のまま保つ
    // （サーバーは codex-turn-v2:<captureKey> の対応を検証するため）。
    let claude = candidate.meta["format"] == "claude";
    let (source, client, fallback) = if claude {
        ("claude-code", "claude-code-remnifold", "Claude Code task")
    } else {
        ("codex", "codex-kagayoi-memory", "Codex task")
    };
    let (title, safe_title) = derive_titles(transcript, title, fallback);
    let legacy_title: Vec<u16> = title.encode_utf16().take(200).collect();
    let provenance = !text(&project["containerTag"]).trim().is_empty();
    let reuse = container.is_none() && provenance;
    let container = container.filter(|s| !s.is_empty()).unwrap_or("memories");
    let mut result = vec![];
    for (i, turn) in transcript.turns.iter().enumerate() {
        let body = format!(
            "### User request\n{}\n\n### Final assistant response\n{}",
            turn.user, turn.assistant
        );
        let id = text(&candidate.meta["id"]);
        let identity = format!("{id}:{}:{}", i + 1, sha256(&body));
        let header_length = 2
            + legacy_title.len()
            + 2
            + 9
            + utf16_len(id)
            + 7
            + utf16_len(&(i + 1).to_string())
            + 2;
        let size = max_chars
            .checked_sub(header_length + 80)
            .filter(|s| *s >= 100)
            .ok_or_else(|| anyhow::anyhow!("Document size limit is too small."))?;
        let units: Vec<u16> = body.encode_utf16().collect();
        let mut edits = projection_edits(&turn.user, true);
        for e in &mut edits {
            e.start += "### User request\n".len();
            e.end += "### User request\n".len()
        }
        let mut parts = vec![];
        let mut start = 0;
        let mut cursor = body.char_indices().peekable();
        let mut consumed_units = 0;
        for offset in (0..units.len()).step_by(size) {
            let limit = (offset + size).min(units.len());
            // surrogateの途中ならその文字を次のpartへ残す。hashは旧UTF-16境界を使う。
            while let Some(&(_, ch)) = cursor.peek() {
                if consumed_units + ch.len_utf16() > limit {
                    break;
                }
                consumed_units += ch.len_utf16();
                cursor.next();
            }
            let end = cursor.peek().map(|&(index, _)| index).unwrap_or(body.len());
            let old = String::from_utf16_lossy(&units[offset..(offset + size).min(units.len())]);
            parts.push((
                project_slice(&body, start, end, &edits),
                sha256(old).chars().take(16).collect::<String>(),
            ));
            start = end;
        }
        // 通知後の続きは固定ラベルのままだと検索結果から中身が分からないので、索引の説明だけを
        // 回答由来にする。本文・identity・key には使わない。
        let continuation = turn.user == crate::claude_transcript::CONTINUATION_LABEL;
        // 直前の人の依頼が無いときはラベルのまま残す（サーバーは保存した説明から recallable を
        // 計算し直すため、短い回答だけの説明だと値が変わる）。読み取り時に本文から説明を作り直す。
        let index_request = transcript.turns[..i]
            .iter()
            .rev()
            .find(|t| continuation && t.user != crate::claude_transcript::CONTINUATION_LABEL)
            .map(|t| crate::search::continuation_index_request(&turn.assistant, &t.user))
            .filter(|s| !s.is_empty());
        // recallable などは従来どおり固定ラベルから決め、説明だけを回答由来に差し替える。
        // 待ちの後順位化は検索側が本文から判定する（サーバーは索引の項目を絞って返すため）。
        let mut memory_index = crate::search::build_memory_index(
            &safe_title,
            &turn.user,
            &turn.assistant,
            &turn.source_timestamp,
            "conversation",
        );
        if let Some(request) = &index_request {
            memory_index["description"] = crate::search::build_memory_index(
                &safe_title,
                request,
                &turn.assistant,
                &turn.source_timestamp,
                "conversation",
            )["description"]
                .clone();
        }
        for (p, (content, hash)) in parts.iter().enumerate() {
            let key = format!("{identity}:{}:{hash}", p + 1);
            let mut index = memory_index.clone();
            if re!(r"(?m)^### (?:User request|Final assistant response)\s*$")
                .replace_all(content, "")
                .trim()
                .is_empty()
            {
                index["recallable"] = json!(false);
                index["sections"] = json!([])
            }
            let mut metadata = json!({"type":"conversation","title":safe_title,"sm_scope":if provenance{"project"}else{"shared"},"sm_source":source,"sm_client":client,"sessionId":id,"rootSessionId":candidate.meta["rootSessionId"],"sessionKind":if candidate.meta["isSubagent"]==true{"subagent"}else{"root"},"turn":i+1,"part":p+1,"parts":parts.len(),"captureVersion":2,"captureKey":key,"memoryIndex":index});
            if !text(&project["projectName"]).is_empty() {
                metadata["project"] = project["projectName"].clone()
            }
            if provenance {
                metadata["sm_project_id"] = project["containerTag"].clone()
            }
            if !turn.source_timestamp.is_empty() {
                metadata["sourceTimestamp"] = json!(turn.source_timestamp)
            }
            let mut doc = json!({"customId":format!("codex-turn-v2:{key}"),"content":format!("# {safe_title}\n\n{content}"),"containerTag":container,"metadata":metadata});
            if reuse {
                doc["reuseExistingCapture"] = json!(true)
            }
            result.push(doc);
        }
    }
    Ok(result)
}

fn receipt_union(paths: &[PathBuf]) -> Result<BTreeSet<String>> {
    let mut receipts = BTreeSet::new();
    for path in paths {
        if !path.exists() {
            continue;
        }
        let data = stage("receipt-read", fs::read_to_string(path).map_err(Into::into))?;
        let rows = stage(
            "receipt-invalid",
            serde_json::from_str::<Value>(&data).map_err(Into::into),
        )?;
        let Some(rows) = rows.as_array() else {
            return Err(CaptureFailure("receipt-invalid").into());
        };
        for row in rows {
            let s = text(row);
            if s.is_empty() {
                return Err(CaptureFailure("receipt-invalid").into());
            }
            receipts.insert(s.to_string());
        }
    }
    Ok(receipts)
}
fn atomic_json(path: &Path, value: &Value) -> Result<()> {
    common::atomic_write(path, &serde_json::to_vec(value)?, true)
}
fn api(
    config: &Config,
    path: &str,
    method: &str,
    body: Option<&Value>,
    timeout_ms: u64,
) -> Result<Value> {
    common::api_with_source(
        config,
        path,
        method,
        body,
        timeout_ms,
        "codex-history-backfill",
    )
}
fn record_receipt(paths: &[PathBuf], id: &str) -> Result<()> {
    fs::create_dir_all(paths[0].parent().unwrap())?;
    let mut db = rusqlite::Connection::open(
        paths[0]
            .parent()
            .unwrap()
            .join("capture-coordination.sqlite3"),
    )?;
    db.busy_timeout(Duration::from_secs(10))?;
    db.execute_batch("CREATE TABLE IF NOT EXISTS capture_mutex (id INTEGER PRIMARY KEY CHECK (id = 1), touched_at INTEGER NOT NULL); INSERT OR IGNORE INTO capture_mutex (id, touched_at) VALUES (1, 0);")?;
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    tx.execute(
        "UPDATE capture_mutex SET touched_at = ? WHERE id = 1",
        [chrono::Utc::now().timestamp_millis()],
    )?;
    let mut receipts = receipt_union(paths)?;
    receipts.insert(id.to_string());
    atomic_json(&paths[0], &json!(receipts))?;
    tx.commit()?;
    Ok(())
}
fn find_transcript(payload: &Value, home: &Path) -> Result<Candidate> {
    let id = text(&payload["session_id"]);
    if id.is_empty() {
        bail!("Missing session ID.")
    }
    let explicit = PathBuf::from(text(&payload["transcript_path"]));
    if !explicit.as_os_str().is_empty() && explicit.exists() {
        // Codex の session_meta を持つ記録はその ID だけを信頼する。持たない記録は
        // Claude Code 形式として、同じ sessionId の本会話行があるときだけ受け付ける。
        let meta = match read_session_meta(&explicit)? {
            Some(meta) => Some(meta).filter(|m| m["id"] == id),
            None => crate::claude_transcript::read_meta(&explicit, id)?,
        }
        .ok_or_else(|| anyhow::anyhow!("Transcript session ID mismatch."))?;
        return Ok(Candidate {
            file_path: explicit,
            meta,
            size: 0,
            modified: SystemTime::UNIX_EPOCH,
            recent: false,
        });
    }
    let mut files = list_jsonl_files(&home.join("sessions"))?;
    files.extend(list_jsonl_files(&home.join("archived_sessions"))?);
    files.retain(|p| p.to_string_lossy().contains(id));
    choose_candidates(&files, false)?
        .0
        .into_iter()
        .find(|c| c.meta["id"] == id)
        .ok_or_else(|| anyhow::anyhow!("Session transcript was not found."))
}
pub fn capture(payload: &Value, config: &Config) -> Result<Value> {
    capture_within(payload, config, Duration::from_secs(90))
}
/// 保存の送信にかける時間の上限を引数にした `capture`（テストで 90 秒待たないため）。
fn capture_within(payload: &Value, config: &Config, budget: Duration) -> Result<Value> {
    let candidate = stage("transcript", find_transcript(payload, &config.codex_home))?;
    let cwd = text(&candidate.meta["cwd"]);
    let cwd = if cwd.is_empty() {
        text(&payload["cwd"])
    } else {
        cwd
    };
    if cwd.is_empty() {
        return Err(CaptureFailure("transcript").into());
    }
    let project = stage("transcript", get_project_context(Path::new(cwd)))?;
    let mut events = vec![];
    let (transcript, title) = if candidate.meta["format"] == "claude" {
        // Claude Code はタイトルを記録内の custom-title 行に持つ。
        let (transcript, title, found) = stage(
            "transcript",
            crate::claude_transcript::parse_with_events(
                &candidate.file_path,
                text(&candidate.meta["id"]),
                &[&config.api_key],
            ),
        )?;
        events = found;
        (transcript, title)
    } else {
        let transcript = stage(
            "transcript",
            parse_task_transcript(&candidate.file_path, &[&config.api_key]),
        )?;
        let titles = stage(
            "transcript",
            titles(&config.codex_home, Some(text(&candidate.meta["id"]))),
        )?;
        let title = sanitize_text(
            titles
                .get(text(&candidate.meta["id"]))
                .map(String::as_str)
                .unwrap_or(""),
            &[&config.api_key],
            &mut 0,
        );
        (transcript, title)
    };
    // ターン文書を先、イベント文書を後に送る（90秒枠でターン保存を押し出さないため）。
    let mut documents = stage(
        "transcript",
        build_turn_documents(&candidate, &transcript, &project, &title, 120_000, None),
    )?;
    let turn_count = documents.len();
    if !events.is_empty() {
        let safe_title = derive_titles(&transcript, &title, "Claude Code task").1;
        documents.extend(crate::session_events::build_documents(
            &candidate,
            &events,
            &project,
            &safe_title,
            None,
        ));
    }
    let event_count = documents.len() - turn_count;
    let state_id = sha256(format!(
        "{}:{}:{}",
        config.base_url,
        text(&project["containerTag"]),
        text(&candidate.meta["id"])
    ));
    // 書込みは Remnifold 自身の状態フォルダ（先頭）、読取りは旧来の Codex home 配下も合わせる。
    let paths: Vec<_> = config
        .roots
        .state_dirs(&config.codex_home, "capture-state")
        .into_iter()
        .map(|dir| dir.join(format!("{state_id}.json")))
        .collect();
    let receipts = receipt_union(&paths)?;
    let pending: Vec<_> = documents
        .iter()
        .filter(|d| !receipts.contains(text(&d["customId"])))
        .collect();
    let start = Instant::now();
    let mut saved = 0;
    for doc in &pending {
        if start.elapsed() >= budget {
            break;
        }
        let result = stage(
            "transport",
            api(config, "/v3/documents", "POST", Some(doc), 30_000),
        )?;
        if text(&result["id"]).is_empty() {
            return Err(CaptureFailure("acknowledgement").into());
        }
        stage(
            "receipt-write",
            record_receipt(&paths, text(&doc["customId"])),
        )?;
        saved += 1;
    }
    Ok(json!({"saved":saved,"pending":pending.len()-saved,"completedTurns":transcript.turns.len(),"events":event_count}))
}

pub fn run_import(args: &[String]) -> Result<()> {
    let mut apply = false;
    let mut root_only = false;
    let mut include_recent = false;
    let mut home = common::codex_home();
    let mut container = String::new();
    let mut limit = 0usize;
    let mut max_chars = 120_000usize;
    let mut state_path = None;
    let mut session = String::new();
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        match arg.as_str() {
            "--apply" => apply = true,
            "--root-only" => root_only = true,
            "--include-recent" => include_recent = true,
            "--codex-home"
            | "--container-tag"
            | "--limit"
            | "--max-document-chars"
            | "--state-path"
            | "--session-id" => {
                i += 1;
                let v = args
                    .get(i)
                    .filter(|v| !v.starts_with("--"))
                    .ok_or_else(|| anyhow::anyhow!("{arg} requires a value."))?;
                match arg.as_str() {
                    "--codex-home" => home = PathBuf::from(v),
                    "--container-tag" => container = v.clone(),
                    "--limit" => {
                        limit = v.parse().map_err(|_| {
                            anyhow::anyhow!("--limit must be a non-negative integer.")
                        })?
                    }
                    "--max-document-chars" => max_chars = v.parse().unwrap_or(0),
                    "--state-path" => state_path = Some(PathBuf::from(v)),
                    _ => session = v.clone(),
                }
            }
            _ => bail!("Unknown argument: {arg}"),
        }
        i += 1
    }
    if !(10_000..=180_000).contains(&max_chars) {
        bail!("--max-document-chars must be an integer from 10000 through 180000.")
    }
    let home = std::path::absolute(home)?;
    if !home.exists() {
        bail!("Codex home directory was not found.")
    }
    let config = common::load_config(Some(&home))?;
    let mut files = list_jsonl_files(&home.join("sessions"))?;
    files.extend(list_jsonl_files(&home.join("archived_sessions"))?);
    files.retain(|p| session.is_empty() || p.to_string_lossy().contains(&session));
    let (candidates, duplicates, recent) = choose_candidates(&files, root_only)?;
    let selected: Vec<_> = candidates
        .iter()
        .filter(|c| {
            (session.is_empty() || c.meta["id"] == session) && (include_recent || !c.recent)
        })
        .take(if limit == 0 { usize::MAX } else { limit })
        .collect();
    let titles = titles(&home, None)?;
    let mut planned = vec![];
    let mut turns = 0;
    let mut redactions = 0;
    // 同じ cwd の git 呼び出し（1 回で 2 プロセス）を繰り返さない。
    let mut projects: HashMap<String, Value> = HashMap::new();
    for c in &selected {
        let cwd = text(&c.meta["cwd"]);
        let project = if cwd.is_empty() {
            json!({})
        } else if let Some(project) = projects.get(cwd) {
            project.clone()
        } else {
            let project = get_project_context(Path::new(cwd))?;
            projects.insert(cwd.to_owned(), project.clone());
            project
        };
        let transcript = parse_task_transcript(&c.file_path, &[&config.api_key])?;
        turns += transcript.turns.len();
        redactions += transcript.redactions;
        let title = sanitize_text(
            titles
                .get(text(&c.meta["id"]))
                .map(String::as_str)
                .unwrap_or(""),
            &[&config.api_key],
            &mut 0,
        );
        planned.extend(build_turn_documents(
            c,
            &transcript,
            &project,
            &title,
            max_chars,
            if container.is_empty() {
                None
            } else {
                Some(&container)
            },
        )?);
    }
    let mut existing_count = 0;
    let mut keys = BTreeSet::new();
    if !planned.is_empty() {
        for page in 1..=10_001 {
            if page > 10_000 {
                bail!("Too many document-list pages.")
            }
            let response = api(
                &config,
                "/v3/documents/list",
                "POST",
                Some(&json!({"page":page,"limit":50,"projection":"capture"})),
                30_000,
            )?;
            let batch = response["documents"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            existing_count += batch.len();
            for doc in &batch {
                if doc["metadata"]["captureVersion"] == 2
                    && !text(&doc["metadata"]["captureKey"]).is_empty()
                {
                    keys.insert(text(&doc["metadata"]["captureKey"]).to_string());
                }
            }
            if response["pagination"]["totalPages"]
                .as_f64()
                .is_some_and(|p| page as f64 >= p)
                || batch.len() < 50
            {
                break;
            }
        }
    }
    let default_state = state_path.is_none();
    let state_path = std::path::absolute(
        state_path.unwrap_or_else(|| common::home_dir().join(".remnifold/history-import-v2.json")),
    )?;
    let load_state = |path: &Path| -> Result<Value> {
        if !path.exists() {
            return Ok(json!({"version":2,"documents":{}}));
        }
        let mut state: Value = serde_json::from_slice(&fs::read(path)?)
            .map_err(|_| anyhow::anyhow!("History import state is not valid JSON."))?;
        // The former JavaScript client spread an array into an object (index keys) when it read
        // its default state path; read an array that way for any path so later string-key
        // assignment never indexes an array.
        if let Some(items) = state["documents"].as_array() {
            let map: serde_json::Map<String, Value> = items
                .iter()
                .enumerate()
                .map(|(i, v)| (i.to_string(), v.clone()))
                .collect();
            state["documents"] = Value::Object(map);
        }
        if state["version"] != 2
            || (!state["documents"].is_object() && !state["documents"].is_array())
        {
            bail!("History import state has an unsupported format.")
        }
        Ok(state)
    };
    let mut state = if apply {
        load_state(&state_path)?
    } else {
        Value::Null
    };
    if apply && default_state {
        for name in [".kagayoi-memory", ".codex-supermemory"] {
            let old = load_state(&common::home_dir().join(name).join("history-import-v2.json"))?;
            if let Some(docs) = old["documents"].as_object() {
                for (k, v) in docs {
                    if state["documents"].get(k).is_none() {
                        state["documents"][k] = v.clone()
                    }
                }
            }
        }
    }
    let mut created = 0;
    let mut unchanged = 0;
    for doc in &planned {
        if keys.contains(text(&doc["metadata"]["captureKey"])) {
            unchanged += 1;
            continue;
        }
        if apply {
            let response = api(&config, "/v3/documents", "POST", Some(doc), 30_000)?;
            if text(&response["id"]).is_empty() {
                bail!("Memory API did not acknowledge the document.")
            }
            created += 1;
            let project = text(&doc["metadata"]["sm_project_id"]);
            let key = format!(
                "{}:{}",
                if project.is_empty() {
                    text(&doc["containerTag"])
                } else {
                    project
                },
                text(&doc["metadata"]["captureKey"])
            );
            state["documents"][key] = json!({"completedAt":chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis,true)});
            atomic_json(&state_path, &state)?;
        }
    }
    let root = selected
        .iter()
        .filter(|c| c.meta["isSubagent"] != true)
        .count();
    let tags: BTreeSet<_> = planned.iter().map(|d| text(&d["containerTag"])).collect();
    println!(
        "{}",
        serde_json::to_string_pretty(
            &json!({"mode":if apply{"applied"}else{"plan"},"containerTags":tags,"sourceFiles":files.len(),"duplicateTranscriptFiles":duplicates,"discoveredSessions":candidates.len(),"recentlyActiveSessions":recent,"selectedSessions":selected.len(),"rootSessions":root,"subagentSessions":selected.len()-root,"taskTurns":turns,"plannedDocuments":planned.len(),"plannedCharacters":planned.iter().map(|d|utf16_len(text(&d["content"]))).sum::<usize>(),"secretRedactions":redactions,"existingDocuments":existing_count,"existingHistoricalDocuments":keys.len(),"created":created,"updated":0,"unchanged":unchanged,"stateFile":if apply{state_path.to_string_lossy().into_owned()}else{"not created in plan mode".to_string()},"nextStep":if apply{"Run the same command again to verify idempotency."}else{"Re-run with --apply to upload the sanitized task records."}})
        )?
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn current_session_title_keeps_last_valid_match_and_reads_remaining_lines() {
        let home = std::env::temp_dir().join(format!("remnifold-titles-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&home).unwrap();
        let current = "現在😀";
        assert!(titles(&home, Some(current)).unwrap().is_empty());
        let path = home.join("session_index.jsonl");
        fs::write(
            &path,
            [
                json!({"id":current,"thread_name":"以前のtitle"}).to_string(),
                json!({"id":"other","thread_name":"別session"}).to_string(),
                "invalid JSON".to_string(),
                json!({"id":current,"thread_name":"最後のtitle"}).to_string(),
                json!({"id":current,"thread_name":false}).to_string(),
                json!({"id":123,"thread_name":"型が異なるID"}).to_string(),
            ]
            .join("\n"),
        )
        .unwrap();
        let current_titles = titles(&home, Some(current)).unwrap();
        assert_eq!(current_titles.len(), 1);
        assert_eq!(current_titles.get(current).unwrap(), "最後のtitle");
        let all_titles = titles(&home, None).unwrap();
        assert_eq!(all_titles.len(), 2);
        assert_eq!(all_titles.get(current), current_titles.get(current));
        assert_eq!(all_titles.get("other").unwrap(), "別session");
        assert!(titles(&home, Some("missing")).unwrap().is_empty());
        let mut invalid_utf8 =
            format!("{}\n", json!({"id":current,"thread_name":"一致後も読む"})).into_bytes();
        invalid_utf8.extend_from_slice(b"\xff\n");
        fs::write(path, invalid_utf8).unwrap();
        assert!(titles(&home, Some(current)).is_err());
        assert!(titles(&home, None).is_err());
        if std::env::var("REMNIFOLD_KEEP_TEST_STATE").as_deref() != Ok("1") {
            fs::remove_dir_all(home).unwrap();
        }
    }
    #[test]
    fn a_nul_character_after_an_image_tag_is_kept() {
        assert_eq!(clean_user_request("<image>x</image>hello\0"), "hello\0");
    }
    #[test]
    fn feedback() {
        assert_eq!(
            clean_user_request(
                r#"<response-annotations>[{"text":"old","annotation":"fix"}]</response-annotations>## My request: now"#
            ),
            "### Feedback on earlier response 1\n\nReferenced assistant response:\nold\n\nUser comment:\nfix\n\n### Current user request\nnow"
        );
    }
    #[test]
    fn a_kept_invocation_projects_the_skill_link_to_its_name() {
        let s = "[$gogo](C:/skills/gogo/SKILL.md)\n<skill><name>gogo</name><path>x</path>definition</skill>\n$gogo fix";
        assert_eq!(project_request_text(s, true), "$gogo\n\n$gogo fix");
    }

    #[test]
    fn a_dropped_invocation_removes_the_skill_link_definition_and_name() {
        let s = "[$gogo](C:/skills/gogo/SKILL.md)\n<skill><name>gogo</name><path>x</path>definition</skill>\n$gogo fix";
        assert_eq!(project_request_text(s, false), "\n\n fix");
    }

    #[test]
    fn a_dollar_word_that_is_not_an_invocation_is_kept() {
        assert_eq!(
            project_request_text("$HOME /tmp/file", false),
            "$HOME /tmp/file"
        );
    }
    #[test]
    fn several_secret_shapes_in_one_text_are_redacted_and_counted() {
        let mut n = 0;
        let s = sanitize_text(
            "password='a b'; $env:API_KEY=\"a`\"b\"; foo=ok\n{\"access_token\":\"secret\"}\nBearer abcdefghijklmnop\nknown",
            &["known"],
            &mut n,
        );
        assert_eq!(
            (s.as_str(), n),
            (
                "password='[REDACTED]'; $env:API_KEY=\"[REDACTED]\"; foo=ok\n{\"access_token\":\"[REDACTED]\"}\nBearer [REDACTED]\n[REDACTED]",
                5
            )
        );
    }
    #[test]
    fn redaction_uses_javascript_ascii_boundaries_in_japanese_prose() {
        let mut n = 0;
        let result = sanitize_text(
            "鍵sk-proj-abcdefghijklmnopです ghp_abcdefghijklmnop。認証Bearer abcdefghijklmnopです\n秘密token='assignment'",
            &[],
            &mut n,
        );
        assert_eq!(
            result,
            "鍵[REDACTED]です [REDACTED]。認証Bearer [REDACTED]です\n秘密token='[REDACTED]'"
        );
        assert_eq!(n, 4);
    }
    // 新規の記録は、Codex・Claude Code のどちらも明示的な種別（sm_source / sm_client）を保存する。
    // 種別は捕捉キー・customId に混ぜない（再試行時の重複防止を保つ）ため、同じ本文なら両者で同一になる。
    #[test]
    fn a_codex_capture_stores_the_codex_source() {
        assert_eq!(
            client_documents(false)[0]["metadata"]["sm_source"],
            "codex"
        );
    }

    #[test]
    fn a_codex_capture_stores_the_codex_client() {
        assert_eq!(
            client_documents(false)[0]["metadata"]["sm_client"],
            "codex-kagayoi-memory"
        );
    }

    #[test]
    fn a_claude_capture_stores_the_claude_code_source() {
        assert_eq!(
            client_documents(true)[0]["metadata"]["sm_source"],
            "claude-code"
        );
    }

    #[test]
    fn a_claude_capture_stores_the_claude_code_client() {
        assert_eq!(
            client_documents(true)[0]["metadata"]["sm_client"],
            "claude-code-remnifold"
        );
    }

    #[test]
    fn the_client_kind_does_not_change_the_custom_id() {
        assert_eq!(
            client_documents(false)[0]["customId"],
            client_documents(true)[0]["customId"]
        );
    }

    #[test]
    fn the_client_kind_does_not_change_the_capture_key() {
        assert_eq!(
            client_documents(false)[0]["metadata"]["captureKey"],
            client_documents(true)[0]["metadata"]["captureKey"]
        );
    }

    fn client_documents(claude: bool) -> Vec<Value> {
        let t = Transcript {
            turns: vec![Turn {
                user: "request".into(),
                assistant: "response".into(),
                source_timestamp: "2026-01-01T00:00:00Z".into(),
            }],
            redactions: 0,
        };
        let mut meta = json!({"id":"session","rootSessionId":"session","isSubagent":false});
        if claude {
            meta["format"] = json!("claude");
        }
        let c = Candidate {
            file_path: PathBuf::new(),
            meta,
            size: 0,
            modified: SystemTime::UNIX_EPOCH,
            recent: false,
        };
        build_turn_documents(&c, &t, &json!({"containerTag":"project"}), "Task", 120000, None)
            .unwrap()
    }
    #[test]
    fn a_single_turn_document_has_a_stable_custom_id() {
        assert_eq!(stable_id_documents()[0]["customId"], stable_id_custom_id());
    }

    #[test]
    fn a_single_turn_document_reuses_an_existing_capture() {
        assert_eq!(stable_id_documents()[0]["reuseExistingCapture"], true);
    }

    #[test]
    fn a_single_turn_document_keeps_the_source_timestamp() {
        assert_eq!(
            stable_id_documents()[0]["metadata"]["sourceTimestamp"],
            "2026-01-01T00:00:00Z"
        );
    }

    fn stable_id_custom_id() -> String {
        let body = "### User request\nrequest\n\n### Final assistant response\nresponse";
        format!(
            "codex-turn-v2:session:1:{}:1:{}",
            sha256(body),
            &sha256(body)[..16]
        )
    }

    fn stable_id_documents() -> Vec<Value> {
        let c = Candidate {
            file_path: PathBuf::new(),
            meta: json!({"id":"session","rootSessionId":"session","isSubagent":false}),
            size: 0,
            modified: SystemTime::UNIX_EPOCH,
            recent: false,
        };
        let t = Transcript {
            turns: vec![Turn {
                user: "request".into(),
                assistant: "response".into(),
                source_timestamp: "2026-01-01T00:00:00Z".into(),
            }],
            redactions: 0,
        };
        build_turn_documents(
            &c,
            &t,
            &json!({"containerTag":"project"}),
            "Task",
            120000,
            None,
        )
        .unwrap()
    }
    #[test]
    fn continuation_turns_keep_ids_and_get_an_answer_description() {
        let c = Candidate {
            file_path: PathBuf::new(),
            meta: json!({"id":"session","rootSessionId":"session","isSubagent":false}),
            size: 0,
            modified: SystemTime::UNIX_EPOCH,
            recent: false,
        };
        let label = crate::claude_transcript::CONTINUATION_LABEL;
        let t = Transcript {
            turns: vec![
                Turn {
                    user: "テストを実行して".into(),
                    assistant: "実行を開始しました。".into(),
                    source_timestamp: String::new(),
                },
                Turn {
                    user: label.into(),
                    assistant: "テストの完了を待っています。".into(),
                    source_timestamp: String::new(),
                },
            ],
            redactions: 0,
        };
        let docs = build_turn_documents(&c, &t, &json!({"containerTag":"project"}), "Task", 120000, None).unwrap();
        // 変更前の実装で取った customId（本文のSHA-256由来）。
        assert_eq!(
            docs[1]["customId"],
            "codex-turn-v2:session:2:65ef680a4124f71c5c32d17efa753ba5a1de153bef2041b93824208bd9b13353:1:65ef680a4124f71c"
        );
        let index = &docs[1]["metadata"]["memoryIndex"];
        assert_eq!(
            index["description"],
            "テストの完了を待っています。（直前の依頼: テストを実行して）"
        );
        assert!(index.get("lowInformation").is_none());
        assert!(docs[1]["content"].as_str().unwrap().contains(label));
    }
    #[test]
    fn brief_continuation_answer_keeps_recallable_of_the_fixed_label() {
        let c = Candidate {
            file_path: PathBuf::new(),
            meta: json!({"id":"session","rootSessionId":"session","isSubagent":false}),
            size: 0,
            modified: SystemTime::UNIX_EPOCH,
            recent: false,
        };
        let label = crate::claude_transcript::CONTINUATION_LABEL;
        let turn = |assistant: &str| Transcript {
            turns: vec![Turn {
                user: label.into(),
                assistant: assistant.into(),
                source_timestamp: String::new(),
            }],
            redactions: 0,
        };
        let index = |assistant: &str| {
            build_turn_documents(&c, &turn(assistant), &json!({"containerTag":"project"}), "Task", 120000, None)
                .unwrap()[0]["metadata"]["memoryIndex"]
                .clone()
        };
        let brief = index("ありがとうございます。");
        assert_eq!(brief["description"], label);
        let legacy = crate::search::build_memory_index("Task", label, "ありがとうございます。", "", "conversation");
        assert_eq!(brief["recallable"], legacy["recallable"]);
        assert_eq!(brief["recallable"], true);
    }
    #[test]
    fn a_capture_failure_reports_its_stage_and_a_fixed_cause() {
        assert!(
            failure_message(&CaptureFailure("transport").into())
                .contains("stage=transport; cause=request-failed")
        );
    }

    #[test]
    fn an_unclassified_error_never_leaks_its_message() {
        assert!(!failure_message(&anyhow::anyhow!("secret")).contains("secret"));
    }
    #[test]
    fn javascript_multipart_identity_fixture() {
        let c = Candidate {
            file_path: PathBuf::new(),
            meta: json!({"id":"session","rootSessionId":"session","isSubagent":false}),
            size: 0,
            modified: SystemTime::UNIX_EPOCH,
            recent: false,
        };
        let t = Transcript {
            turns: vec![Turn {
                user: format!("{}😀\0[$gogo](C:/skills/gogo/SKILL.md)", "a".repeat(9810)),
                assistant: "response".into(),
                source_timestamp: String::new(),
            }],
            redactions: 0,
        };
        for (title, hashes, lengths) in [
            (
                "Task".to_string(),
                ["3ab93a0f10597e3c", "56c75911f7753b8b"],
                [9867, 23],
            ),
            (
                format!("{}😀z", "あ".repeat(199)),
                ["65255b8c5b611d70", "9a302abf455bad85"],
                [9893, 387],
            ),
        ] {
            let docs = build_turn_documents(
                &c,
                &t,
                &json!({"containerTag":"project"}),
                &title,
                10000,
                None,
            )
            .unwrap();
            assert_eq!(docs.len(), 2);
            for (i, doc) in docs.iter().enumerate() {
                assert_eq!(
                    doc["customId"],
                    format!(
                        "codex-turn-v2:session:1:6d1f64b219155ebccd19a92249f92fb8b82d5a1682fba52050e3183b08f82bc0:{}:{}",
                        i + 1,
                        hashes[i]
                    )
                );
                assert_eq!(utf16_len(text(&doc["content"])), lengths[i]);
            }
        }
    }
    #[test]
    fn transcript_final_only_concat_dedup_and_source_timestamp() {
        let rows = [
            json!({"type":"event_msg","timestamp":"2026-01-01T00:00:00Z","payload":{"type":"user_message","message":"request known"}}),
            json!({"type":"response_item","payload":{"role":"user","content":[{"type":"input_text","text":"request known"}]}}),
            json!({"type":"response_item","payload":{"role":"assistant","phase":"commentary","content":[{"type":"output_text","text":"progress"}]}}),
            json!({"type":"response_item","payload":{"role":"user","content":"correction"}}),
            json!({"type":"response_item","payload":{"role":"assistant","phase":"final_answer","content":[{"type":"output_text","text":"done\0😀"}]}}),
            json!({"type":"event_msg","payload":{"type":"assistant_output_text","text":"done\0😀"}}),
            json!({"type":"event_msg","payload":{"type":"user_message","message":"unfinished"}}),
        ];
        let source = rows
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        let transcript = parse_transcript_reader(std::io::Cursor::new(source), &["known"]).unwrap();
        let turns: Vec<_> = transcript
            .turns
            .iter()
            .map(|t| (t.user.as_str(), t.assistant.as_str(), t.source_timestamp.as_str()))
            .collect();
        assert_eq!(
            turns,
            vec![(
                "request [REDACTED]\n\ncorrection",
                "done\0😀",
                "2026-01-01T00:00:00Z"
            )]
        );
        assert_eq!(transcript.redactions, 2);
    }

    #[test]
    fn multipart_preserves_three_split_surrogates_and_legacy_ids() {
        let candidate = Candidate {
            file_path: PathBuf::new(),
            meta: json!({"id":"session","rootSessionId":"session","isSubagent":false}),
            size: 0,
            modified: SystemTime::UNIX_EPOCH,
            recent: false,
        };
        let transcript = Transcript {
            turns: vec![Turn {
                user: format!(
                    "{}😀{}🚀{}🌸z",
                    "a".repeat(124),
                    "b".repeat(140),
                    "c".repeat(140)
                ),
                assistant: "response".into(),
                source_timestamp: String::new(),
            }],
            redactions: 0,
        };
        let docs = build_turn_documents(
            &candidate,
            &transcript,
            &json!({"containerTag":"project"}),
            "Task",
            256,
            None,
        )
        .unwrap();
        // JavaScriptの142 UTF-16単位sliceから算出した固定fixture。
        let hashes = [
            "3760505106760124",
            "dfec22f7a0d7ec56",
            "e2006a3c5e4cf1ae",
            "e6dd4e12ac9b331d",
        ];
        let bodies = [
            format!("### User request\n{}", "a".repeat(124)),
            format!("😀{}", "b".repeat(140)),
            format!("🚀{}", "c".repeat(140)),
            "🌸z\n\n### Final assistant response\nresponse".into(),
        ];
        assert_eq!(docs.len(), 4);
        for (i, doc) in docs.iter().enumerate() {
            let key = format!(
                "session:1:cdf4717441177f49f84b0d1e30f14e92204c2642e665b41341efcd802b099b6f:{}:{}",
                i + 1,
                hashes[i]
            );
            assert_eq!(doc["customId"], format!("codex-turn-v2:{key}"));
            assert_eq!(doc["metadata"]["captureKey"], key);
            assert_eq!(doc["metadata"]["parts"], 4);
            assert_eq!(doc["content"], format!("# Task\n\n{}", bodies[i]));
        }
    }

    #[test]
    fn split_surrogate_uses_legacy_hash_without_losing_output_character() {
        let candidate = Candidate {
            file_path: PathBuf::new(),
            meta: json!({"id":"session","rootSessionId":"session","isSubagent":false}),
            size: 0,
            modified: SystemTime::UNIX_EPOCH,
            recent: false,
        };
        let transcript = Transcript {
            turns: vec![Turn {
                user: format!("{}😀z", "a".repeat(9868)),
                assistant: "response".into(),
                source_timestamp: String::new(),
            }],
            redactions: 0,
        };
        let docs = build_turn_documents(
            &candidate,
            &transcript,
            &json!({"containerTag":"project"}),
            "Task",
            10000,
            None,
        )
        .unwrap();
        let hashes = ["88c776ea0feedc46", "e6dd4e12ac9b331d"];
        for (i, doc) in docs.iter().enumerate() {
            assert_eq!(
                doc["customId"],
                format!(
                    "codex-turn-v2:session:1:7fb7072329cca0e60652a5bf51f47144293bccfb73a289a2b222f14e23fd5776:{}:{}",
                    i + 1,
                    hashes[i]
                )
            );
        }
        assert_eq!(utf16_len(text(&docs[0]["content"])), 9893);
        assert!(text(&docs[1]["content"]).starts_with("# Task\n\n😀z"));
        assert!(!text(&docs[0]["content"]).contains('\u{fffd}'));
    }

    // 作業用フォルダー。REMNIFOLD_KEEP_TEST_STATE=1 のときは調査用に残す。
    struct Scratch(PathBuf);
    impl Scratch {
        fn new() -> Self {
            let dir = std::env::temp_dir().join(format!("remnifold-capture-{}", uuid::Uuid::new_v4()));
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
        fn write(&self, name: &str, content: &str) -> PathBuf {
            let path = self.0.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, content).unwrap();
            path
        }
    }
    impl Drop for Scratch {
        fn drop(&mut self) {
            if std::env::var("REMNIFOLD_KEEP_TEST_STATE").as_deref() != Ok("1") {
                let _ = fs::remove_dir_all(&self.0);
            }
        }
    }
    fn lines(rows: &[Value]) -> String {
        rows.iter().map(|r| format!("{r}\n")).collect()
    }
    fn candidate_with(meta: Value) -> Candidate {
        Candidate {
            file_path: PathBuf::new(),
            meta,
            size: 0,
            modified: SystemTime::UNIX_EPOCH,
            recent: false,
        }
    }

    mod clean_user_request {
        use super::*;

        #[test]
        fn plain_text_is_trimmed() {
            assert_eq!(clean_user_request("  fix this \n"), "fix this");
        }

        #[test]
        fn crlf_becomes_lf() {
            assert_eq!(clean_user_request("a\r\nb"), "a\nb");
        }

        #[test]
        fn an_empty_request() {
            assert_eq!(clean_user_request(""), "");
        }

        #[test]
        fn an_agents_md_preamble_is_dropped_entirely() {
            assert_eq!(clean_user_request("# AGENTS.md instructions for repo\nrules"), "");
        }

        #[test]
        fn an_agents_md_preamble_without_a_target_is_dropped() {
            assert_eq!(clean_user_request("# agents.md instructions\nrules"), "");
        }

        #[test]
        fn an_agents_md_preamble_that_appears_after_stripping_a_tag_is_dropped() {
            assert_eq!(
                clean_user_request("<system-reminder>x</system-reminder>\n# AGENTS.md instructions for repo\nrules"),
                ""
            );
        }

        #[test]
        fn injected_context_tags_are_stripped() {
            for tag in ["system-reminder", "remnifold-context", "environment_context", "supermemory-recall"] {
                assert_eq!(clean_user_request(&format!("<{tag}>private</{tag}>\nfix")), "fix", "{tag}");
            }
        }

        #[test]
        fn a_tag_with_attributes_and_uppercase_is_stripped() {
            assert_eq!(clean_user_request("<System-Reminder id=1>x\ny</SYSTEM-REMINDER >fix"), "fix");
        }

        #[test]
        fn the_bracketed_containers_block_is_stripped() {
            assert_eq!(
                clean_user_request("[SUPERMEMORY CONTAINERS]\nx\n[END SUPERMEMORY CONTAINERS]\nfix"),
                "fix"
            );
        }

        #[test]
        fn image_tags_are_stripped() {
            assert_eq!(clean_user_request("<image>x</image>hello"), "hello");
        }

        #[test]
        fn my_request_marker_is_kept_in_ordinary_text() {
            assert_eq!(clean_user_request("intro\n## My request:\nfix"), "intro\n## My request:\nfix");
        }

        #[test]
        fn my_request_marker_after_referenced_chats_selects_the_request() {
            assert_eq!(
                clean_user_request("## Referenced chats with Codex:\nold\n## My request: fix"),
                "fix"
            );
        }

        #[test]
        fn my_request_marker_after_mentioned_files_selects_the_request() {
            assert_eq!(
                clean_user_request("# Files mentioned by the user:\na.rs\n## My request: fix"),
                "fix"
            );
        }

        #[test]
        fn feedback_with_only_a_comment() {
            assert_eq!(
                clean_user_request(r#"<response-annotations>[{"annotation":"fix"}]</response-annotations>"#),
                "### Feedback on earlier response 1\n\nUser comment:\nfix"
            );
        }

        #[test]
        fn feedback_with_only_a_reference() {
            assert_eq!(
                clean_user_request(r#"<response-annotations>[{"text":"old"}]</response-annotations>"#),
                "### Feedback on earlier response 1\n\nReferenced assistant response:\nold"
            );
        }

        #[test]
        fn feedback_rows_without_text_are_skipped_and_the_rest_renumbered() {
            assert_eq!(
                clean_user_request(
                    r#"<response-annotations>[{"text":" ","annotation":""},{"annotation":"a"},{"annotation":"b"}]</response-annotations>"#
                ),
                "### Feedback on earlier response 1\n\nUser comment:\na\n\n### Feedback on earlier response 2\n\nUser comment:\nb"
            );
        }

        #[test]
        fn feedback_with_a_current_request_labels_the_request() {
            assert_eq!(
                clean_user_request(r#"<response-annotations>[{"annotation":"a"}]</response-annotations>now"#),
                "### Feedback on earlier response 1\n\nUser comment:\na\n\n### Current user request\nnow"
            );
        }

        #[test]
        fn feedback_that_is_not_json_is_dropped() {
            assert_eq!(clean_user_request("<response-annotations>nope</response-annotations>fix"), "fix");
        }

        #[test]
        fn feedback_that_is_not_a_list_is_dropped() {
            assert_eq!(clean_user_request(r#"<response-annotations>{"a":1}</response-annotations>fix"#), "fix");
        }

        #[test]
        fn japanese_text_passes_through() {
            assert_eq!(clean_user_request("  日本語の依頼😀 "), "日本語の依頼😀");
        }
    }

    mod sanitize_text {
        use super::*;

        fn clean(s: &str) -> (String, usize) {
            let mut count = 0;
            let out = sanitize_text(s, &[], &mut count);
            (out, count)
        }

        #[test]
        fn ordinary_text_is_unchanged() {
            assert_eq!(clean("hello tokenizer=x"), ("hello tokenizer=x".to_owned(), 0));
        }

        #[test]
        fn private_blocks_are_replaced_and_counted() {
            assert_eq!(clean("a <private>x\ny</private> b"), ("a [REDACTED] b".to_owned(), 1));
        }

        #[test]
        fn each_private_block_is_counted() {
            assert_eq!(
                clean("<private>a</private> and <PRIVATE>b</PRIVATE>"),
                ("[REDACTED] and [REDACTED]".to_owned(), 2)
            );
        }

        #[test]
        fn system_reminders_are_removed() {
            assert_eq!(clean("a<system-reminder>x</system-reminder>b"), ("ab".to_owned(), 0));
        }

        #[test]
        fn memory_context_blocks_are_removed() {
            assert_eq!(clean("a<remnifold-context>x</remnifold-context>b"), ("ab".to_owned(), 0));
        }

        #[test]
        fn crlf_becomes_lf_and_the_result_is_trimmed() {
            assert_eq!(clean(" a\r\nb \n"), ("a\nb".to_owned(), 0));
        }

        #[test]
        fn a_known_secret_is_replaced_once_per_secret() {
            let mut count = 0;
            let out = sanitize_text("k k and j", &["k", "j"], &mut count);
            assert_eq!((out.as_str(), count), ("[REDACTED] [REDACTED] and [REDACTED]", 2));
        }

        #[test]
        fn an_empty_known_secret_is_ignored() {
            let mut count = 0;
            assert_eq!(sanitize_text("abc", &[""], &mut count), "abc");
            assert_eq!(count, 0);
        }

        #[test]
        fn a_private_key_block() {
            let (out, count) = clean("x -----BEGIN RSA PRIVATE KEY-----\nabc\n-----END RSA PRIVATE KEY----- y");
            assert_eq!((out.as_str(), count), ("x [REDACTED] y", 1));
        }

        #[test]
        fn a_bearer_token() {
            assert_eq!(clean("see Bearer abcdefghijklmnop"), ("see Bearer [REDACTED]".to_owned(), 1));
        }

        #[test]
        fn a_bearer_token_in_an_authorization_assignment() {
            assert_eq!(
                clean("Authorization: Bearer abcdefghijklmnop"),
                ("Authorization: Bearer [REDACTED]".to_owned(), 1)
            );
        }

        #[test]
        fn a_quoted_authorization_bearer_value_is_counted_once() {
            assert_eq!(
                clean(r#"{"authorization":"Bearer abcdefghijklmnop"}"#),
                (r#"{"authorization":"Bearer [REDACTED]"}"#.to_owned(), 1)
            );
        }

        // 12 文字未満の Bearer 値は Bearer の規則に当たらないため、代入の規則が方式ごと伏せる（漏れない）。
        #[test]
        fn a_short_bearer_token_in_an_authorization_assignment_does_not_leak() {
            let (out, count) = clean("Authorization: Bearer shorttok");
            assert_eq!((out.as_str(), count), ("Authorization: [REDACTED]", 1));
        }

        #[test]
        fn a_basic_credential_in_an_authorization_assignment_does_not_leak() {
            let (out, count) = clean("authorization: Basic dXNlcjpwYXNz");
            assert_eq!((out.as_str(), count), ("authorization: [REDACTED]", 1));
        }

        #[test]
        fn a_scheme_word_does_not_swallow_the_next_line() {
            assert_eq!(
                clean("token: basic\nnext line"),
                ("token: [REDACTED]\nnext line".to_owned(), 1)
            );
        }

        #[test]
        fn a_short_bearer_value_is_kept() {
            assert_eq!(clean("Bearer short"), ("Bearer short".to_owned(), 0));
        }

        #[test]
        fn a_quoted_json_key() {
            assert_eq!(clean(r#"{"password":"p w"}"#), (r#"{"password":"[REDACTED]"}"#.to_owned(), 1));
        }

        #[test]
        fn an_unquoted_assignment() {
            assert_eq!(clean("token=abc123 next"), ("token=[REDACTED] next".to_owned(), 1));
        }

        #[test]
        fn a_colon_assignment_with_spaces() {
            assert_eq!(clean("secret : value"), ("secret : [REDACTED]".to_owned(), 1));
        }

        #[test]
        fn a_prefixed_name() {
            assert_eq!(clean("my_api_key: v1"), ("my_api_key: [REDACTED]".to_owned(), 1));
        }

        #[test]
        fn an_environment_variable_assignment() {
            assert_eq!(clean("$env:API_KEY=\"a b\""), ("$env:API_KEY=\"[REDACTED]\"".to_owned(), 1));
        }

        #[test]
        fn an_already_redacted_value_is_not_counted() {
            assert_eq!(clean("token=[REDACTED]"), ("token=[REDACTED]".to_owned(), 0));
        }

        #[test]
        fn a_query_parameter() {
            assert_eq!(clean("https://x/?api_key=abc#top"), ("https://x/?api_key=[REDACTED]".to_owned(), 1));
        }

        // server/tests/memory-redaction.test.mjs の sharedCases と同じ表（入力・出力・件数）。
        #[test]
        fn the_shared_redaction_table_matches_the_server() {
            let cases: [(&str, &str, usize); 27] = [
                ("https://x/?api_key=abc&y=1", "https://x/?api_key=[REDACTED]&y=1", 1),
                ("https://x/?api_key=abc#top", "https://x/?api_key=[REDACTED]", 1),
                ("curl -d 'user=u&password=pa#ss'", "curl -d 'user=u&password=[REDACTED]", 1),
                ("https://x/?token='secretvalue", "https://x/?token=[REDACTED]", 1),
                ("https://x/?token=\"secretvalue", "https://x/?token=[REDACTED]", 1),
                ("https://x/?token=`secretvalue", "https://x/?token=[REDACTED]", 1),
                ("https://x/?token='sec ret'&y=1", "https://x/?token='[REDACTED]'&y=1", 1),
                ("https://x/?authorization=Bearer abcdefghijklmnop&y=1", "https://x/?authorization=Bearer [REDACTED]&y=1", 1),
                ("https://x/?token=\"[REDACTED]\"&y=1", "https://x/?token=\"[REDACTED]\"&y=1", 0),
                ("https://x/?token='[REDACTED]'&y=1", "https://x/?token='[REDACTED]'&y=1", 0),
                ("https://x/?a=1&token=t1&password=p2&b=2", "https://x/?a=1&token=[REDACTED]&password=[REDACTED]&b=2", 2),
                ("https://x/?x_api_key=abc&y=1", "https://x/?x_api_key=[REDACTED]&y=1", 1),
                ("https://x/?token=\"ab cd\"&y=1", "https://x/?token=\"[REDACTED]\"&y=1", 1),
                ("password=ab&cd x", "password=[REDACTED] x", 1),
                ("Authorization: Bearer abcdefghijklmnop", "Authorization: Bearer [REDACTED]", 1),
                ("{\"authorization\":\"Bearer abcdefghijklmnop\"}", "{\"authorization\":\"Bearer [REDACTED]\"}", 1),
                ("Authorization: Bearer shorttok", "Authorization: [REDACTED]", 1),
                ("authorization: Basic dXNlcjpwYXNz", "authorization: [REDACTED]", 1),
                ("token: basic\nnext line", "token: [REDACTED]\nnext line", 1),
                ("token=[REDACTED]", "token=[REDACTED]", 0),
                ("https://x/?token=[REDACTED]&y=1", "https://x/?token=[REDACTED]&y=1", 0),
                ("https://x/?token='secret value", "https://x/?token=[REDACTED]", 1),
                ("https://x/?token='secret value&y=1", "https://x/?token=[REDACTED]", 1),
                ("password=\"secret value", "password=[REDACTED]", 1),
                ("token=`secret value", "token=[REDACTED]", 1),
                ("Authorization: \"Bearer abc def", "Authorization: [REDACTED]", 1),
                ("password=\"secret value\nnext line", "password=[REDACTED]\nnext line", 1),
            ];
            for (input, text, count) in cases {
                assert_eq!(clean(input), (text.to_owned(), count), "{input}");
            }
        }

        #[test]
        fn a_query_parameter_keeps_the_following_parameters() {
            assert_eq!(
                clean("https://x/?api_key=abc&y=1"),
                ("https://x/?api_key=[REDACTED]&y=1".to_owned(), 1)
            );
        }

        #[test]
        fn each_secret_query_parameter_is_hidden_and_counted() {
            assert_eq!(
                clean("https://x/?a=1&token=t1&password=p2&b=2"),
                ("https://x/?a=1&token=[REDACTED]&password=[REDACTED]&b=2".to_owned(), 2)
            );
        }

        #[test]
        fn a_prefixed_query_parameter_name_is_hidden() {
            assert_eq!(
                clean("https://x/?x_api_key=abc&y=1"),
                ("https://x/?x_api_key=[REDACTED]&y=1".to_owned(), 1)
            );
        }

        // 引用符で始まる値は代入の規則が閉じ引用符まで伏せる（空白を含む秘密も漏れない）。
        #[test]
        fn a_quoted_query_value_with_a_space_does_not_leak() {
            assert_eq!(
                clean(r#"https://x/?token="ab cd"&y=1"#),
                (r#"https://x/?token="[REDACTED]"&y=1"#.to_owned(), 1)
            );
        }

        // 代入の形（`?`・`&` が前に無い）は従来どおり、空白まで伏せる（漏れない側）。
        // 閉じない引用符の値は、空白の後ろも含めて行末まで伏せる。
        #[test]
        fn an_unclosed_quoted_value_with_a_space_does_not_leak() {
            for input in ["?token='secret value", "password=\"secret value", "token=`secret value", "Authorization: \"Bearer abc def"] {
                let (text, count) = clean(input);
                assert_eq!(
                    (["secret", "value", "abc", "def"].iter().any(|w| text.contains(w)), count),
                    (false, 1),
                    "{input}"
                );
            }
        }

        #[test]
        fn a_bare_assignment_with_ampersand_hides_the_whole_value() {
            assert_eq!(clean("password=ab&cd x"), ("password=[REDACTED] x".to_owned(), 1));
        }

        #[test]
        fn provider_token_shapes() {
            for token in [
                "sk-abcdefghijklmnopqrst",
                "sk-proj-abcdefghijklmnop",
                "ghp_abcdefghijklmnop",
                "github_pat_abcdefghijklmnop",
                "xoxb-1234567890-abc",
                "AIzaabcdefghijklmnopqrstu",
            ] {
                assert_eq!(clean(&format!("use {token} now")), ("use [REDACTED] now".to_owned(), 1), "{token}");
            }
        }

        #[test]
        fn a_short_provider_prefix_is_kept() {
            assert_eq!(clean("sk-short"), ("sk-short".to_owned(), 0));
        }
    }

    mod add_edit {
        use super::*;

        fn spans(edits: &[Edit]) -> Vec<(usize, usize, &str)> {
            edits.iter().map(|e| (e.start, e.end, e.value.as_str())).collect()
        }
        fn with(existing: &[(usize, usize, &str)], add: (usize, usize, &str)) -> Vec<(usize, usize, String)> {
            let mut edits: Vec<Edit> = existing
                .iter()
                .map(|&(start, end, value)| Edit { start, end, value: value.into() })
                .collect();
            add_edit(&mut edits, add.0, add.1, add.2.into());
            spans(&edits).into_iter().map(|(a, b, c)| (a, b, c.to_owned())).collect()
        }

        #[test]
        fn the_first_edit_is_added() {
            assert_eq!(with(&[], (1, 3, "x")), vec![(1, 3, "x".to_owned())]);
        }

        #[test]
        fn separate_edits_are_both_kept() {
            assert_eq!(with(&[(0, 2, "a")], (5, 7, "b")), vec![(0, 2, "a".to_owned()), (5, 7, "b".to_owned())]);
        }

        #[test]
        fn touching_edits_do_not_overlap() {
            assert_eq!(with(&[(0, 2, "a")], (2, 4, "")), vec![(0, 2, "a".to_owned()), (2, 4, String::new())]);
        }

        #[test]
        fn an_overlapping_replacement_is_ignored() {
            assert_eq!(with(&[(0, 4, "")], (2, 6, "y")), vec![(0, 4, String::new())]);
        }

        #[test]
        fn a_deletion_over_an_existing_replacement_is_ignored() {
            assert_eq!(with(&[(0, 4, "x")], (2, 6, "")), vec![(0, 4, "x".to_owned())]);
        }

        #[test]
        fn overlapping_deletions_merge_into_one() {
            assert_eq!(with(&[(0, 4, "")], (2, 6, "")), vec![(0, 6, String::new())]);
        }

        #[test]
        fn a_deletion_that_spans_two_deletions_merges_all_three() {
            assert_eq!(with(&[(0, 2, ""), (4, 6, "")], (1, 5, "")), vec![(0, 6, String::new())]);
        }

        #[test]
        fn a_merge_leaves_unrelated_edits_alone() {
            assert_eq!(
                with(&[(0, 2, ""), (10, 12, "k")], (1, 3, "")),
                vec![(10, 12, "k".to_owned()), (0, 3, String::new())]
            );
        }
    }

    mod project_slice {
        use super::*;

        fn edit(start: usize, end: usize, value: &str) -> Edit {
            Edit { start, end, value: value.into() }
        }

        #[test]
        fn no_edits_is_a_plain_slice() {
            assert_eq!(project_slice("abcdef", 1, 4, &[]), "bcd");
        }

        #[test]
        fn an_edit_inside_the_range_is_applied() {
            assert_eq!(project_slice("abcdefgh", 0, 8, &[edit(2, 4, "X")]), "abXefgh");
        }

        #[test]
        fn a_deletion_inside_the_range() {
            assert_eq!(project_slice("abcdefgh", 0, 8, &[edit(2, 4, "")]), "abefgh");
        }

        #[test]
        fn an_edit_that_starts_before_the_range_drops_its_covered_part_and_its_value() {
            assert_eq!(project_slice("abcdefgh", 3, 8, &[edit(2, 4, "X")]), "efgh");
        }

        #[test]
        fn an_edit_that_ends_after_the_range_keeps_its_value_and_stops_at_the_end() {
            assert_eq!(project_slice("abcdefgh", 0, 4, &[edit(2, 6, "X")]), "abX");
        }

        #[test]
        fn an_edit_after_the_range_is_ignored() {
            assert_eq!(project_slice("abcdefgh", 0, 2, &[edit(4, 6, "X")]), "ab");
        }

        #[test]
        fn an_edit_before_the_range_is_ignored() {
            assert_eq!(project_slice("abcdefgh", 6, 8, &[edit(0, 2, "X")]), "gh");
        }

        #[test]
        fn several_edits_apply_in_order() {
            assert_eq!(project_slice("abcdefgh", 0, 8, &[edit(1, 2, "X"), edit(5, 7, "Y")]), "aXcdeYh");
        }

        #[test]
        fn multi_byte_text_uses_byte_offsets() {
            assert_eq!(project_slice("あいう", 0, 9, &[edit(3, 6, "X")]), "あXう");
        }

        #[test]
        fn an_empty_range() {
            assert_eq!(project_slice("abc", 2, 2, &[]), "");
        }
    }

    mod projection_edits {
        use super::*;

        const BLOCK: &str = "<skill><name>gogo</name><path>x</path>d</skill>";

        fn spans(s: &str, keep: bool) -> Vec<(usize, usize, String)> {
            projection_edits(s, keep).into_iter().map(|e| (e.start, e.end, e.value)).collect()
        }

        #[test]
        fn plain_text_has_no_edits() {
            assert_eq!(spans("hello $HOME", false), vec![]);
        }

        #[test]
        fn a_skill_block_is_deleted() {
            assert_eq!(spans(BLOCK, true), vec![(0, BLOCK.len(), String::new())]);
        }

        #[test]
        fn a_skill_link_becomes_its_invocation_when_kept() {
            let s = "[$gogo](C:/skills/gogo/SKILL.md)";
            assert_eq!(spans(s, true), vec![(0, s.len(), "$gogo".to_owned())]);
        }

        #[test]
        fn a_skill_link_is_deleted_when_not_kept() {
            let s = "[$gogo](C:/skills/gogo/SKILL.md)";
            assert_eq!(spans(s, false), vec![(0, s.len(), String::new())]);
        }

        #[test]
        fn the_invocation_after_a_skill_block_is_deleted_without_its_trailing_space() {
            let s = format!("{BLOCK}\n$gogo fix");
            assert_eq!(
                spans(&s, false),
                vec![(0, BLOCK.len(), String::new()), (BLOCK.len() + 1, BLOCK.len() + 6, String::new())]
            );
        }

        #[test]
        fn the_invocation_is_kept_when_keeping() {
            let s = format!("{BLOCK}\n$gogo fix");
            assert_eq!(spans(&s, true), vec![(0, BLOCK.len(), String::new())]);
        }

        #[test]
        fn a_slash_invocation_is_deleted_too() {
            let s = format!("{BLOCK}\n/gogo");
            assert_eq!(spans(&s, false).len(), 2);
        }

        #[test]
        fn an_invocation_of_another_skill_is_kept() {
            let s = format!("{BLOCK}\n$other fix");
            assert_eq!(spans(&s, false), vec![(0, BLOCK.len(), String::new())]);
        }

        #[test]
        fn an_invocation_in_the_middle_of_a_line_is_kept() {
            let s = format!("{BLOCK}\nplease $gogo");
            assert_eq!(spans(&s, false), vec![(0, BLOCK.len(), String::new())]);
        }

        #[test]
        fn ambient_browser_state_is_deleted() {
            let s = r#"<in-app-browser-context source="ambient-ui-state">x</in-app-browser-context>"#;
            assert_eq!(spans(s, true), vec![(0, s.len(), String::new())]);
        }

        #[test]
        fn browser_context_from_another_source_is_kept() {
            let s = r#"<in-app-browser-context source="user">x</in-app-browser-context>"#;
            assert_eq!(spans(s, true), vec![]);
        }

        #[test]
        fn an_open_page_block_is_deleted() {
            let s = "<external_codex_apps_open_page a=1>x</external_codex_apps_open_page>";
            assert_eq!(spans(s, true), vec![(0, s.len(), String::new())]);
        }

        #[test]
        fn edits_come_back_sorted_by_position() {
            let s = format!("{BLOCK}[$b](x/SKILL.md)");
            let edits = spans(&s, false);
            assert_eq!(edits.iter().map(|e| e.0).collect::<Vec<_>>(), vec![0, BLOCK.len()]);
        }
    }

    mod list_jsonl_files {
        use super::*;

        fn names(dir: &Path, files: Vec<PathBuf>) -> Vec<String> {
            let mut out: Vec<_> = files
                .into_iter()
                .map(|f| f.strip_prefix(dir).unwrap().to_string_lossy().replace('\\', "/"))
                .collect();
            out.sort();
            out
        }

        #[test]
        fn a_missing_directory_has_no_files() {
            let scratch = Scratch::new();
            assert_eq!(list_jsonl_files(&scratch.0.join("missing")).unwrap(), Vec::<PathBuf>::new());
        }

        #[test]
        fn an_empty_directory() {
            let scratch = Scratch::new();
            assert_eq!(list_jsonl_files(&scratch.0).unwrap(), Vec::<PathBuf>::new());
        }

        #[test]
        fn only_jsonl_files_are_listed() {
            let scratch = Scratch::new();
            scratch.write("a.jsonl", "");
            scratch.write("b.json", "");
            scratch.write("c.jsonl.bak", "");
            scratch.write("jsonl", "");
            assert_eq!(names(&scratch.0, list_jsonl_files(&scratch.0).unwrap()), vec!["a.jsonl"]);
        }

        #[test]
        fn nested_directories_are_searched() {
            let scratch = Scratch::new();
            scratch.write("2026/11/12/a.jsonl", "");
            scratch.write("b.jsonl", "");
            assert_eq!(
                names(&scratch.0, list_jsonl_files(&scratch.0).unwrap()),
                vec!["2026/11/12/a.jsonl", "b.jsonl"]
            );
        }

        #[test]
        fn a_directory_named_like_a_jsonl_file_is_searched_not_listed() {
            let scratch = Scratch::new();
            scratch.write("dir.jsonl/inner.jsonl", "");
            assert_eq!(
                names(&scratch.0, list_jsonl_files(&scratch.0).unwrap()),
                vec!["dir.jsonl/inner.jsonl"]
            );
        }

        #[test]
        fn a_file_instead_of_a_directory_is_an_error() {
            let scratch = Scratch::new();
            let file = scratch.write("a.jsonl", "");
            assert!(list_jsonl_files(&file).is_err());
        }
    }

    mod read_session_meta {
        use super::*;

        fn meta_row(payload: Value) -> Value {
            json!({"type":"session_meta","payload":payload})
        }
        fn read(rows: &[Value]) -> Option<Value> {
            let scratch = Scratch::new();
            let path = scratch.write("t.jsonl", &lines(rows));
            read_session_meta(&path).unwrap()
        }

        #[test]
        fn a_root_session() {
            assert_eq!(
                read(&[meta_row(json!({"id":"s","timestamp":"t","cwd":"c"}))]),
                Some(json!({"id":"s","rootSessionId":"s","parentThreadId":"","agentRole":"","timestamp":"t","isSubagent":false,"cwd":"c"}))
            );
        }

        #[test]
        fn a_different_root_session_id_makes_a_subagent() {
            let meta = read(&[meta_row(json!({"id":"s","session_id":"root"}))]).unwrap();
            assert_eq!((meta["rootSessionId"].clone(), meta["isSubagent"].clone()), (json!("root"), json!(true)));
        }

        #[test]
        fn the_same_root_session_id_is_not_a_subagent() {
            assert_eq!(read(&[meta_row(json!({"id":"s","session_id":"s"}))]).unwrap()["isSubagent"], false);
        }

        #[test]
        fn a_parent_thread_makes_a_subagent() {
            let meta = read(&[meta_row(json!({"id":"s","parent_thread_id":" p "}))]).unwrap();
            assert_eq!((meta["parentThreadId"].clone(), meta["isSubagent"].clone()), (json!("p"), json!(true)));
        }

        #[test]
        fn the_root_agent_path_is_not_a_subagent() {
            assert_eq!(read(&[meta_row(json!({"id":"s","agent_path":"/root"}))]).unwrap()["isSubagent"], false);
        }

        #[test]
        fn another_agent_path_is_a_subagent() {
            assert_eq!(read(&[meta_row(json!({"id":"s","agent_path":"/root/worker"}))]).unwrap()["isSubagent"], true);
        }

        #[test]
        fn the_agent_role_is_trimmed() {
            assert_eq!(read(&[meta_row(json!({"id":"s","agent_role":" worker "}))]).unwrap()["agentRole"], "worker");
        }

        #[test]
        fn the_id_is_trimmed() {
            assert_eq!(read(&[meta_row(json!({"id":" s "}))]).unwrap()["id"], "s");
        }

        #[test]
        fn a_blank_id_ends_the_search_without_a_result() {
            assert_eq!(read(&[meta_row(json!({"id":" "})), meta_row(json!({"id":"later"}))]), None);
        }

        #[test]
        fn rows_of_other_types_are_skipped() {
            let other = json!({"type":"event_msg","payload":{"id":"x"},"note":"session_meta"});
            assert_eq!(read(&[other, meta_row(json!({"id":"s"}))]).unwrap()["id"], "s");
        }

        #[test]
        fn a_payload_that_is_not_an_object_is_skipped() {
            assert_eq!(read(&[meta_row(json!("x")), meta_row(json!({"id":"s"}))]).unwrap()["id"], "s");
        }

        #[test]
        fn a_line_that_is_not_json_is_skipped() {
            let scratch = Scratch::new();
            let body = format!("session_meta broken\n{}", lines(&[meta_row(json!({"id":"s"}))]));
            let path = scratch.write("t.jsonl", &body);
            assert_eq!(read_session_meta(&path).unwrap().unwrap()["id"], "s");
        }

        #[test]
        fn the_first_valid_row_wins() {
            assert_eq!(
                read(&[meta_row(json!({"id":"first"})), meta_row(json!({"id":"second"}))]).unwrap()["id"],
                "first"
            );
        }

        #[test]
        fn a_file_without_session_meta() {
            assert_eq!(read(&[json!({"type":"event_msg"})]), None);
        }

        #[test]
        fn a_missing_file_is_an_error() {
            let scratch = Scratch::new();
            assert!(read_session_meta(&scratch.0.join("missing.jsonl")).is_err());
        }
    }

    mod choose_candidates {
        use super::*;

        fn session(scratch: &Scratch, name: &str, id: &str, timestamp: &str, extra: Value, pad: usize) -> PathBuf {
            let mut payload = json!({"id":id,"timestamp":timestamp});
            for (k, v) in extra.as_object().into_iter().flatten() {
                payload[k] = v.clone();
            }
            let body = format!("{}{}", lines(&[json!({"type":"session_meta","payload":payload})]), "x".repeat(pad));
            scratch.write(name, &body)
        }
        fn age(path: &Path, seconds: u64) {
            let file = fs::OpenOptions::new().write(true).open(path).unwrap();
            file.set_modified(SystemTime::now() - Duration::from_secs(seconds)).unwrap();
        }
        fn ids(rows: &[Candidate]) -> Vec<String> {
            rows.iter().map(|c| text(&c.meta["id"]).to_owned()).collect()
        }

        #[test]
        fn no_files() {
            let (rows, duplicates, recent) = choose_candidates(&[], false).unwrap();
            assert_eq!((rows.len(), duplicates, recent), (0, 0, 0));
        }

        #[test]
        fn a_file_without_session_meta_is_skipped() {
            let scratch = Scratch::new();
            let path = scratch.write("a.jsonl", "{}\n");
            let (rows, duplicates, _) = choose_candidates(&[path], false).unwrap();
            assert_eq!((rows.len(), duplicates), (0, 0));
        }

        #[test]
        fn root_only_skips_subagents() {
            let scratch = Scratch::new();
            let root = session(&scratch, "a.jsonl", "a", "1", json!({}), 0);
            let sub = session(&scratch, "b.jsonl", "b", "2", json!({"parent_thread_id":"a"}), 0);
            let (rows, _, _) = choose_candidates(&[root, sub], true).unwrap();
            assert_eq!(ids(&rows), vec!["a"]);
        }

        #[test]
        fn without_root_only_subagents_are_kept() {
            let scratch = Scratch::new();
            let root = session(&scratch, "a.jsonl", "a", "1", json!({}), 0);
            let sub = session(&scratch, "b.jsonl", "b", "2", json!({"parent_thread_id":"a"}), 0);
            let (rows, _, _) = choose_candidates(&[root, sub], false).unwrap();
            assert_eq!(ids(&rows), vec!["a", "b"]);
        }

        #[test]
        fn rows_are_sorted_by_timestamp_then_id() {
            let scratch = Scratch::new();
            let files = [
                session(&scratch, "1.jsonl", "c", "1", json!({}), 0),
                session(&scratch, "2.jsonl", "b", "2", json!({}), 0),
                session(&scratch, "3.jsonl", "a", "2", json!({}), 0),
            ];
            let (rows, _, _) = choose_candidates(&files, false).unwrap();
            assert_eq!(ids(&rows), vec!["c", "a", "b"]);
        }

        #[test]
        fn the_larger_copy_of_a_session_wins_and_the_other_counts_as_a_duplicate() {
            let scratch = Scratch::new();
            let small = session(&scratch, "small.jsonl", "a", "1", json!({}), 0);
            let large = session(&scratch, "large.jsonl", "a", "1", json!({}), 50);
            for order in [[small.clone(), large.clone()], [large.clone(), small.clone()]] {
                let (rows, duplicates, _) = choose_candidates(&order, false).unwrap();
                assert_eq!((rows[0].file_path.clone(), duplicates), (large.clone(), 1));
            }
        }

        #[test]
        fn equal_sizes_prefer_the_newer_copy() {
            let scratch = Scratch::new();
            let old = session(&scratch, "old.jsonl", "a", "1", json!({}), 0);
            let new = session(&scratch, "new.jsonl", "a", "1", json!({}), 0);
            age(&old, 7200);
            age(&new, 3600);
            let (rows, _, _) = choose_candidates(&[old, new.clone()], false).unwrap();
            assert_eq!(rows[0].file_path, new);
        }

        #[test]
        fn a_file_changed_within_ten_minutes_is_recent() {
            let scratch = Scratch::new();
            let path = session(&scratch, "a.jsonl", "a", "1", json!({}), 0);
            let (rows, _, recent) = choose_candidates(&[path], false).unwrap();
            assert_eq!((rows[0].recent, recent), (true, 1));
        }

        #[test]
        fn a_file_older_than_ten_minutes_is_not_recent() {
            let scratch = Scratch::new();
            let path = session(&scratch, "a.jsonl", "a", "1", json!({}), 0);
            age(&path, 601 + 5);
            let (rows, _, recent) = choose_candidates(&[path], false).unwrap();
            assert_eq!((rows[0].recent, recent), (false, 0));
        }

        #[test]
        fn a_recent_copy_makes_the_chosen_larger_copy_recent() {
            let scratch = Scratch::new();
            let old_large = session(&scratch, "old.jsonl", "a", "1", json!({}), 50);
            let fresh_small = session(&scratch, "fresh.jsonl", "a", "1", json!({}), 0);
            age(&old_large, 7200);
            let (rows, _, recent) = choose_candidates(&[old_large.clone(), fresh_small], false).unwrap();
            assert_eq!((rows[0].file_path.clone(), rows[0].recent, recent), (old_large, true, 1));
        }

        #[test]
        fn a_missing_file_is_an_error() {
            let scratch = Scratch::new();
            assert!(choose_candidates(&[scratch.0.join("missing.jsonl")], false).is_err());
        }
    }

    mod receipt_union {
        use super::*;

        fn kind(error: &anyhow::Error) -> Option<&'static str> {
            error.downcast_ref::<CaptureFailure>().map(|f| f.0)
        }

        #[test]
        fn no_paths() {
            assert_eq!(receipt_union(&[]).unwrap(), BTreeSet::new());
        }

        #[test]
        fn a_missing_file_is_skipped() {
            let scratch = Scratch::new();
            assert_eq!(receipt_union(&[scratch.0.join("missing.json")]).unwrap(), BTreeSet::new());
        }

        #[test]
        fn receipts_from_several_files_are_merged_without_duplicates() {
            let scratch = Scratch::new();
            let a = scratch.write("a.json", r#"["x","y"]"#);
            let b = scratch.write("b.json", r#"["y","z"]"#);
            let expected: BTreeSet<String> = ["x", "y", "z"].iter().map(|s| s.to_string()).collect();
            assert_eq!(receipt_union(&[a, b]).unwrap(), expected);
        }

        #[test]
        fn an_empty_list() {
            let scratch = Scratch::new();
            let a = scratch.write("a.json", "[]");
            assert_eq!(receipt_union(&[a]).unwrap(), BTreeSet::new());
        }

        #[test]
        fn invalid_json_is_an_invalid_receipt() {
            let scratch = Scratch::new();
            let a = scratch.write("a.json", "{");
            assert_eq!(kind(&receipt_union(&[a]).unwrap_err()), Some("receipt-invalid"));
        }

        #[test]
        fn json_that_is_not_a_list_is_an_invalid_receipt() {
            let scratch = Scratch::new();
            let a = scratch.write("a.json", r#"{"x":1}"#);
            assert_eq!(kind(&receipt_union(&[a]).unwrap_err()), Some("receipt-invalid"));
        }

        #[test]
        fn an_empty_string_entry_is_an_invalid_receipt() {
            let scratch = Scratch::new();
            let a = scratch.write("a.json", r#"["x",""]"#);
            assert_eq!(kind(&receipt_union(&[a]).unwrap_err()), Some("receipt-invalid"));
        }

        #[test]
        fn a_non_string_entry_is_an_invalid_receipt() {
            let scratch = Scratch::new();
            let a = scratch.write("a.json", "[1]");
            assert_eq!(kind(&receipt_union(&[a]).unwrap_err()), Some("receipt-invalid"));
        }

        #[test]
        fn an_unreadable_path_is_a_read_failure() {
            let scratch = Scratch::new();
            let directory = scratch.0.join("dir.json");
            fs::create_dir(&directory).unwrap();
            assert_eq!(kind(&receipt_union(&[directory]).unwrap_err()), Some("receipt-read"));
        }

        #[test]
        fn a_bad_file_after_a_good_one_still_fails() {
            let scratch = Scratch::new();
            let good = scratch.write("a.json", r#"["x"]"#);
            let bad = scratch.write("b.json", "nope");
            assert_eq!(kind(&receipt_union(&[good, bad]).unwrap_err()), Some("receipt-invalid"));
        }
    }

    mod parse_transcript_reader {
        use super::*;

        fn user_msg(text: &str, ts: &str) -> Value {
            json!({"type":"event_msg","timestamp":ts,"payload":{"type":"user_message","message":text}})
        }
        fn assistant_msg(text: &str, ts: &str) -> Value {
            json!({"type":"event_msg","timestamp":ts,"payload":{"type":"assistant_output_text","text":text}})
        }
        fn parse(rows: &[Value]) -> Transcript {
            parse_transcript_reader(lines(rows).as_bytes(), &[]).unwrap()
        }
        fn pairs(t: &Transcript) -> Vec<(&str, &str)> {
            t.turns.iter().map(|t| (t.user.as_str(), t.assistant.as_str())).collect()
        }

        #[test]
        fn a_message_pair() {
            let t = parse(&[user_msg("依頼", "t1"), assistant_msg("回答", "t2")]);
            assert_eq!(pairs(&t), vec![("依頼", "回答")]);
        }

        #[test]
        fn the_turn_takes_the_user_time() {
            let t = parse(&[user_msg("依頼", "t1"), assistant_msg("回答", "t2")]);
            assert_eq!(t.turns[0].source_timestamp, "t1");
        }

        #[test]
        fn an_untimed_user_row_takes_the_answer_time() {
            let t = parse(&[user_msg("依頼", ""), assistant_msg("回答", "t2")]);
            assert_eq!(t.turns[0].source_timestamp, "t2");
        }

        #[test]
        fn response_items_with_blocks() {
            let t = parse(&[
                json!({"type":"response_item","payload":{"role":"user","content":[{"type":"input_text","text":"a"},{"type":"input_image"},{"type":"input_text","text":"b"}]}}),
                json!({"type":"response_item","payload":{"role":"assistant","content":[{"type":"output_text","text":"c"}]}}),
            ]);
            assert_eq!(pairs(&t), vec![("a\nb", "c")]);
        }

        #[test]
        fn response_items_with_plain_string_content() {
            let t = parse(&[
                json!({"type":"response_item","payload":{"role":"user","content":"a"}}),
                json!({"type":"response_item","payload":{"role":"assistant","content":"c"}}),
            ]);
            assert_eq!(pairs(&t), vec![("a", "c")]);
        }

        #[test]
        fn output_blocks_of_the_wrong_kind_are_ignored() {
            let t = parse(&[
                user_msg("a", ""),
                json!({"type":"response_item","payload":{"role":"assistant","content":[{"type":"input_text","text":"x"}]}}),
            ]);
            assert_eq!(pairs(&t), Vec::<(&str, &str)>::new());
        }

        #[test]
        fn commentary_phase_is_not_a_final_answer() {
            let mut commentary = assistant_msg("途中", "");
            commentary["payload"]["phase"] = json!("commentary");
            let t = parse(&[user_msg("a", ""), commentary]);
            assert_eq!(pairs(&t), Vec::<(&str, &str)>::new());
        }

        #[test]
        fn final_answer_phase_is_a_final_answer() {
            let mut last = assistant_msg("最終", "");
            last["payload"]["phase"] = json!("final_answer");
            assert_eq!(pairs(&parse(&[user_msg("a", ""), last])), vec![("a", "最終")]);
        }

        #[test]
        fn a_phase_takes_priority_over_the_channel() {
            let mut last = assistant_msg("最終", "");
            last["payload"]["phase"] = json!("final_answer");
            last["payload"]["channel"] = json!("analysis");
            assert_eq!(pairs(&parse(&[user_msg("a", ""), last])), vec![("a", "最終")]);
        }

        #[test]
        fn a_non_final_channel_is_not_a_final_answer() {
            let mut analysis = assistant_msg("考え", "");
            analysis["payload"]["channel"] = json!("analysis");
            assert_eq!(pairs(&parse(&[user_msg("a", ""), analysis])), Vec::<(&str, &str)>::new());
        }

        #[test]
        fn the_final_channel_is_a_final_answer() {
            let mut last = assistant_msg("最終", "");
            last["payload"]["channel"] = json!("final");
            assert_eq!(pairs(&parse(&[user_msg("a", ""), last])), vec![("a", "最終")]);
        }

        #[test]
        fn requests_before_an_answer_are_joined() {
            let t = parse(&[user_msg("一", ""), user_msg("二", ""), assistant_msg("回答", "")]);
            assert_eq!(pairs(&t), vec![("一\n\n二", "回答")]);
        }

        #[test]
        fn a_later_answer_replaces_the_earlier_one() {
            let t = parse(&[user_msg("a", ""), assistant_msg("途中", ""), assistant_msg("最終", "")]);
            assert_eq!(pairs(&t), vec![("a", "最終")]);
        }

        #[test]
        fn a_request_after_an_answer_starts_a_new_turn() {
            let t = parse(&[user_msg("a", ""), assistant_msg("A", ""), user_msg("b", ""), assistant_msg("B", "")]);
            assert_eq!(pairs(&t), vec![("a", "A"), ("b", "B")]);
        }

        #[test]
        fn an_answer_before_any_request_is_dropped() {
            let t = parse(&[assistant_msg("先走り", ""), user_msg("a", ""), assistant_msg("A", "")]);
            assert_eq!(pairs(&t), vec![("a", "A")]);
        }

        #[test]
        fn a_turn_without_an_answer_is_dropped() {
            let t = parse(&[user_msg("a", ""), assistant_msg("A", ""), user_msg("b", "")]);
            assert_eq!(pairs(&t), vec![("a", "A")]);
        }

        #[test]
        fn a_repeat_within_five_lines_is_dropped() {
            let filler = json!({"type":"noise"});
            let t = parse(&[user_msg("a", ""), filler.clone(), filler.clone(), filler.clone(), filler.clone(), user_msg("a", ""), assistant_msg("A", "")]);
            assert_eq!(pairs(&t), vec![("a", "A")]);
        }

        #[test]
        fn a_repeat_six_lines_later_is_kept() {
            let filler = json!({"type":"noise"});
            let mut rows = vec![user_msg("a", "")];
            rows.extend(vec![filler; 5]);
            rows.extend([user_msg("a", ""), assistant_msg("A", "")]);
            assert_eq!(pairs(&parse(&rows)), vec![("a\n\na", "A")]);
        }

        #[test]
        fn lines_that_are_not_json_are_skipped() {
            let body = format!("nope\n{}", lines(&[user_msg("a", ""), assistant_msg("A", "")]));
            let t = parse_transcript_reader(body.as_bytes(), &[]).unwrap();
            assert_eq!(pairs(&t), vec![("a", "A")]);
        }

        #[test]
        fn unknown_row_types_are_skipped() {
            let t = parse(&[json!({"type":"event_msg","payload":{"type":"token_count"}}), user_msg("a", ""), assistant_msg("A", "")]);
            assert_eq!(pairs(&t), vec![("a", "A")]);
        }

        #[test]
        fn an_injected_preamble_is_not_a_request() {
            let t = parse(&[user_msg("# AGENTS.md instructions for x\nrules", ""), user_msg("a", ""), assistant_msg("A", "")]);
            assert_eq!(pairs(&t), vec![("a", "A")]);
        }

        #[test]
        fn secrets_are_redacted_and_counted() {
            let t = parse_transcript_reader(
                lines(&[user_msg("a hush", ""), assistant_msg("b hush", "")]).as_bytes(),
                &["hush"],
            )
            .unwrap();
            assert_eq!((pairs(&t), t.redactions), (vec![("a [REDACTED]", "b [REDACTED]")], 2));
        }

        #[test]
        fn an_empty_input() {
            let t = parse(&[]);
            assert_eq!((t.turns.len(), t.redactions), (0, 0));
        }
    }

    mod build_turn_documents {
        use super::*;

        fn transcript(user: &str, assistant: &str) -> Transcript {
            Transcript {
                turns: vec![Turn { user: user.into(), assistant: assistant.into(), source_timestamp: String::new() }],
                redactions: 0,
            }
        }
        fn root() -> Candidate {
            candidate_with(json!({"id":"s","rootSessionId":"s","isSubagent":false}))
        }
        fn build(t: &Transcript, project: Value, container: Option<&str>) -> Vec<Value> {
            build_turn_documents(&root(), t, &project, "T", 120_000, container).unwrap()
        }

        #[test]
        fn a_transcript_without_turns() {
            assert_eq!(build(&Transcript { turns: vec![], redactions: 0 }, json!({}), None), Vec::<Value>::new());
        }

        #[test]
        fn the_smallest_workable_size_is_accepted() {
            // ヘッダー 25 + 余白 80 + 最小の分割幅 100
            assert!(build_turn_documents(&root(), &transcript("a", "b"), &json!({}), "T", 205, None).is_ok());
        }

        #[test]
        fn one_below_the_smallest_workable_size_is_rejected() {
            let error = build_turn_documents(&root(), &transcript("a", "b"), &json!({}), "T", 204, None).unwrap_err();
            assert_eq!(error.to_string(), "Document size limit is too small.");
        }

        #[test]
        fn the_document_body_has_the_request_and_the_answer() {
            let docs = build(&transcript("依頼", "回答"), json!({}), None);
            assert_eq!(docs[0]["content"], "# T\n\n### User request\n依頼\n\n### Final assistant response\n回答");
        }

        #[test]
        fn a_long_turn_is_split_into_numbered_parts() {
            let docs = build_turn_documents(&root(), &transcript(&"a".repeat(250), "R"), &json!({}), "T", 205, None).unwrap();
            let numbers: Vec<_> = docs.iter().map(|d| (d["metadata"]["part"].clone(), d["metadata"]["parts"].clone())).collect();
            assert_eq!(numbers, vec![(json!(1), json!(3)), (json!(2), json!(3)), (json!(3), json!(3))]);
        }

        #[test]
        fn every_part_repeats_the_title() {
            let docs = build_turn_documents(&root(), &transcript(&"a".repeat(250), "R"), &json!({}), "T", 205, None).unwrap();
            assert!(docs.iter().all(|d| text(&d["content"]).starts_with("# T\n\n")));
        }

        #[test]
        fn turns_are_numbered_from_one() {
            let t = Transcript {
                turns: vec![
                    Turn { user: "a".into(), assistant: "A".into(), source_timestamp: String::new() },
                    Turn { user: "b".into(), assistant: "B".into(), source_timestamp: String::new() },
                ],
                redactions: 0,
            };
            let docs = build(&t, json!({}), None);
            assert_eq!(docs.iter().map(|d| d["metadata"]["turn"].clone()).collect::<Vec<_>>(), vec![json!(1), json!(2)]);
        }

        #[test]
        fn a_project_reuses_an_existing_capture_in_the_default_container() {
            let doc = &build(&transcript("a", "b"), json!({"containerTag":"proj","projectName":"demo"}), None)[0];
            assert_eq!(
                (doc["containerTag"].clone(), doc["reuseExistingCapture"].clone(), doc["metadata"]["sm_scope"].clone()),
                (json!("memories"), json!(true), json!("project"))
            );
            assert_eq!(
                (doc["metadata"]["sm_project_id"].clone(), doc["metadata"]["project"].clone()),
                (json!("proj"), json!("demo"))
            );
        }

        #[test]
        fn an_explicit_container_does_not_reuse_captures() {
            let doc = &build(&transcript("a", "b"), json!({"containerTag":"proj"}), Some("box"))[0];
            assert_eq!(doc["containerTag"], "box");
            assert!(doc.get("reuseExistingCapture").is_none());
        }

        #[test]
        fn a_blank_container_is_the_default_without_reuse() {
            let doc = &build(&transcript("a", "b"), json!({"containerTag":"proj"}), Some(""))[0];
            assert_eq!(doc["containerTag"], "memories");
            assert!(doc.get("reuseExistingCapture").is_none());
        }

        #[test]
        fn no_project_is_shared_and_has_no_project_fields() {
            let doc = &build(&transcript("a", "b"), json!({}), None)[0];
            assert_eq!(doc["metadata"]["sm_scope"], "shared");
            for absent in ["sm_project_id", "project", "sourceTimestamp"] {
                assert!(doc["metadata"].get(absent).is_none(), "{absent}");
            }
            assert!(doc.get("reuseExistingCapture").is_none());
        }

        #[test]
        fn a_subagent_session_is_labelled() {
            let c = candidate_with(json!({"id":"s","rootSessionId":"r","isSubagent":true}));
            let docs = build_turn_documents(&c, &transcript("a", "b"), &json!({}), "T", 120_000, None).unwrap();
            assert_eq!(
                (docs[0]["metadata"]["sessionKind"].clone(), docs[0]["metadata"]["rootSessionId"].clone()),
                (json!("subagent"), json!("r"))
            );
        }

        #[test]
        fn the_source_time_is_recorded() {
            let mut t = transcript("a", "b");
            t.turns[0].source_timestamp = "2026-11-12T00:00:00Z".into();
            assert_eq!(build(&t, json!({}), None)[0]["metadata"]["sourceTimestamp"], "2026-11-12T00:00:00Z");
        }

        #[test]
        fn an_empty_title_comes_from_the_first_request_line() {
            let docs = build_turn_documents(&root(), &transcript("first line\nsecond", "b"), &json!({}), "", 120_000, None).unwrap();
            assert_eq!(docs[0]["metadata"]["title"], "first line");
        }

        #[test]
        fn skill_markup_is_removed_from_the_stored_request() {
            let user = "<skill><name>gogo</name><path>x</path>d</skill>\n$gogo fix";
            let docs = build(&transcript(user, "b"), json!({}), None);
            assert!(text(&docs[0]["content"]).contains("### User request\n\n$gogo fix\n\n"));
        }

        #[test]
        fn the_capture_key_ends_the_custom_id() {
            let doc = &build(&transcript("a", "b"), json!({}), None)[0];
            assert_eq!(doc["customId"], format!("codex-turn-v2:{}", text(&doc["metadata"]["captureKey"])));
        }
    }

    mod capture_failures_before_any_request {
        use super::*;

        fn config(scratch: &Scratch) -> Config {
            Config {
                base_url: "http://127.0.0.1:9".into(),
                api_key: "key".into(),
                raw: json!({}),
                codex_home: scratch.0.join("home"),
                roots: crate::paths::Roots { config: scratch.0.join("config"), state: scratch.0.join("state") },
            }
        }
        fn stage_of(error: &anyhow::Error) -> String {
            let message = failure_message(error);
            message.split("stage=").nth(1).unwrap().split(';').next().unwrap().to_owned()
        }

        #[test]
        fn a_payload_without_a_session_id() {
            let scratch = Scratch::new();
            let error = capture(&json!({}), &config(&scratch)).unwrap_err();
            assert_eq!(stage_of(&error), "transcript");
        }

        #[test]
        fn a_session_that_cannot_be_found() {
            let scratch = Scratch::new();
            let error = capture(&json!({"session_id":"nope"}), &config(&scratch)).unwrap_err();
            assert_eq!(stage_of(&error), "transcript");
        }

        #[test]
        fn an_explicit_transcript_of_another_session() {
            let scratch = Scratch::new();
            let path = scratch.write(
                "t.jsonl",
                &lines(&[json!({"type":"session_meta","payload":{"id":"other","cwd":"C:/x"}})]),
            );
            let error = capture(&json!({"session_id":"mine","transcript_path":path}), &config(&scratch)).unwrap_err();
            assert_eq!(stage_of(&error), "transcript");
        }

        #[test]
        fn a_transcript_with_no_working_directory_anywhere() {
            let scratch = Scratch::new();
            let path = scratch.write("t.jsonl", &lines(&[json!({"type":"session_meta","payload":{"id":"mine"}})]));
            let error = capture(&json!({"session_id":"mine","transcript_path":path}), &config(&scratch)).unwrap_err();
            assert_eq!(stage_of(&error), "transcript");
        }
    }

    mod capture_against_a_server {
        use super::*;
        use std::net::TcpListener;

        const SESSION: &str = "claude-session";

        fn serve(responses: Vec<Value>) -> (String, std::thread::JoinHandle<()>, crate::test_http::Requests) {
            crate::test_http::serve(responses, "key")
        }

        fn config(scratch: &Scratch, base_url: &str) -> Config {
            Config {
                base_url: base_url.into(),
                api_key: "key".into(),
                raw: json!({}),
                codex_home: scratch.0.join("home"),
                roots: crate::paths::Roots { config: scratch.0.join("config"), state: scratch.0.join("state") },
            }
        }

        fn human() -> Value {
            json!({"type":"user","sessionId":SESSION,"cwd":"__CWD__","timestamp":"2026-02-02T00:00:00Z","origin":{"kind":"human"},"message":{"role":"user","content":"Await request"}})
        }
        fn compact() -> Value {
            json!({"type":"user","sessionId":SESSION,"uuid":"c1","isCompactSummary":true,"timestamp":"2026-02-02T00:00:01Z","message":{"role":"user","content":"Checkpoint summary text"}})
        }
        fn answer() -> Value {
            json!({"type":"assistant","sessionId":SESSION,"timestamp":"2026-02-02T00:00:03Z","message":{"id":"m1","role":"assistant","content":[{"type":"text","text":"Final reply"}]}})
        }

        /// 作業フォルダー自身を cwd にした Claude 形式の記録と、それを指す payload。
        fn session(scratch: &Scratch, rows: &[Value]) -> Value {
            let cwd = scratch.0.to_string_lossy().into_owned();
            let rows: Vec<Value> = rows
                .iter()
                .cloned()
                .map(|mut r| {
                    if r["cwd"] == "__CWD__" {
                        r["cwd"] = json!(cwd);
                    }
                    r
                })
                .collect();
            let path = scratch.write("t.jsonl", &lines(&rows));
            json!({"session_id":SESSION,"transcript_path":path})
        }

        fn stage_of(error: &anyhow::Error) -> String {
            let message = failure_message(error);
            message.split("stage=").nth(1).unwrap().split(';').next().unwrap().to_owned()
        }

        #[test]
        fn a_completed_turn_is_saved_and_no_event_document_is_added() {
            let scratch = Scratch::new();
            let (url, handle, bodies) = serve(vec![json!({"id":"d1"})]);
            let result = capture(&session(&scratch, &[human(), answer()]), &config(&scratch, &url)).unwrap();
            handle.join().unwrap();
            assert_eq!(result, json!({"saved":1,"pending":0,"completedTurns":1,"events":0}));
            assert_eq!(bodies.lock().unwrap().len(), 1);
        }

        #[test]
        fn events_without_a_completed_turn_are_saved_alone() {
            let scratch = Scratch::new();
            let (url, handle, _) = serve(vec![json!({"id":"d1"})]);
            let result = capture(&session(&scratch, &[human(), compact()]), &config(&scratch, &url)).unwrap();
            handle.join().unwrap();
            assert_eq!(result, json!({"saved":1,"pending":0,"completedTurns":0,"events":1}));
        }

        #[test]
        fn a_second_capture_of_the_same_session_sends_nothing() {
            let scratch = Scratch::new();
            let (url, handle, bodies) = serve(vec![json!({"id":"d1"})]);
            let payload = session(&scratch, &[human(), answer()]);
            capture(&payload, &config(&scratch, &url)).unwrap();
            let again = capture(&payload, &config(&scratch, &url)).unwrap();
            handle.join().unwrap();
            assert_eq!(
                (again, bodies.lock().unwrap().len()),
                (json!({"saved":0,"pending":0,"completedTurns":1,"events":0}), 1)
            );
        }

        #[test]
        fn a_refused_connection_fails_at_the_transport_stage() {
            let scratch = Scratch::new();
            let closed = {
                let listener = TcpListener::bind("127.0.0.1:0").unwrap();
                format!("http://{}", listener.local_addr().unwrap())
            };
            let error = capture(&session(&scratch, &[human(), answer()]), &config(&scratch, &closed)).unwrap_err();
            assert_eq!(stage_of(&error), "transport");
        }

        #[test]
        fn a_response_without_an_id_fails_at_the_acknowledgement_stage() {
            let scratch = Scratch::new();
            let (url, handle, _) = serve(vec![json!({})]);
            let error = capture(&session(&scratch, &[human(), answer()]), &config(&scratch, &url)).unwrap_err();
            handle.join().unwrap();
            assert!(failure_message(&error).contains("stage=transport; cause=invalid-acknowledgement"));
        }

        #[test]
        fn an_unwritable_state_folder_fails_at_the_receipt_write_stage() {
            let scratch = Scratch::new();
            scratch.write("state", "a file where the state folder should be");
            let (url, handle, _) = serve(vec![json!({"id":"d1"})]);
            let error = capture(&session(&scratch, &[human(), answer()]), &config(&scratch, &url)).unwrap_err();
            handle.join().unwrap();
            assert!(failure_message(&error).contains("stage=receipt; cause=write-failed"));
        }

        #[test]
        fn an_exhausted_budget_stops_before_sending_and_leaves_the_turn_pending() {
            let scratch = Scratch::new();
            let (url, handle, bodies) = serve(vec![]);
            let result = capture_within(
                &session(&scratch, &[human(), answer()]),
                &config(&scratch, &url),
                Duration::ZERO,
            )
            .unwrap();
            handle.join().unwrap();
            assert_eq!(
                (result, bodies.lock().unwrap().len()),
                (json!({"saved":0,"pending":1,"completedTurns":1,"events":0}), 0)
            );
        }
    }

    mod run_import_arguments {
        use super::*;

        fn error_of(args: &[&str]) -> String {
            let args: Vec<String> = args.iter().map(|s| s.to_string()).collect();
            run_import(&args).unwrap_err().to_string()
        }

        #[test]
        fn an_unknown_argument() {
            assert_eq!(error_of(&["--bogus"]), "Unknown argument: --bogus");
        }

        #[test]
        fn a_value_option_without_a_value() {
            assert_eq!(error_of(&["--limit"]), "--limit requires a value.");
        }

        #[test]
        fn a_value_option_followed_by_another_option() {
            assert_eq!(error_of(&["--container-tag", "--apply"]), "--container-tag requires a value.");
        }

        #[test]
        fn a_limit_that_is_not_a_number() {
            assert_eq!(error_of(&["--limit", "abc"]), "--limit must be a non-negative integer.");
        }

        #[test]
        fn a_negative_limit() {
            assert_eq!(error_of(&["--limit", "-1"]), "--limit must be a non-negative integer.");
        }

        #[test]
        fn a_document_size_below_the_range() {
            assert_eq!(
                error_of(&["--max-document-chars", "9999"]),
                "--max-document-chars must be an integer from 10000 through 180000."
            );
        }

        #[test]
        fn a_document_size_above_the_range() {
            assert_eq!(
                error_of(&["--max-document-chars", "180001"]),
                "--max-document-chars must be an integer from 10000 through 180000."
            );
        }

        #[test]
        fn a_document_size_that_is_not_a_number() {
            assert_eq!(
                error_of(&["--max-document-chars", "abc"]),
                "--max-document-chars must be an integer from 10000 through 180000."
            );
        }

        #[test]
        fn document_sizes_at_both_edges_pass_the_range_check() {
            let missing = std::env::temp_dir().join(format!("remnifold-capture-missing-{}", uuid::Uuid::new_v4()));
            let home = missing.to_string_lossy().into_owned();
            for size in ["10000", "180000"] {
                assert_eq!(
                    error_of(&["--max-document-chars", size, "--codex-home", &home]),
                    "Codex home directory was not found.",
                    "{size}"
                );
            }
        }

        #[test]
        fn a_missing_codex_home() {
            let missing = std::env::temp_dir().join(format!("remnifold-capture-missing-{}", uuid::Uuid::new_v4()));
            assert_eq!(
                error_of(&["--codex-home", &missing.to_string_lossy()]),
                "Codex home directory was not found."
            );
        }
    }
}
