use crate::common::{Config, api, re, read_settings, text, truncate_utf16};
use crate::locale::{tr, tr_with};
use anyhow::{Context, Result, bail};
use chrono::TimeZone;
use serde_json::{Value, json};
use std::collections::HashSet;
use std::{thread, time::Duration};
use unicode_normalization::UnicodeNormalization;

fn compact(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}
fn choose<'a>(values: &[&'a Value]) -> &'a str {
    values
        .iter()
        .map(|v| text(v))
        .find(|s| !s.is_empty())
        .unwrap_or("")
}
fn strings(v: &Value) -> Vec<String> {
    v.as_array()
        .map(|a| unique(a.iter().filter_map(Value::as_str).map(str::to_owned)))
        .unwrap_or_default()
}
fn unique(values: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut seen = HashSet::new();
    values
        .into_iter()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty() && seen.insert(s.clone()))
        .collect()
}
fn date(s: &str) -> Option<&str> {
    // 索引の公開日時には旧JSと同じT形式のshape guardを維持する。
    re!(r"^\d{4}-\d{2}-\d{2}T")
        .is_match(s)
        .then(|| date_millis(s))
        .flatten()
        .map(|_| s)
}
// 過去のISO/SQLite形式を保持し、比較にだけミリ秒値を使う。
// Date.parseと同様、日付だけはUTC、zoneなし時刻は実行端末のlocalとする。
fn date_millis(s: &str) -> Option<i64> {
    if let Ok(date) = chrono::DateTime::parse_from_rfc3339(s) {
        return Some(date.timestamp_millis());
    }
    // ISOの分精度+offsetも既存APIで有効。offsetを保ったまま秒だけ補う。
    if let Some(parts) = re!(r"^(\d{4}-\d{2}-\d{2}[T ]\d{2}:\d{2})(Z|[+-]\d{2}:\d{2})$").captures(s)
    {
        return chrono::DateTime::parse_from_rfc3339(&format!("{}:00{}", &parts[1], &parts[2]))
            .ok()
            .map(|date| date.timestamp_millis());
    }
    if let Ok(date) = chrono::DateTime::parse_from_rfc2822(s) {
        return Some(date.timestamp_millis());
    }
    if re!(r"^\d{4}-\d{2}-\d{2}$").is_match(s) {
        return chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d")
            .ok()
            .and_then(|d| d.and_hms_opt(0, 0, 0))
            .map(|d| d.and_utc().timestamp_millis());
    }
    if !re!(r"^\d{4}-\d{2}-\d{2}[T ]\d{2}:\d{2}(?::\d{2}(?:\.\d{1,9})?)?$").is_match(s) {
        return None;
    }
    let naive = [
        "%Y-%m-%dT%H:%M:%S%.f",
        "%Y-%m-%d %H:%M:%S%.f",
        "%Y-%m-%dT%H:%M",
        "%Y-%m-%d %H:%M",
    ]
    .iter()
    .find_map(|format| chrono::NaiveDateTime::parse_from_str(s, format).ok())?;
    match chrono::Local.from_local_datetime(&naive) {
        chrono::LocalResult::Single(date) => Some(date.timestamp_millis()),
        // 秋の重複時刻はDate.parse同様に早い方のinstantを選ぶ。
        chrono::LocalResult::Ambiguous(a, b) => {
            Some(a.timestamp_millis().min(b.timestamp_millis()))
        }
        chrono::LocalResult::None => {
            // 春の欠落時刻は遷移前offsetで解釈し、gapの分だけ先へ進める。
            for minutes in (30..=1440).step_by(30) {
                let before = naive.checked_sub_signed(chrono::Duration::minutes(minutes))?;
                if let Some(date) = chrono::Local.from_local_datetime(&before).earliest() {
                    return date
                        .offset()
                        .from_local_datetime(&naive)
                        .single()
                        .map(|d| d.timestamp_millis());
                }
            }
            None
        }
    }
}
pub fn short_text(s: &str, limit: usize) -> String {
    let s = re!(r"<[^>]*>").replace_all(&compact(s), "").to_string();
    if s.encode_utf16().count() <= limit {
        s
    } else {
        format!(
            "{}…",
            truncate_utf16(&s, limit.saturating_sub(1)).trim_end()
        )
    }
}
fn prompt(s: &str, limit: usize) -> String {
    short_text(
        &short_text(s, limit)
            .replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;"),
        limit,
    )
}
fn plain_line(s: &str) -> String {
    let s = re!(r"^\s*(?:#{1,6}\s+|[-*+]\s+|\d+[.)]\s+|>\s*)").replace(s, "");
    let s = re!(r"\[([^\]]+)\]\([^)]+\)").replace_all(&s, "$1");
    re!(r"(?i)^(?:desc|description|task|Rollout context):\s*")
        .replace(&s.replace(['*', '`'], ""), "")
        .trim()
        .to_owned()
}
fn meaningful(s: &str) -> impl Iterator<Item = String> + '_ {
    let mut fenced = false;
    s.lines().filter_map(move |line|{if line.trim_start().starts_with("```"){fenced=!fenced;return None} if fenced||re!(r"^\s*#{1,6}\s").is_match(line)||re!(r"^\s*\[[^\]\n]*\]\((?:thread|codex)://[^)]+\)\s*$").is_match(line){return None} let l=plain_line(line);if l.is_empty()||re!(r"(?i)^(?:(?:Session|Turn|Part|Source(?: SHA-256)?|Imported snapshot|updated_at|rollout_path|cwd|thread_id|git_branch|task_group|task_outcome|keywords)\s*:|rollout_summaries[\\/]|User request|User comment:|Referenced assistant response:|Final assistant response|Codex saved memory import|Historical memory evidence|v\d+$|<|:codex-|::)").is_match(&l){None}else{Some(l)}})
}
fn first(s: &str) -> String {
    meaningful(s).find(|l|!re!(r"^(?:ゆーくん[、,。!！\s]*|ありがとう[。!！\s]*|了解(?:です)?[。!！\s]*|承知しました[。!！\s]*)$").is_match(l)).unwrap_or_default()
}
pub fn index_request_text(s: &str) -> String {
    let projected = crate::capture::project_request_text(s, false);
    let ambient=re!(r#"(?is)<in-app-browser-context\b[^>]*\bsource\s*=\s*["']ambient-ui-state["'][^>]*>.*?</in-app-browser-context\s*>"#).replace_all(&projected,"\n");
    re!(r"(?is)<send_user_message_question_reply\s*>(.*?)</send_user_message_question_reply\s*>")
        .replace_all(&ambient, |c: &regex::Captures| {
            let Ok(v) = serde_json::from_str::<Value>(&c[1]) else {
                return c[0].to_owned();
            };
            let Some(a) = v.as_array() else {
                return c[0].to_owned();
            };
            if a.is_empty()
                || !a
                    .iter()
                    .all(|v| v["answer"].is_string() && !text(&v["question"]).trim().is_empty())
            {
                return c[0].to_owned();
            }
            a.iter()
                .map(|v| {
                    format!(
                        "回答: {}（質問: {}）",
                        compact(text(&v["answer"])),
                        compact(text(&v["question"]))
                    )
                })
                .collect::<Vec<_>>()
                .join(" / ")
        })
        .to_string()
}
fn request_line(request: &str) -> String {
    let projected = index_request_text(request);
    first(
        projected
            .rsplit("### Current user request\n")
            .next()
            .unwrap_or(""),
    )
}
/// 通知後の「続き」ターンの説明。回答の先頭1行を先に置き、直前の人の依頼があれば添える。
/// 回答が空なら空文字を返し、呼び出し側は従来のラベルのままにする。
pub fn continuation_description(answer_line: &str, previous_request_line: &str) -> String {
    if answer_line.is_empty() {
        return String::new();
    }
    if previous_request_line.is_empty() {
        return answer_line.to_owned();
    }
    short_text(
        &format!(
            "{}（直前の依頼: {}）",
            short_text(answer_line, 120),
            previous_request_line
        ),
        180,
    )
}
/// 続きターンの説明を、応答本文と直前の人の依頼本文（なければ空）から作る。
pub fn continuation_index_request(response: &str, previous_user: &str) -> String {
    continuation_description(&first(response), &request_line(previous_user))
}
/// 短い応答の全文が「今まだ待っている・実行中」だけを述べているか。結果を述べる文が
/// 1つでもあれば偽（結果を落とす誤判定を避けるため、取りこぼしは許容する）。
pub fn continuation_wait(response: &str) -> bool {
    let text = response.trim();
    if text.is_empty()
        || text.encode_utf16().count() >= 200
        || text.contains('`')
        || re!(r"(?m)^\s*(?:#{1,6}\s|[-*+•・>|]|\d+[.)．]\s)").is_match(text)
        || re!(r"[?？]").is_match(text)
        // 完了・成果を示す絵文字は、待ちの前に結果を述べている印として扱う。
        || re!(r"[✅🎉📋📝🧹✨]").is_match(text)
    {
        return false;
    }
    let mut waiting = false;
    for sentence in re!(r"[。！!\n]+|\.\s").split(text) {
        let sentence: String = sentence
            .chars()
            .filter(|c| !matches!(*c as u32, 0x1F000..=0x1FFFF | 0x2190..=0x2BFF | 0xFE0F | 0x200D))
            .collect();
        let sentence = sentence.trim();
        if !sentence.chars().any(char::is_alphanumeric)
            || re!(r"^(?:はい|了解|承知|分かり|わかり|ありがとう|お疲れ)(?:です|ました|しました|ございます|様です|さまです)?[、，,\s]*$").is_match(sentence)
        {
            continue;
        }
        // 「開始しました」は待ちの前置きとして許し、その後ろに結果が続けば下で偽にする。
        let rest = re!(r"^.*?(?:開始|起動|投入|送信|依頼|委任)(?:しました|したところ)").replace(sentence, "");
        if re!(r"(?i)済|終わ(?:っ|り)|終了(?:し|です)|完了(?:し|です)|ました|でした|ません|なかっ|取り消|見つか|直し|直す|修正|問題|指摘|成功|失敗|エラー|通過|合格|できま|できた|できて|受理|用意|届いた(?:よ|ので|。|$)|届きました|終え|終了通知|反映|保存|整っ|\b(?:completed?|finished|failed|passed|succeeded|done|errors?|found|fixed|cancel\w*|issues?|saved|cleaned|corrected|draft|weighted|now show)\b").is_match(&rest) {
            return false;
        }
        if re!(r"(?i)待機|待っ(?:て|ておき)|待ち(?:ます|です|中)|(?:実行|処理|進行|動作)中|\bwaiting\b|still (?:running|in progress)|standing by").is_match(&rest) {
            waiting = true;
        } else if !rest.trim().chars().all(|c| !c.is_alphanumeric())
            && !re!(r"(?:報告|連絡|共有|お知らせ|お伝え|確認|対応|続行|再開)(?:し|いた)?ます|次第|出たら").is_match(&rest)
        {
            return false;
        }
    }
    waiting
}
pub fn build_memory_index(
    title: &str,
    request: &str,
    response: &str,
    source_timestamp: &str,
    source_kind: &str,
) -> Value {
    let title = short_text(&crate::capture::project_request_text(title, false), 100);
    let request_line = request_line(request);
    let sections: Vec<_> = unique(
        response
            .lines()
            .filter(|s| re!(r"^#{1,4}\s+").is_match(s))
            .map(plain_line),
    )
    .into_iter()
    .take(4)
    .map(|s| short_text(&s, 60))
    .collect();
    let brief=re!(r"^(?:はい|いいえ|了解(?:です|しました)?|承知しました|ありがとう(?:ございます)?|お疲れ(?:様|さま)(?:です|でした)?|[Oo][Kk]|続けて|お願いします|よろしく(?:お願いします)?)[。！!\s]*$").is_match(&request_line);
    let invocation = request_line.is_empty()
        && re!(r"(?i)^[$/][a-z][a-z0-9_:-]*$")
            .is_match(crate::capture::project_request_text(request, true).trim());
    let detailed = (brief || invocation)
        && (!sections.is_empty()
            || meaningful(response)
                .collect::<Vec<_>>()
                .join(" ")
                .encode_utf16()
                .count()
                >= 160);
    let fallback = if request_line.is_empty() {
        first(response)
    } else {
        String::new()
    };
    let mut v = json!({"version":1,"title":if !title.is_empty()&&!re!(r"(?i)^(?:s|Codex task|Memory [a-f0-9]+)$").is_match(&title){title.clone()}else{short_text(if !request_line.is_empty(){&request_line}else if !fallback.is_empty(){&fallback}else{"保存された記録"},100)},"description":short_text(&if brief&&detailed{format!("{}の継続結果・詳細",if title.is_empty(){"作業"}else{&title})}else if !request_line.is_empty(){request_line.clone()}else{fallback},180),"sections":sections,"recallable":(!request_line.is_empty()||invocation&&detailed)&&(!brief||detailed),"sourceKind":source_kind});
    if let Some(d) = date(source_timestamp) {
        v["sourceUpdatedAt"] = json!(d)
    }
    v
}
fn matching_section(s: &str, terms: &[String]) -> String {
    let r = re!(r"(?m)^(#{1,4})\s+(.+)$");
    let h: Vec<_> = r.captures_iter(s).collect();
    let mut best = 0;
    let mut selected = None;
    for (i, c) in h.iter().enumerate() {
        if c[2].starts_with("Codex saved memory import:") {
            continue;
        }
        let score = matching_topic_terms(&c[2], terms).len();
        if score > best {
            best = score;
            selected = Some(i)
        }
    }
    if let Some(i) = selected {
        let start = h[i].get(0).unwrap().start();
        let end = h
            .iter()
            .skip(i + 1)
            .find(|c| c[1].len() <= h[i][1].len())
            .map(|c| c.get(0).unwrap().start())
            .unwrap_or(s.len());
        s[start..end].to_owned()
    } else {
        s.to_owned()
    }
}
fn section(s: &str, heading: &str, stop: Option<&str>) -> String {
    let marker = format!("### {heading}");
    let Some(start) = s.find(&marker) else {
        return String::new();
    };
    let body = s[start + marker.len()..].trim_start_matches([' ', '\r', '\n']);
    let end = stop.and_then(|v| body.find(v)).unwrap_or(body.len());
    body[..end].to_owned()
}
pub fn document_index(doc: &Value, fallback_container: &str, terms: &[String]) -> Value {
    let m = &doc["metadata"];
    let saved = &m["memoryIndex"];
    let has_saved = saved["version"] == 1;
    let original = choose(&[&doc["content"], &doc["memory"], &doc["summary"]]);
    let content = matching_section(original, terms);
    let request = section(
        &content,
        "User request",
        Some("\n### Final assistant response"),
    );
    let response = section(&content, "Final assistant response", None);
    let heading = re!(r"(?m)^#{1,4}\s+(.+)$")
        .captures_iter(&content)
        .map(|c| c[1].to_owned())
        .collect::<Vec<_>>();
    let heading = heading
        .iter()
        .find(|s| !s.starts_with("Codex saved memory import:"))
        .or(heading.first())
        .cloned()
        .unwrap_or_default();
    let mut index = if has_saved {
        let mut description = text(&saved["description"]).to_owned();
        let degraded = re!(r#"(?i)^<(?:skill|name|path|external_codex_apps_open_page|send_user_message_question_reply)\b|^This block is automatically supplied ambient UI state|<in-app-browser-context\b[^>]*source\s*=\s*["']ambient-ui-state["']"#).is_match(&compact(&description))
            || re!(r"^\[\s*\{").is_match(&compact(&description))
                && re!(r#""questionItemId"\s*:"#).is_match(&description)
                && description.contains("request_user_input_async");
        if degraded {
            description = index_request_text(&request).trim().to_owned();
            if description.is_empty() {
                description = text(&saved["title"]).to_owned();
            }
        }
        let kind = if saved["sourceKind"].is_null() {
            "conversation"
        } else {
            text(&saved["sourceKind"])
        };
        // サーバーは保存した索引の項目を絞って返すため、続きターンかどうかは本文の依頼節から
        // 毎回判定する（本文が無い・応答が欠ける場合は何もしない）。
        // 整理要約などが元ターンの本文を含んでも、会話の記録以外は対象にしない。
        let continuation = kind == "conversation"
            && compact(&request) == crate::claude_transcript::CONTINUATION_LABEL;
        let continuation_line = if continuation && !response.trim().is_empty() {
            continuation_index_request(&response, "")
        } else {
            String::new()
        };
        // recallable は従来どおり固定ラベルから決め、説明だけを回答由来に差し替える。
        let mut v = build_memory_index(
            text(&saved["title"]),
            if continuation {
                crate::claude_transcript::CONTINUATION_LABEL
            } else {
                &description
            },
            "",
            text(&saved["sourceUpdatedAt"]),
            kind,
        );
        if continuation {
            let line = if compact(&description) == crate::claude_transcript::CONTINUATION_LABEL {
                continuation_line.as_str()
            } else {
                description.as_str()
            };
            if !line.is_empty() {
                v["description"] = build_memory_index(
                    text(&saved["title"]),
                    line,
                    "",
                    text(&saved["sourceUpdatedAt"]),
                    kind,
                )["description"]
                    .clone();
            }
        }
        if continuation && continuation_wait(&response) {
            v["lowInformation"] = json!(true)
        }
        v
    } else {
        let dates = unique(
            re!(r"(?m)^updated_at:\s*(\S+)\s*$")
                .captures_iter(original)
                .filter_map(|c| date(&c[1]).map(str::to_owned)),
        );
        let title = if !text(&m["title"]).is_empty() {
            text(&m["title"])
        } else if !text(&doc["title"]).is_empty()
            && !re!(r"(?i)^Memory [a-f0-9]+$").is_match(text(&doc["title"]))
        {
            text(&doc["title"])
        } else {
            heading
                .strip_prefix("Codex saved memory import:")
                .unwrap_or(&heading)
                .trim()
        };
        let req = if request.is_empty() {
            re!(r"(?m)^description:\s*(.+)$")
                .captures(&content)
                .map(|c| c[1].to_owned())
                .unwrap_or_else(|| first(&content))
        } else {
            request.clone()
        };
        let mut v = build_memory_index(
            title,
            &req,
            &response,
            choose(&[
                &m["sourceTimestamp"],
                &m["sourceUpdatedAt"],
                &m["completedAt"],
                &json!(if dates.len() == 1 {
                    dates[0].as_str()
                } else {
                    ""
                }),
            ]),
            if m["type"] == "conversation" {
                "conversation"
            } else {
                "historical-document"
            },
        );
        if request.is_empty() && text(&m["title"]).is_empty() && heading.is_empty() {
            v["recallable"] = json!(false)
        }
        v
    };
    if has_saved && saved["sections"].is_array() {
        index["sections"] = json!(
            saved["sections"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(Value::as_str)
                .take(4)
                .map(|s| short_text(s, 60))
                .collect::<Vec<_>>()
        )
    }
    if saved["recallable"] == false {
        index["recallable"] = json!(false)
    } else if saved["recallable"] == true
        && ((has_saved && saved["sourceKind"] == "organization")
            || text(&index["description"]).is_empty())
    {
        index["recallable"] = json!(true)
    }
    let container = choose(&[
        &doc["containerTag"],
        &doc["containerTags"][0],
        &json!(fallback_container),
    ])
    .to_owned();
    index["id"] = json!(text(&doc["id"]));
    index["containerTag"] = json!(container);
    index["topics"] = json!(if doc["topics"].is_array() {
        strings(&doc["topics"])
    } else if doc["topic"].is_string() {
        strings(&json!([doc["topic"]]))
    } else {
        strings(&m["topics"])
    });
    let p = &doc["provenance"];
    let mut provenance = json!({});
    for (key, value) in [
        ("project", text(&m["project"])),
        ("projectId", choose(&[&p["projectId"], &m["sm_project_id"]])),
        (
            "containerTag",
            choose(&[&p["containerTag"], &index["containerTag"]]),
        ),
        ("filepath", choose(&[&p["filepath"], &m["filepath"]])),
    ] {
        if !value.trim().is_empty() {
            provenance[key] = json!(value.trim())
        }
    }
    if provenance.as_object().is_some_and(|o| !o.is_empty()) {
        index["provenance"] = provenance
    }
    for key in ["createdAt", "updatedAt"] {
        if let Some(d) = date(text(&doc[key])) {
            index[key] = json!(d)
        }
    }
    if index["sourceUpdatedAt"].is_null() {
        for key in ["sourceTimestamp", "sourceUpdatedAt", "completedAt"] {
            if let Some(d) = date(text(&m[key])) {
                index["sourceUpdatedAt"] = json!(d);
                break;
            }
        }
    }
    if m["sessionId"].is_string() {
        index["sessionId"] = m["sessionId"].clone()
    }
    if m["sm_source"].is_string() {
        index["sessionSource"] = m["sm_source"].clone()
    }
    for key in ["turn", "part", "parts"] {
        if m[key].is_i64() || m[key].is_u64() {
            index[key] = m[key].clone()
        }
    }
    index["consolidation"] = json!(m["sm_consolidation"] == true);
    index["sourceMemoryIds"] = json!(if m["sm_consolidation"] == true {
        strings(&m["sourceMemoryIds"])
    } else {
        vec![]
    });
    if let Some(d) = date(text(&m["consolidationCreatedAt"])) {
        index["consolidationCreatedAt"] = json!(d)
    }
    if !text(&doc["searchExcerpt"]).trim().is_empty() {
        index["searchExcerpt"] = json!(short_text(text(&doc["searchExcerpt"]), 240))
    }
    index["evidence"] = json!("historical record; inspect the document before relying on it");
    index
}
pub fn public_index(item: &Value) -> Value {
    let mut v = json!({});
    for k in [
        "id",
        "title",
        "description",
        "containerTag",
        "topics",
        "sections",
        "recallable",
        "sourceUpdatedAt",
        "updatedAt",
        "createdAt",
    ] {
        if !item[k].is_null() {
            v[k] = item[k].clone()
        }
    }
    if item["part"].as_u64().is_some() && item["parts"].as_u64().unwrap_or(0) > 1 {
        v["part"] = item["part"].clone();
        v["parts"] = item["parts"].clone()
    }
    v
}
// 索引項目の見出し語は、索引を書き込む環境の言語（crate::locale）に合わせる。
// 記録の本文・題名・話題は保存時の言語のまま出し、翻訳しない。
pub fn format_index_item(v: &Value) -> String {
    let title = prompt(text(&v["title"]), 100);
    let mut result = format!("- ◪ {title}");
    if !text(&v["description"]).is_empty() && v["description"] != v["title"] {
        result += &format!(
            " — {}: {}",
            tr("search.use_when"),
            prompt(text(&v["description"]), 180)
        )
    }
    let sections = strings(&v["sections"]);
    if !sections.is_empty() {
        let joined = sections
            .iter()
            .take(2)
            .map(|s| prompt(s, 60))
            .collect::<Vec<_>>();
        result += &tr_with(
            "search.covers",
            &[("items", &joined.join(tr("search.separator")))],
        )
    }
    result += &format!("\n  id={}", prompt(text(&v["id"]), 80));
    let topics = strings(&v["topics"]);
    if !topics.is_empty() {
        result += &format!(
            " | topics={}",
            topics
                .iter()
                .take(3)
                .map(|s| prompt(s, 60))
                .collect::<Vec<_>>()
                .join(", ")
        )
    }
    result += &format!(
        " | container={}",
        prompt(
            if text(&v["containerTag"]).is_empty() {
                "unknown"
            } else {
                text(&v["containerTag"])
            },
            160
        )
    );
    let p = &v["provenance"];
    let project = choose(&[&p["project"], &p["projectId"], &p["containerTag"]]);
    if !project.is_empty() {
        result += &format!(" | provenance={}", prompt(project, 160));
        if !text(&p["project"]).is_empty() && !text(&p["projectId"]).is_empty() {
            result += &format!(" ({})", prompt(text(&p["projectId"]), 160))
        }
    }
    result += &format!(
        " | {}={}",
        if v["sourceUpdatedAt"].is_string() {
            "sourceDate"
        } else {
            "storedDate"
        },
        prompt(
            choose(&[
                &v["sourceUpdatedAt"],
                &v["updatedAt"],
                &v["createdAt"],
                &json!(tr("search.unknown_date"))
            ]),
            40
        )
    );
    if v["parts"].as_u64().unwrap_or(0) > 1 {
        result += &format!(" | part={}/{}", v["part"], v["parts"])
    }
    if v["consolidation"] == true {
        result += " | kind=consolidated-checkpoint"
    } else if let Some(kind) = v["sourceKind"]
        .as_str()
        .filter(|k| ["compaction-summary", "mid-turn-message", "question-answer"].contains(k))
    {
        result += &format!(" | kind={kind}")
    }
    if !text(&v["searchExcerpt"]).is_empty() {
        result += &format!(
            "\n  {}: {}",
            // 英語でも「原文（original）」と分かる語を残す。抜粋が保存された原文由来であることを
            // 利用側が見分けられるよう、client 契約もこの語を確認している。
            tr("search.matching_excerpt"),
            prompt(text(&v["searchExcerpt"]), 240)
        )
    }
    result
}
pub fn format_recent_task(v: &Value) -> String {
    let description = if !text(&v["description"]).is_empty() && v["description"] != v["title"] {
        format!(" — {}", prompt(text(&v["description"]), 100))
    } else {
        String::new()
    };
    format!(
        "- ◷ {}{}\n  id={} | project={} | {}={}",
        prompt(text(&v["title"]), 80),
        description,
        prompt(text(&v["id"]), 64),
        prompt(
            choose(&[
                &v["provenance"]["project"],
                &v["provenance"]["projectId"],
                &v["containerTag"]
            ]),
            64
        ),
        if v["sourceUpdatedAt"].is_string() {
            "sourceDate"
        } else {
            "storedDate"
        },
        prompt(
            choose(&[
                &v["sourceUpdatedAt"],
                &v["createdAt"],
                &v["updatedAt"],
                &json!(tr("search.unknown_date"))
            ]),
            40
        )
    )
}

const STOP: &str = "memory memories codex 情報 こと もの これ それ この その あの どの ここ そこ this that ため よう です ます ください する した して れる ある いる 確認 対応 作業 実装 調査";
const AUTO_STOP: &str = "修正 改善 最適化 機能 部分 発見 でき 出来 てい いた たら そう お願い お願いします please fix improve optimize optimization implement implementation investigate";
const AUTO_ACTION: &str = "ので なので から ない 時に とき って うん けど だけ まだ もう また 同じ 今回 前回 こちら それで 続き 続け 再度 問題 チェック 試行 再試行 発生 検索 調べ 大丈夫 再開 実行 結果 原因 みたい おかしい 思う";
const AUTO_CONTEXT: &str = "タイムアウト timeout 入力 エラー error 動作 現象 状態 必要 とき 場合 発生 問題 チェック 再試行 過去 最新 履歴 記憶 全部 全体 内容 情報 日間 ヶ月 か月 以前 以降";
fn has(words: &str, s: &str) -> bool {
    words.split_whitespace().any(|v| v == s)
}
fn stopped(s: &str, automatic: bool) -> bool {
    has(STOP, s) || automatic && (has(AUTO_STOP, s) || has(AUTO_ACTION, s))
}
fn automatic_stop_ranges(query: &str) -> Vec<(usize, usize)> {
    // 分かち書きが「してください」を「てく」「さい」へ分割しても、
    // 既存の隣接する除外語の範囲内にある断片を話題として残さない。
    let mut ranges: Vec<_> = [STOP, AUTO_STOP, AUTO_ACTION]
        .into_iter()
        .flat_map(str::split_whitespace)
        .filter(|s| s.chars().all(|c| !c.is_ascii()))
        .flat_map(|s| {
            query
                .match_indices(s)
                .map(move |(start, _)| (start, start + s.len()))
        })
        .collect();
    ranges.sort_unstable();
    let mut merged: Vec<(usize, usize)> = vec![];
    for (start, end) in ranges {
        if let Some(previous) = merged
            .last_mut()
            .filter(|(_, previous_end)| start <= *previous_end)
        {
            previous.1 = previous.1.max(end);
        } else {
            merged.push((start, end));
        }
    }
    merged
}
fn path_topic(s: &str) -> String {
    let normalized = s.replace('\\', "/");
    let normalized = normalized.trim_end_matches('/');
    let normalized_no_drive = re!(r"(?i)^[a-z]:/").replace(normalized, "");
    let mut parts: Vec<_> = normalized_no_drive
        .split('/')
        .filter(|s| !s.is_empty())
        .collect();
    if normalized.starts_with("//")
        || parts
            .first()
            .is_some_and(|p| p.eq_ignore_ascii_case("users") || p.eq_ignore_ascii_case("home"))
    {
        parts = parts.into_iter().skip(2).collect()
    } else if parts.first() == Some(&"~") {
        parts.remove(0);
    }
    if let Some(i) = parts
        .iter()
        .position(|p| re!(r"(?i)^(?:dev|projects?|workspaces?|repos?|work)$").is_match(p))
    {
        parts.get(i + 1).copied().unwrap_or("").to_owned()
    } else {
        parts.last().copied().unwrap_or("").to_owned()
    }
}
pub fn automatic_search_text(query: &str) -> String {
    let normalized: String = query.nfkc().collect();
    let quoted = re!(r#"(?i)["']([a-z]:[\\/][^\r\n]*?|\\\\[^"'\r\n]*?|/[^\r\n]*?)["']"#)
        .replace_all(&normalized, |c: &regex::Captures| path_topic(&c[1]));
    static PATH_PATTERN: std::sync::OnceLock<fancy_regex::Regex> = std::sync::OnceLock::new();
    let pattern = PATH_PATTERN.get_or_init(|| fancy_regex::Regex::new(
        r#"(?i)(?<![A-Za-z0-9_])[a-z]:[\\/][^\s"'<>|]+|\\\\[^\s"'<>|]+|(?<![:A-Za-z0-9_/])(?:~)?/[^\s"'<>|]+"#,
    )
    .unwrap());
    pattern
        .replace_all(&quoted, |c: &fancy_regex::Captures<str>| path_topic(&c[0]))
        .to_string()
}
fn words(s: &str) -> Vec<(String, usize, usize)> {
    let segmenter = icu_segmenter::WordSegmenter::new_auto(Default::default());
    let boundaries: Vec<_> = segmenter.segment_str(s).collect();
    boundaries
        .windows(2)
        .filter_map(|pair| {
            let word = &s[pair[0]..pair[1]];
            if word.chars().any(char::is_alphanumeric) {
                Some((word.to_lowercase(), pair[0], pair[1]))
            } else {
                None
            }
        })
        .collect()
}
pub fn query_terms(query: &str, automatic: bool) -> Vec<String> {
    let query = if automatic {
        automatic_search_text(query)
    } else {
        query.to_owned()
    };
    let identifiers: Vec<_> = if automatic {
        re!(r"(?i)\b[a-z\d]+(?:[._-][a-z\d]+)+\b")
            .find_iter(&query)
            .map(|m| (m.as_str().to_lowercase(), m.start(), m.end()))
            .collect()
    } else {
        vec![]
    };
    let stop_ranges = if automatic {
        automatic_stop_ranges(&query)
    } else {
        vec![]
    };
    let useful: Vec<_> = words(&query)
        .into_iter()
        .filter(|(w, start, end)| {
            w.encode_utf16().count() >= 2
                && !stopped(w, automatic)
                && !stop_ranges.iter().any(|(a, b)| start >= a && end <= b)
                && !identifiers.iter().any(|(_, a, b)| start >= a && start < b)
        })
        .collect();
    let japanese = re!(r"^[\p{Han}\p{Hiragana}\p{Katakana}ー]+$");
    let mut compounded = HashSet::new();
    let mut compounds = vec![];
    for pair in useful.windows(2) {
        let (a, _, end) = &pair[0];
        let (b, start, _) = &pair[1];
        if end == start && japanese.is_match(a) && japanese.is_match(b) {
            compounds.push(format!("{a}{b}"));
            compounded.insert(a.clone());
            compounded.insert(b.clone());
        }
    }
    unique(
        identifiers
            .into_iter()
            .map(|(s, _, _)| s)
            .chain(
                useful
                    .into_iter()
                    .filter(|(s, _, _)| !compounded.contains(s))
                    .map(|(s, _, _)| s),
            )
            .chain(compounds),
    )
    .into_iter()
    .filter(|s| !stopped(s, automatic))
    .take(30)
    .collect()
}
pub fn recall_topic_terms(query: &str) -> Vec<String> {
    let terms = query_terms(query, true);
    if query.trim().eq_ignore_ascii_case("timeout") || query.trim() == "タイムアウト" {
        return terms;
    }
    terms
        .into_iter()
        .filter(|term| {
            !has(AUTO_CONTEXT, term)
                && words(term).iter().any(|(s, _, _)| {
                    s.encode_utf16().count() >= 2
                        && !s.chars().all(|c| c.is_ascii_digit())
                        && !has(AUTO_CONTEXT, s)
                        && !stopped(s, true)
                })
        })
        .collect()
}
fn normalized(s: &str) -> String {
    re!(r"[._-]+")
        .replace_all(&s.nfkc().collect::<String>().to_lowercase(), " ")
        .to_string()
}
struct PreparedTerm<'a> {
    original: &'a str,
    normalized: String,
    token_like: bool,
    ends_ascii_digit: bool,
    weight: usize,
}
fn prepare_terms(terms: &[String]) -> (Vec<PreparedTerm<'_>>, usize) {
    let prepared: Vec<_> = terms
        .iter()
        .map(|term| {
            let normalized = normalized(term);
            PreparedTerm {
                original: term,
                token_like: re!(r"^[a-z\d ]+$").is_match(&normalized),
                ends_ascii_digit: normalized.ends_with(|c: char| c.is_ascii_digit()),
                normalized,
                weight: term.encode_utf16().count().min(12),
            }
        })
        .collect();
    let total = prepared.iter().map(|term| term.weight).sum();
    (prepared, total)
}
fn matching_prepared_terms<'a, 't>(
    s: &str,
    terms: &'a [PreparedTerm<'t>],
) -> Vec<&'a PreparedTerm<'t>> {
    let s = normalized(s);
    terms
        .iter()
        .filter(|term| {
            let t = &term.normalized;
            if !term.token_like {
                return s.contains(t);
            }
            s.match_indices(t).any(|(pos, _)| {
                let before = s[..pos].chars().next_back();
                let after = s[pos + t.len()..].chars().next();
                !before.is_some_and(|c| c.is_ascii_alphanumeric())
                    && !after.is_some_and(|c| {
                        if term.ends_ascii_digit {
                            c.is_ascii_alphanumeric()
                        } else {
                            c.is_ascii_alphabetic()
                        }
                    })
            })
        })
        .collect()
}
pub fn matching_topic_terms(s: &str, terms: &[String]) -> Vec<String> {
    let (prepared, _) = prepare_terms(terms);
    matching_prepared_terms(s, &prepared)
        .into_iter()
        .map(|term| term.original.to_owned())
        .collect()
}

fn timeout(options: &Value) -> Result<u64> {
    let mut timeout = options["timeoutMs"].as_u64().unwrap_or(8000);
    if let Some(deadline) = options["deadlineEpochMs"].as_u64() {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_millis() as u64;
        let remaining = deadline.saturating_sub(now);
        if remaining < 250 {
            bail!("Memory request deadline exceeded")
        }
        timeout = timeout.min(remaining).min(4000)
    }
    Ok(timeout)
}
fn request(config: &Config, path: &str, body: Option<&Value>, options: &Value) -> Result<Value> {
    let method = if body.is_some() { "POST" } else { "GET" };
    let Some(deadline) = options["deadlineEpochMs"].as_u64() else {
        // 締切のない呼び出し（MCP の手動検索など）は従来どおり 1 回だけ送る。
        return api(config, path, method, body, timeout(options)?);
    };
    // 締切のある呼び出し（フックの想起）: 複数プロセスの同時起動で D1 が過負荷（503/429）になるため、
    // (1) プロセス間で同時に API へ出す読み取り数を絞り、(2) 一時エラーは締切内で短く再試行する。
    // どちらも締切を超えて待たない。待ち切れなければエラーを返し、呼び出し側が通知して続行する（フェイルオープン）。
    let locks = config.roots.state_dir("recall-locks");
    let mut attempt = 0;
    loop {
        let milliseconds = timeout(options)?;
        let give_up_at = std::time::Instant::now()
            + Duration::from_millis(
                remaining_ms(deadline).saturating_sub(crate::throttle::MIN_ATTEMPT_MS),
            );
        let permit = crate::throttle::acquire(&locks, crate::throttle::SLOTS, give_up_at)
            .map_err(|_| anyhow::anyhow!("Memory request deadline exceeded"))?;
        // スロット待ちで時間を使ったため、送信直前に残り時間から試行の上限を計り直す。
        let milliseconds = milliseconds.min(timeout(options)?);
        let result = api(config, path, method, body, milliseconds);
        // 再試行の待ち時間はスロットを持たない（他のプロセスに譲る）。
        drop(permit);
        let error = match result {
            Err(error) => error,
            ok => return ok,
        };
        let (status, retry_after) = match error.downcast_ref::<crate::common::ApiError>() {
            Some(e) => (e.status, e.retry_after_ms),
            None => (None, None),
        };
        if attempt + 1 >= crate::throttle::MAX_ATTEMPTS
            || !crate::throttle::retryable_status(status)
        {
            return Err(error);
        }
        match crate::throttle::retry_delay(attempt, retry_after, remaining_ms(deadline)) {
            Some(delay) => thread::sleep(Duration::from_millis(delay)),
            None => return Err(error),
        }
        attempt += 1;
    }
}
fn remaining_ms(deadline: u64) -> u64 {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64);
    deadline.saturating_sub(now)
}
pub fn discover_search_containers(config: &Config) -> Result<Value> {
    discover(config, &json!({}))
}
fn discover(config: &Config, options: &Value) -> Result<Value> {
    let response = request(config, "/v3/container-tags", None, options)
        .context("Remnifold space discovery failed; global topic search was not performed")?;
    let spaces=response["spaces"].as_array().context("Remnifold space discovery returned an invalid response; global topic search was not performed")?;
    let tags = unique(
        spaces
            .iter()
            .filter(|s| {
                s["containerTag"].is_string()
                    && (s["memoryCount"].is_null()
                        || s["memoryCount"]
                            .as_f64()
                            .or_else(|| text(&s["memoryCount"]).parse().ok())
                            .unwrap_or(0.)
                            > 0.)
            })
            .map(|s| text(&s["containerTag"]).to_owned()),
    );
    Ok(json!({"tags":tags,"complete":spaces.len()<100,"returnedCount":spaces.len()}))
}
#[derive(Clone)]
struct Candidate {
    row: Value,
    index: Value,
    rank: usize,
    relevance: f64,
    index_relevance: f64,
    matches: Vec<String>,
    project_only: bool,
}
fn score(candidate: &mut Candidate, terms: &[PreparedTerm<'_>], total: usize, automatic: bool) {
    let index = &candidate.index;
    let mut project = String::new();
    if !automatic {
        project = text(&index["provenance"]["project"]).to_owned();
        if project.is_empty() {
            if let Some(c) = re!(r"(?i)^repo_(.+)__[a-f0-9]{16}$")
                .captures(text(&index["provenance"]["projectId"]))
            {
                project = c[1].to_owned()
            }
        }
    }
    let base = format!(
        "{} {} {} {} {}",
        text(&index["title"]),
        text(&index["description"]),
        strings(&index["sections"]).join(" "),
        strings(&index["topics"]).join(" "),
        project
    );
    let weight = |terms: &[&PreparedTerm<'_>]| {
        if terms.is_empty() {
            0.
        } else {
            terms.iter().map(|term| term.weight).sum::<usize>() as f64 / total as f64
        }
    };
    candidate.index_relevance = weight(&matching_prepared_terms(&base, terms));
    let matches =
        matching_prepared_terms(&format!("{base} {}", text(&index["searchExcerpt"])), terms);
    candidate.relevance = weight(&matches);
    candidate.matches = matches
        .into_iter()
        .map(|term| term.original.to_owned())
        .collect();
    candidate.project_only = !project.is_empty()
        && !terms.is_empty()
        && matching_prepared_terms(&project, terms).len() == terms.len()
}
fn semantic(c: &Candidate, minimum: f64) -> bool {
    c.row["semanticSimilarity"]
        .as_f64()
        .is_some_and(|v| v >= minimum)
}
fn lexical(c: &Candidate) -> bool {
    c.row["lexicalSimilarity"].is_number()
}
fn date_number(s: &str) -> i64 {
    date_millis(s).unwrap_or(i64::MIN)
}
fn compare_date(a: &Value, b: &Value, key: &str) -> std::cmp::Ordering {
    date_number(text(&a[key])).cmp(&date_number(text(&b[key])))
}
fn latest(candidates: Vec<Candidate>) -> Vec<Candidate> {
    let mut latest = std::collections::HashMap::<String, usize>::new();
    let keys: Vec<_> = candidates
        .iter()
        .map(|c| {
            let i = &c.index;
            if i["consolidation"] == true
                || text(&i["sessionId"]).is_empty()
                || !i["turn"].is_number()
                || !i["part"].is_number()
            {
                None
            } else {
                Some(
                    json!([
                        choose(&[&i["provenance"]["projectId"], &i["containerTag"]]),
                        i["sessionId"],
                        i["turn"],
                        i["part"]
                    ])
                    .to_string(),
                )
            }
        })
        .collect();
    for (pos, key) in keys.iter().enumerate() {
        if let Some(key) = key {
            let update = latest
                .get(key)
                .map(|old| {
                    let a = &candidates[pos].index;
                    let b = &candidates[*old].index;
                    compare_date(a, b, "sourceUpdatedAt")
                        .then_with(|| compare_date(a, b, "createdAt"))
                        .then_with(|| compare_date(a, b, "updatedAt"))
                        .is_gt()
                })
                .unwrap_or(true);
            if update {
                latest.insert(key.clone(), pos);
            }
        }
    }
    candidates
        .into_iter()
        .enumerate()
        .filter(|(pos, _)| {
            keys[*pos]
                .as_ref()
                .map(|key| latest[key] == *pos)
                .unwrap_or(true)
        })
        .map(|(_, c)| c)
        .collect()
}
fn source_date(index: &Value) -> i64 {
    date_number(choose(&[&index["sourceUpdatedAt"], &index["updatedAt"]]))
}
/// 待ちだけの記録（lowInformation）を後ろへ回す。
fn compare_low_information(a: &Candidate, b: &Candidate) -> std::cmp::Ordering {
    (a.index["lowInformation"] == true).cmp(&(b.index["lowInformation"] == true))
}
fn compare_project(a: &Candidate, b: &Candidate) -> std::cmp::Ordering {
    b.project_only.cmp(&a.project_only).then_with(|| {
        if a.project_only && b.project_only {
            source_date(&b.index).cmp(&source_date(&a.index))
        } else {
            std::cmp::Ordering::Equal
        }
    })
}
/// 今のセッションだけを許す指定（自動想起）の絞り込み。送信と retain のどちらも呼び出し側が automatic で守る。
/// 今の ID に上限は付かず、旧 ID（再開で変わった同じ会話の ID）には時刻の上限（until）が付く。
#[derive(Default)]
struct SessionFilter {
    ids: Vec<(String, Option<(i64, String)>)>,
    source: String,
}
impl SessionFilter {
    // 今の ID（onlySessionId）が空なら絞り込みなし。旧 ID は重複を除き、今の ID を含めて最大 8 件、ID は 160 バイトまで。
    // until が空なら上限なし、解釈できない旧 ID は使わない（fail closed）。
    fn from_options(options: &Value) -> Self {
        let mut current = text(&options["onlySessionId"]).trim();
        // 手動検索（MCP の sessionId）は、自動想起の指定が無いときだけ今の ID として扱う。
        if current.is_empty() && options["automatic"] != true {
            current = text(&options["sessionId"]).trim();
        }
        if current.is_empty() {
            return Self::default();
        }
        let mut ids: Vec<(String, Option<(i64, String)>)> = vec![(current.to_string(), None)];
        for entry in options["onlySessionIds"].as_array().into_iter().flatten() {
            let id = text(&entry["id"]).trim();
            let until = text(&entry["until"]).trim();
            let bound = if until.is_empty() {
                None
            } else {
                date_millis(until).map(|m| (m, until.to_string()))
            };
            let usable = until.is_empty() || bound.is_some();
            if !id.is_empty()
                && id.len() <= 160
                && usable
                && !ids.iter().any(|s| s.0 == id)
                && ids.len() < 8
            {
                ids.push((id.to_string(), bound))
            }
        }
        // 種別（記録の sm_source: codex / claude-code）が分かるときは (種別, sessionId) の組で絞る。
        let source = text(&options["onlySessionSource"]).trim().to_string();
        Self { ids, source }
    }
    fn is_active(&self) -> bool {
        !self.ids.is_empty()
    }
    // サーバーへ渡す絞り込み。複数 ID は sessionIds（上限は sessionUntil、原文のまま）で、1 件なら従来の sessionId で送る。
    fn request_fields(&self) -> Value {
        let mut fields = json!({});
        if self.ids.len() > 1 {
            fields["sessionIds"] = json!(self.ids.iter().map(|s| s.0.as_str()).collect::<Vec<_>>());
            let until: serde_json::Map<String, Value> = self
                .ids
                .iter()
                .filter_map(|(id, bound)| bound.as_ref().map(|b| (id.clone(), json!(b.1))))
                .collect();
            if !until.is_empty() {
                fields["sessionUntil"] = Value::Object(until)
            }
        } else if let Some((id, _)) = self.ids.first() {
            fields["sessionId"] = json!(id)
        }
        if self.is_active() && !self.source.is_empty() {
            fields["sessionSource"] = json!(self.source)
        }
        fields
    }
    fn apply_to(&self, body: &mut Value) {
        for (key, value) in self.request_fields().as_object().into_iter().flatten() {
            body[key] = value.clone()
        }
    }
    // 旧サーバーは未知の引数を無視するため、クライアント側でも絞る。sessionId の無い記録は一致しない（fail closed）。
    // 種別が返った候補だけを突き合わせ、返らない候補は sessionId の一致だけで通す。
    // 上限があるときは、元ターンの時刻（索引の sourceUpdatedAt）が上限以下のものだけを通す。無い・解釈できない記録は落とす。
    fn accepts(&self, index: &Value) -> bool {
        self.ids.iter().any(|(id, bound)| {
            id == text(&index["sessionId"])
                && bound.as_ref().is_none_or(|(until, _)| {
                    date_millis(text(&index["sourceUpdatedAt"])).is_some_and(|t| t <= *until)
                })
        }) && (self.source.is_empty()
            || text(&index["sessionSource"]).is_empty()
            || text(&index["sessionSource"]) == self.source)
    }
}
// 8 件ずつ区切り、区切りごとに全員の完了を待ってから次へ進む。skip の項目は spawn せず None を返す。結果は入力順。
fn fan_out<T: Sync, R: Send>(
    items: &[T],
    skip: impl Fn(&T) -> bool,
    job: impl Fn(&T) -> Result<R> + Sync,
) -> Vec<Option<Result<R>>> {
    let job = &job;
    let mut out = Vec::with_capacity(items.len());
    for chunk in items.chunks(8) {
        let responses = std::thread::scope(|scope| {
            let handles: Vec<_> = chunk
                .iter()
                .map(|item| (!skip(item)).then(|| scope.spawn(move || job(item))))
                .collect();
            handles
                .into_iter()
                .map(|h| {
                    h.map(|h| {
                        h.join()
                            .unwrap_or_else(|_| Err(anyhow::anyhow!("Memory request worker failed")))
                    })
                })
                .collect::<Vec<_>>()
        });
        out.extend(responses)
    }
    out
}
pub fn search_index(config: &Config, options: &Value) -> Result<Value> {
    let automatic = options["automatic"] == true;
    let mut query = truncate_utf16(text(&options["query"]).trim(), 1000);
    if automatic {
        query = automatic_search_text(&query)
    }
    let terms = if automatic {
        recall_topic_terms(&query)
    } else {
        query_terms(&query, false)
    };
    if automatic && terms.is_empty() {
        query.clear()
    }
    let container = text(&options["containerTag"]);
    let mut result = json!({"query":query,"containerTag":if container.is_empty(){Value::Null}else{json!(container)},"searchScope":"none","searchedContainers":[],"failedContainers":[],"failedDocuments":[],"spaceDiscoveryComplete":true,"results":[],"total":0});
    if query.is_empty() {
        return Ok(result);
    }
    let (prepared_terms, total_weight) = prepare_terms(&terms);
    let settings = if options["settings"].is_object() {
        options["settings"].clone()
    } else {
        read_settings(config)
    };
    let numeric_limit = |value: &Value| {
        value
            .as_f64()
            .filter(|v| v.is_finite() && *v >= 0.)
            .map(|v| v.floor() as usize)
    };
    let limit = numeric_limit(&options["limit"])
        .or_else(|| numeric_limit(&settings["maxMemories"]))
        .unwrap_or(3);
    let minimum = settings["minimumSimilarity"].as_f64().unwrap_or(0.7);
    // 今のセッションだけを許す指定では、サーバーにも sessionId を渡して候補窓を決める前に絞らせる。
    let session = SessionFilter::from_options(options);
    let mut global = None;
    if container.is_empty() {
        let mut body = json!({"allContainers":true,"q":query,"limit":40});
        if automatic {
            body["indexOnly"] = json!(true);
        }
        if session.is_active() {
            session.apply_to(&mut body);
        }
        match request(config, "/v4/search", Some(&body), options) {
            Ok(response) => {
                if response["searchScope"] == "all-containers" {
                    if !response["results"].is_array()
                        || !response["searchedContainers"].is_array()
                        || response["spaceDiscoveryComplete"] != true
                    {
                        bail!("Invalid global memory search response")
                    }
                    global = Some(response)
                }
            }
            Err(error) => {
                let unsupported =
                    error
                        .downcast_ref::<crate::common::ApiError>()
                        .is_some_and(|e| {
                            matches!(e.status, Some(404 | 501))
                                || e.status == Some(400) && e.unsupported_global_search
                        });
                if !unsupported {
                    return Err(error);
                }
            }
        }
    }
    let discovery = if let Some(g) = &global {
        json!({"tags":strings(&g["searchedContainers"]),"complete":true,"returnedCount":g["searchedContainers"].as_array().unwrap().len()})
    } else if !container.is_empty() {
        json!({"tags":[container],"complete":true,"returnedCount":1})
    } else {
        discover(config, options)?
    };
    let tags = strings(&discovery["tags"]);
    let mut failed = vec![];
    let mut candidates = vec![];
    let mut add = |response: &Value, tag: &str| -> Result<()> {
        let rows = response["results"]
            .as_array()
            .context("Invalid memory search response")?;
        for (rank, row) in rows.iter().enumerate() {
            candidates.push(Candidate {
                row: row.clone(),
                index: document_index(row, tag, &[]),
                rank,
                relevance: 0.,
                index_relevance: 0.,
                matches: vec![],
                project_only: false,
            })
        }
        Ok(())
    };
    if let Some(g) = &global {
        add(g, "")?
    } else {
        let responses = fan_out(
            &tags,
            |_| false,
            |tag| {
                let mut body = json!({"containerTag":tag,"q":query,"limit":20});
                if automatic {
                    body["indexOnly"] = json!(true);
                }
                if session.is_active() {
                    session.apply_to(&mut body);
                }
                request(config, "/v4/search", Some(&body), options)
            },
        );
        for (tag, response) in tags.iter().zip(responses) {
            if !matches!(response, Some(Ok(r)) if add(&r, tag).is_ok()) {
                failed.push(tag.clone())
            }
        }
        if !tags.is_empty() && failed.len() == tags.len() {
            bail!("Remnifold search unavailable for all requested spaces")
        }
    }
    // 今のセッションだけを許す指定では、改訂選択・件数上限・ハイドレーションより前に絞る。
    // sessionId の無い記録は一致しないため落ちる（fail closed）。
    if session.is_active() {
        candidates.retain(|c| session.accepts(&c.index))
    }
    for c in &mut candidates {
        score(c, &prepared_terms, total_weight, automatic)
    }
    candidates.retain(|c| {
        !text(&c.index["id"]).is_empty()
            && !text(&c.index["containerTag"]).is_empty()
            && (c.row["metadata"]["memoryIndex"]["version"] != 1
                || semantic(c, minimum)
                || lexical(c)
                || c.relevance > 0.)
    });
    if automatic {
        candidates = latest(candidates)
    }
    candidates.sort_by(|a, b| {
        b.relevance
            .total_cmp(&a.relevance)
            .then_with(|| compare_project(a, b))
            .then_with(|| compare_low_information(a, b))
            .then_with(|| {
                b.row["semanticSimilarity"]
                    .as_f64()
                    .unwrap_or(-1.)
                    .total_cmp(&a.row["semanticSimilarity"].as_f64().unwrap_or(-1.))
            })
            .then(a.rank.cmp(&b.rank))
    });
    let mut seen = HashSet::new();
    candidates.retain(|c| {
        seen.insert(format!(
            "{}:{}",
            text(&c.index["containerTag"]),
            text(&c.index["id"])
        ))
    });
    candidates.truncate((limit * 8).clamp(20, 80));
    let mut failed_documents = vec![];
    let responses = fan_out(
        &candidates,
        |c| c.row["metadata"]["memoryIndex"]["version"] == 1,
        |c| {
            let id = text(&c.index["id"]);
            let path = format!("/v3/documents/{}", encode(id));
            request(config, &path, None, options).and_then(|d| {
                if text(&d["id"]) != id || !d["content"].is_string() {
                    bail!("Invalid memory document response")
                }
                Ok(d)
            })
        },
    );
    for (c, response) in candidates.iter_mut().zip(responses) {
        if let Some(response) = response {
            match response {
                Ok(d) => c.index = document_index(&d, text(&c.index["containerTag"]), &terms),
                Err(_) => {
                    failed_documents.push(text(&c.index["id"]).to_owned());
                    c.index["title"] = json!(if text(&c.row["metadata"]["title"]).is_empty() {
                        "保存された記録"
                    } else {
                        text(&c.row["metadata"]["title"])
                    });
                    c.index["description"] = json!("");
                    c.index["recallable"] = json!(false)
                }
            }
            score(c, &prepared_terms, total_weight, automatic)
        }
    }
    if automatic {
        candidates = latest(candidates)
    }
    candidates.retain(|c| {
        (semantic(c, minimum) || lexical(c) || c.relevance > 0.)
            && (!automatic || c.index["recallable"] == true && c.relevance > 0.)
    });
    candidates.sort_by(|a, b| {
        b.relevance
            .total_cmp(&a.relevance)
            .then_with(|| compare_project(a, b))
            .then_with(|| compare_low_information(a, b))
            .then_with(|| b.index_relevance.total_cmp(&a.index_relevance))
            .then_with(|| {
                if automatic {
                    (b.index["consolidation"] == true).cmp(&(a.index["consolidation"] == true))
                } else {
                    std::cmp::Ordering::Equal
                }
            })
            .then_with(|| {
                b.row["semanticSimilarity"]
                    .as_f64()
                    .unwrap_or(-1.)
                    .total_cmp(&a.row["semanticSimilarity"].as_f64().unwrap_or(-1.))
            })
            .then(a.rank.cmp(&b.rank))
            .then_with(|| compare_date(&b.index, &a.index, "consolidationCreatedAt"))
            .then_with(|| source_date(&b.index).cmp(&source_date(&a.index)))
    });
    let mut selected: Vec<Candidate> = vec![];
    let mut seen = HashSet::new();
    for c in candidates {
        if !seen.insert(format!(
            "{}:{}",
            text(&c.index["containerTag"]),
            text(&c.index["id"])
        )) {
            continue;
        }
        if automatic
            && c.index["consolidation"] != true
            && selected.iter().any(|checkpoint| {
                checkpoint.index["consolidation"] == true
                    && checkpoint.index["sourceMemoryIds"]
                        .as_array()
                        .is_some_and(|ids| {
                            ids.iter()
                                .filter_map(Value::as_str)
                                .map(str::trim)
                                .any(|id| !id.is_empty() && id == text(&c.index["id"]))
                        })
                    && c.matches
                        .iter()
                        .all(|term| checkpoint.matches.contains(term))
            })
        {
            continue;
        }
        selected.push(c);
        if selected.len() >= limit.clamp(1, 20) {
            break;
        }
    }
    result["searchScope"] = json!(if !container.is_empty() {
        "explicit-container"
    } else if global.is_some() {
        "all-containers"
    } else {
        "all-discovered-containers"
    });
    result["searchedContainers"] = json!(tags);
    result["failedContainers"] = json!(failed);
    result["failedDocuments"] = json!(failed_documents);
    result["spaceDiscoveryComplete"] = discovery["complete"].clone();
    result["discoveredContainerCount"] = discovery["returnedCount"].clone();
    result["total"] = json!(selected.len());
    result["results"] = json!(selected.into_iter().map(|c| c.index).collect::<Vec<_>>());
    Ok(result)
}
fn encode(s: &str) -> String {
    let mut encoded = String::new();
    for byte in s.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&byte) {
            encoded.push(byte as char)
        } else {
            encoded += &format!("%{byte:02X}")
        }
    }
    encoded
}
pub fn format_search_result(result: &Value) -> String {
    let rows = result["results"].as_array().cloned().unwrap_or_default();
    let mut output = if rows.is_empty() {
        tr("search.no_results").to_owned()
    } else {
        rows.iter()
            .map(format_index_item)
            .collect::<Vec<_>>()
            .join("\n")
    };
    let spaces = result["failedContainers"]
        .as_array()
        .map(Vec::len)
        .unwrap_or(0);
    let documents = result["failedDocuments"]
        .as_array()
        .map(Vec::len)
        .unwrap_or(0);
    if spaces + documents > 0 {
        output += &format!(
            "\n{}",
            tr_with(
                "recall.incomplete",
                &[
                    ("spaces", &spaces.to_string()),
                    ("documents", &documents.to_string()),
                ],
            )
        );
    }
    if result["spaceDiscoveryComplete"] == false {
        output += "\n";
        output += tr("search.space_limit");
    }
    output += "\nWhen an entry appears applicable, read the original with getDocument(documentId), validate it against the current implementation, and reuse the parts that still fit.";
    output
}
pub fn recent_task_index(config: &Config, options: &Value) -> Result<Value> {
    let limit = options["limit"].as_u64().unwrap_or(2) as usize;
    let session = text(&options["sessionId"]);
    let mut body = json!({"projection":"index","recentTasks":true,"page":1,"limit":limit});
    if !session.trim().is_empty() {
        body["excludeSessionId"] = json!(session.trim())
    }
    let response = request(config, "/v3/documents/list", Some(&body), options)?;
    if response["recentTasks"] != true {
        return Ok(json!([]));
    }
    let documents = response["documents"]
        .as_array()
        .context("Invalid recent task response")?;
    Ok(json!(
        documents
            .iter()
            .map(|d| document_index(d, "", &[]))
            .filter(|i| !text(&i["id"]).is_empty()
                && !text(&i["containerTag"]).is_empty()
                && i["recallable"] == true
                && i["consolidation"] != true
                && (session.is_empty() || text(&i["sessionId"]) != session))
            .take(limit)
            .collect::<Vec<_>>()
    ))
}
pub fn list_index(config: &Config, options: &Value) -> Result<Value> {
    let mut body = json!({"page":options["page"].as_u64().unwrap_or(1),"limit":options["limit"].as_u64().unwrap_or(10),"projection":"index"});
    for key in ["containerTag", "topic"] {
        if !text(&options[key]).is_empty() {
            body[key] = options[key].clone()
        }
    }
    let response = request(config, "/v3/documents/list", Some(&body), options)?;
    let documents = response["documents"]
        .as_array()
        .context("Invalid memory document-list response")?;
    let mut v = json!({"documents":documents.iter().map(|d|public_index(&document_index(d,text(&options["containerTag"]),&[]))).collect::<Vec<_>>(),"containerTag":body.get("containerTag"),"topic":body.get("topic"),"listScope":if body.get("containerTag").is_some(){"explicit-container"}else{"all-containers"}});
    if let Some(p) = response.get("pagination") {
        v["pagination"] = p.clone()
    }
    Ok(v)
}
pub fn list_topics(config: &Config, options: &Value) -> Result<Value> {
    let suffix = if options.get("page").is_some() || options.get("limit").is_some() {
        format!(
            "?page={}&limit={}",
            options["page"].as_u64().unwrap_or(1),
            options["limit"].as_u64().unwrap_or(100)
        )
    } else {
        String::new()
    };
    let response = request(config, &format!("/v4/topics{suffix}"), None, options)?;
    let topics = response["topics"]
        .as_array()
        .context("Invalid memory topic-list response")?;
    if response["unclassifiedCount"].as_u64().is_none()
        || topics
            .iter()
            .any(|t| text(&t["topic"]).is_empty() || t["documentCount"].as_u64().is_none())
    {
        bail!("Invalid memory topic-list response")
    }
    let mut v = json!({"topics":topics.iter().map(|t|json!({"topic":t["topic"],"documentCount":t["documentCount"]})).collect::<Vec<_>>(),"unclassifiedCount":response["unclassifiedCount"]});
    if let Some(p) = response.get("pagination") {
        v["pagination"] = p.clone()
    }
    Ok(v)
}
pub fn read_document(config: &Config, id: &str) -> Result<Value> {
    read_document_page(config, id, None)
}

pub fn read_document_page(config: &Config, id: &str, source_cursor: Option<&str>) -> Result<Value> {
    if source_cursor.is_some_and(|cursor| cursor.is_empty() || cursor.len() > 2048) {
        bail!("Invalid organization source cursor.");
    }
    let mut path = format!("/v3/documents/{}", encode(id));
    if let Some(cursor) = source_cursor {
        path += &format!("?sourceCursor={}", encode(cursor));
    }
    let document = request(config, &path, None, &json!({}))?;
    if source_cursor.is_some() {
        let page = document.get("organizationSources").ok_or_else(|| anyhow::anyhow!(
            "Organization source paging is unavailable; retrieve the summary again with a supported server."
        ))?;
        if document.get("content").is_some() {
            bail!(
                "Organization source paging is unavailable; retrieve the summary again with a supported server."
            );
        }
        let page = organization_source_page(page, id)?;
        return Ok(
            json!({"text":format!("Organization sources (use getDocument for each ID and truncated filepath; pass nextCursor as sourceCursor to continue):\n{}",serde_json::to_string(&page)?),
            "document":{"id":id,"organizationSources":page}}),
        );
    }
    let index = document_index(&document, "", &[]);
    let mut content = crate::capture::project_document_content(choose(&[
        &document["content"],
        &document["summary"],
    ]));
    let m = &document["metadata"];
    if m["captureVersion"] == 2
        && m["title"].is_string()
        && m["sessionId"].is_string()
        && (m["turn"].is_i64() || m["turn"].is_u64())
    {
        let title = format!("# {}", text(&m["title"]));
        let prefix = format!(
            "{title}\n\nSession: {}\nTurn: {}\n\n",
            text(&m["sessionId"]),
            m["turn"]
        );
        let has_parts = m.get("part").is_some() || m.get("parts").is_some();
        let prefix = if has_parts && m["part"].is_number() && m["parts"].is_number() {
            format!("{prefix}Part: {}/{}\n\n", m["part"], m["parts"])
        } else if has_parts {
            String::new()
        } else {
            prefix
        };
        if !prefix.is_empty() {
            if let Some(tail) = content.strip_prefix(&prefix) {
                content = format!("{title}\n\n{tail}")
            }
        }
    }
    let mut output = format!(
        "{}\n\n{}\n\n{content}",
        format_index_item(&index),
        tr("search.historical_note")
    );
    let mut v = json!({"id":text(&document["id"]),"content":content,"topics":index["topics"],"index":public_index(&index)});
    if let Some(page) = document.get("organizationSources") {
        let page = organization_source_page(page, id)?;
        output += &format!(
            "\n\nOrganization sources (use getDocument for each ID and truncated filepath; pass nextCursor as sourceCursor to continue):\n{}",
            serde_json::to_string(&page)?
        );
        v["organizationSources"] = page;
    }
    if let Some(p) = index.get("provenance") {
        v["provenance"] = p.clone()
    }
    if document["enrichment"].is_object() {
        let mut enrichment = json!({});
        for key in [
            "embeddingStatus",
            "factStatus",
            "vectorStatus",
            "topicStatus",
            "error",
            "embeddedAt",
            "factsExtractedAt",
            "topicsExtractedAt",
            "vectorAttemptedAt",
            "updatedAt",
        ] {
            if let Some(value) = document["enrichment"].get(key) {
                enrichment[key] = value.clone()
            }
        }
        v["enrichment"] = enrichment
    }
    Ok(json!({"text":output,"document":v}))
}

fn organization_source_page(page: &Value, id: &str) -> Result<Value> {
    let invalid = || anyhow::anyhow!("Invalid organization source page.");
    let bounded = |value: &Value, maximum: usize| {
        value
            .as_str()
            .filter(|value| !value.is_empty() && value.len() <= maximum)
            .map(str::to_owned)
            .ok_or_else(invalid)
    };
    if page["protocol"] != 1 || page["documentId"] != id || !page["hasMore"].is_boolean() {
        return Err(invalid());
    }
    let rows = page["sources"]
        .as_array()
        .filter(|rows| rows.len() <= 50)
        .ok_or_else(invalid)?;
    let mut sources = Vec::new();
    for row in rows {
        let mut source = json!({"id":bounded(&row["id"],64)?,"containerTag":bounded(&row["containerTag"],640)?,
            "createdAt":bounded(&row["createdAt"],80)?,"updatedAt":bounded(&row["updatedAt"],80)?});
        if let Some(kind) = row.get("sourceKind") {
            let kind = kind
                .as_str()
                .filter(|kind| matches!(*kind, "document" | "checkpoint" | "capturePart"))
                .ok_or_else(invalid)?;
            source["sourceKind"] = json!(kind);
            if kind == "capturePart" {
                source["groupId"] = json!(bounded(&row["groupId"], 64)?);
                source["part"] = json!(
                    row["part"]
                        .as_u64()
                        .filter(|part| (1..=10000).contains(part))
                        .ok_or_else(invalid)?
                );
            }
        }
        if let Some(path) = row.get("filepath") {
            let path = path
                .as_str()
                .filter(|path| !path.trim().is_empty() && path.encode_utf16().count() <= 4096)
                .ok_or_else(invalid)?;
            source["filepath"] = json!(path);
        }
        if let Some(truncated) = row.get("filepathTruncated") {
            if truncated.as_bool() != Some(true) || source.get("filepath").is_some() {
                return Err(invalid());
            }
            source["filepathTruncated"] = json!(true);
        }
        sources.push(source);
    }
    let has_more = page["hasMore"] == true;
    let next_cursor = if has_more {
        json!(bounded(&page["nextCursor"], 2048)?)
    } else {
        if !page["nextCursor"].is_null() {
            return Err(invalid());
        }
        Value::Null
    };
    let projected = json!({"protocol":1,"documentId":id,"revision":bounded(&page["revision"],160)?,
        "sources":sources,"hasMore":has_more,"nextCursor":next_cursor});
    if serde_json::to_vec(&projected)?.len() > 64 * 1024 {
        return Err(invalid());
    }
    Ok(projected)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    // REMNIFOLD_KEEP_TEST_STATE=1 のときは調査用に残す。
    fn discard(dir: &std::path::Path) {
        if std::env::var("REMNIFOLD_KEEP_TEST_STATE").as_deref() != Ok("1") {
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    // 認証済みローカル API の経路を通し、検索・詳細取得の境界を確認する。
    fn fixture(
        responses: Vec<Value>,
    ) -> (Config, std::thread::JoinHandle<()>, Arc<Mutex<Vec<Value>>>) {
        let (base_url, handle, requests) = crate::test_http::serve(responses, "fixture-key");
        (
            Config {
                base_url,
                api_key: "fixture-key".into(),
                raw: json!({}),
                codex_home: std::path::PathBuf::new(),
                roots: crate::paths::Roots {
                    config: std::path::PathBuf::new(),
                    state: std::path::PathBuf::new(),
                },
            },
            handle,
            requests,
        )
    }
    fn row(id: &str, title: &str) -> Value {
        json!({"id":id,"containerTag":"memories","metadata":{"memoryIndex":build_memory_index(title,title,"","2026-10-01T00:00:00.000Z","conversation")}})
    }

    const GENERIC_REPAIR_QUERY: &str = r#""C:\Users\IMT\dev\remnifold" メモリー機能側で修正で最適化が出来そうな部分が発見できていたら修正してください"#;

    #[test]
    fn a_project_path_topic_matches_a_title_naming_the_project() {
        let terms = recall_topic_terms(GENERIC_REPAIR_QUERY);
        assert!(
            matching_topic_terms("Remnifold 索引の読込", &terms).contains(&"remnifold".to_owned())
        );
    }

    #[test]
    fn a_project_path_topic_does_not_match_a_title_sharing_only_the_repair_request() {
        let terms = recall_topic_terms(GENERIC_REPAIR_QUERY);
        assert_eq!(
            matching_topic_terms("請求書 修正してください", &terms),
            Vec::<String>::new()
        );
    }

    #[test]
    fn a_bare_repair_request_has_no_topic_terms() {
        assert_eq!(recall_topic_terms("修正してください"), Vec::<String>::new());
    }

    #[test]
    fn latin_words_next_to_japanese_text_are_separate_topic_terms() {
        assert_eq!(
            recall_topic_terms("Kirihaを修正してください Rust_api-v2 拡張機能"),
            vec!["rust_api-v2", "kiriha", "拡張"]
        );
    }

    #[test]
    fn a_repair_word_inside_a_latin_word_stays_a_topic_term() {
        assert_eq!(recall_topic_terms("fixkit"), vec!["fixkit"]);
    }

    #[test]
    fn repair_words_are_kept_by_manual_query_terms() {
        assert_eq!(query_terms("改善 修正", false), vec!["改善", "修正"]);
    }

    #[test]
    fn particles_and_demonstratives_are_not_manual_query_terms() {
        assert_eq!(
            query_terms("この その あの どの ここ そこ this that", false),
            Vec::<String>::new()
        );
    }

    #[test]
    fn a_japanese_suffix_after_a_latin_word_is_split_from_it() {
        assert_eq!(
            query_terms("Chrome拡張機能を実装して", false),
            vec!["chrome", "拡張機能"]
        );
    }

    #[test]
    fn an_automatic_query_keeps_only_the_identifier() {
        assert_eq!(
            query_terms("fix Rust_api-v2 please", true),
            vec!["rust_api-v2"]
        );
    }

    #[test]
    fn a_complaint_about_a_repeated_error_has_no_topic_terms() {
        assert_eq!(
            recall_topic_terms("まだ同じエラーが発生"),
            Vec::<String>::new()
        );
    }

    #[test]
    fn the_single_word_timeout_is_a_topic_term() {
        assert_eq!(recall_topic_terms("timeout"), vec!["timeout"]);
    }

    mod matching_topic_terms {
        use super::*;

        fn terms(t: &[&str]) -> Vec<String> {
            t.iter().map(|s| s.to_string()).collect()
        }

        #[test]
        fn dotnet_and_identifier_boundaries() {
            let terms = terms(&["net", "net8", "rust"]);
            assert_eq!(
                matching_topic_terms(".NET8 RUST_analyzer rustacean", &terms),
                terms
            );
        }

        #[test]
        fn compatibility_forms_match_their_normalised_text() {
            let terms = terms(&["ＲＵＳＴ_api-v2", "net٣", "net8"]);
            assert_eq!(
                matching_topic_terms("Rust-api_v2 net٣2 net8x", &terms),
                terms[..2]
            );
        }

        #[test]
        fn a_term_inside_a_longer_word_does_not_match() {
            assert_eq!(
                matching_topic_terms("xnet٣x", &terms(&["net٣"])),
                Vec::<String>::new()
            );
        }

        #[test]
        fn a_ligature_term_matches_its_expansion_and_duplicates_are_kept() {
            let terms = terms(&["ﬃ", "ﬃ", "rust"]);
            assert_eq!(matching_topic_terms("ffi rust", &terms), terms);
        }
    }

    mod score {
        use super::*;

        fn candidate(index: Value) -> Candidate {
            Candidate {
                row: json!({}),
                index,
                rank: 0,
                relevance: 0.,
                index_relevance: 0.,
                matches: vec![],
                project_only: false,
            }
        }

        fn scored(index: Value, terms: &[&str], automatic: bool) -> Candidate {
            let terms: Vec<String> = terms.iter().map(|s| s.to_string()).collect();
            let (prepared, total) = prepare_terms(&terms);
            let mut candidate = candidate(index);
            score(&mut candidate, &prepared, total, automatic);
            candidate
        }

        #[test]
        fn terms_found_in_the_title_and_the_excerpt() {
            let c = scored(
                json!({"title":"ffi","searchExcerpt":"rust"}),
                &["ﬃ", "ﬃ", "rust"],
                false,
            );
            assert_eq!(c.matches, vec!["ﬃ", "ﬃ", "rust"]);
        }

        #[test]
        fn the_index_relevance_counts_only_title_and_description_terms() {
            let c = scored(
                json!({"title":"ffi","searchExcerpt":"rust"}),
                &["ﬃ", "ﬃ", "rust"],
                false,
            );
            assert_eq!(c.index_relevance, 2. / 6.);
        }

        #[test]
        fn the_relevance_counts_the_excerpt_too() {
            let c = scored(
                json!({"title":"ffi","searchExcerpt":"rust"}),
                &["ﬃ", "ﬃ", "rust"],
                false,
            );
            assert_eq!(c.relevance, 1.);
        }

        #[test]
        fn a_manual_query_matching_only_the_project_is_project_only() {
            let c = scored(json!({"provenance":{"project":"rust"}}), &["rust"], false);
            assert!(c.project_only);
        }

        #[test]
        fn a_project_match_counts_in_the_index_relevance() {
            let c = scored(json!({"provenance":{"project":"rust"}}), &["rust"], false);
            assert_eq!(c.index_relevance, 1.);
        }

        #[test]
        fn an_automatic_query_ignores_the_project() {
            let c = scored(json!({"provenance":{"project":"rust"}}), &["rust"], true);
            assert!(!c.project_only);
        }

        #[test]
        fn an_automatic_query_has_no_relevance_from_the_project() {
            let c = scored(json!({"provenance":{"project":"rust"}}), &["rust"], true);
            assert_eq!(c.relevance, 0.);
        }

        #[test]
        fn a_term_spanning_the_project_and_the_excerpt() {
            let index = json!({"provenance":{"project":"base"},"searchExcerpt":"excerpt"});
            let c = scored(index, &["base excerpt"], false);
            assert_eq!(c.matches, vec!["base excerpt"]);
        }

        #[test]
        fn a_term_spanning_the_project_and_the_excerpt_scores_outside_the_index() {
            let index = json!({"provenance":{"project":"base"},"searchExcerpt":"excerpt"});
            let c = scored(index, &["base excerpt"], false);
            assert_eq!((c.index_relevance, c.relevance), (0., 1.));
        }

        #[test]
        fn an_empty_term_has_an_undefined_score() {
            let c = scored(json!({"title":"x"}), &[""], false);
            assert!(c.relevance.is_nan() && c.index_relevance.is_nan());
        }

        #[test]
        fn rescoring_the_same_candidate_resets_the_project_flag_and_matches() {
            let index = json!({"provenance":{"project":"rust"}});
            let mut c = scored(index, &["rust"], false);
            let (prepared, total) = prepare_terms(&[]);
            score(&mut c, &prepared, total, true);
            assert_eq!((c.project_only, c.matches), (false, Vec::<String>::new()));
        }

        #[test]
        fn no_terms_score_zero_and_match_nothing() {
            let c = scored(json!({"title":"x"}), &[], false);
            assert_eq!(
                (c.relevance, c.matches, c.project_only),
                (0., Vec::<String>::new(), false)
            );
        }
    }

    #[test]
    fn a_path_in_quotes_is_reduced_to_its_project_name() {
        assert_eq!(
            automatic_search_text(r#"修正 "D:\Dev\Remnifold\native\src\main.rs""#),
            "修正 Remnifold"
        );
    }

    #[test]
    fn a_windows_path_after_japanese_text_is_reduced_to_its_project_name() {
        assert_eq!(
            automatic_search_text(r"参照C:\Users\Alice\Dev\Repo\src"),
            "参照Repo"
        );
    }

    #[test]
    fn a_unix_path_after_japanese_text_is_reduced_to_its_project_name() {
        assert_eq!(
            automatic_search_text("参照/home/alice/Dev/Repo/src"),
            "参照Repo"
        );
    }

    mod japanese_adjacent_paths {
        use super::*;

        fn searched(query: &str) -> (Value, Vec<Value>) {
            let empty = json!({"searchScope":"all-containers","searchedContainers":[],"spaceDiscoveryComplete":true,"results":[]});
            let (config, handle, requests) = fixture(vec![empty]);
            let result = search_index(&config, &json!({"query":query,"automatic":true})).unwrap();
            handle.join().unwrap();
            let sent = requests.lock().unwrap().clone();
            (result, sent)
        }

        #[test]
        fn a_windows_path_is_projected_in_the_result_query() {
            let (result, _) = searched(r"参照C:\Users\Alice\Dev\Repo\src");
            assert_eq!(result["query"], "参照Repo");
        }

        #[test]
        fn a_windows_path_is_projected_before_the_request() {
            let (_, sent) = searched(r"参照C:\Users\Alice\Dev\Repo\src");
            assert_eq!(sent[0]["body"]["q"], "参照Repo");
        }

        #[test]
        fn a_windows_path_never_reaches_the_server() {
            let (_, sent) = searched(r"参照C:\Users\Alice\Dev\Repo\src");
            assert!(!sent[0].to_string().to_lowercase().contains("alice"));
        }

        #[test]
        fn a_unix_path_is_projected_in_the_result_query() {
            let (result, _) = searched("参照/home/alice/Dev/Repo/src");
            assert_eq!(result["query"], "参照Repo");
        }

        #[test]
        fn a_unix_path_is_projected_before_the_request() {
            let (_, sent) = searched("参照/home/alice/Dev/Repo/src");
            assert_eq!(sent[0]["body"]["q"], "参照Repo");
        }

        #[test]
        fn a_unix_path_never_reaches_the_server() {
            let (_, sent) = searched("参照/home/alice/Dev/Repo/src");
            assert!(!sent[0].to_string().to_lowercase().contains("alice"));
        }
    }
    mod legacy_document_projection {
        use super::*;

        fn legacy() -> Value {
            let doc = json!({"id":"legacy","containerTags":["legacy-space"],"content":"# Old memory\nupdated_at: 2025-04-01T00:00:00Z\n### User request\nKiriha の選択を直す\n### Final assistant response\n## 検証\n修正済み", "metadata":{"sm_project_id":"repo_kiriha__1234567890abcdef","project":"Kiriha","filepath":"src/main.rs"},"topics":[" UI ","UI",""]});
            document_index(&doc, "", &[])
        }

        #[test]
        fn the_title_comes_from_the_heading() {
            assert_eq!(legacy()["title"], "Old memory");
        }

        #[test]
        fn the_description_comes_from_the_user_request() {
            assert_eq!(legacy()["description"], "Kiriha の選択を直す");
        }

        #[test]
        fn the_source_date_comes_from_the_updated_at_line() {
            assert_eq!(legacy()["sourceUpdatedAt"], "2025-04-01T00:00:00Z");
        }

        #[test]
        fn topics_are_trimmed_and_deduplicated() {
            assert_eq!(legacy()["topics"], json!(["UI"]));
        }

        #[test]
        fn the_project_is_kept_as_provenance() {
            assert_eq!(legacy()["provenance"]["project"], "Kiriha");
        }

        #[test]
        fn the_record_is_recallable() {
            assert_eq!(legacy()["recallable"], true);
        }

        #[test]
        fn the_public_projection_drops_the_provenance() {
            assert_eq!(public_index(&legacy()).get("provenance"), None);
        }
    }

    mod authored_organization_recall {
        use super::*;

        fn reconstructed(version: u64, kind: &str, stored: bool) -> Value {
            let document = json!({"id":"summary","content":"はい","metadata":{"memoryIndex":{
                "version":version,"title":"OrganizationNative final conclusion","description":"はい",
                "sections":["はい"],"sourceKind":kind,"recallable":stored}}});
            document_index(&document, "memories", &[])
        }

        #[test]
        fn a_stored_organization_record_stays_recallable() {
            assert_eq!(reconstructed(1, "organization", true)["recallable"], true);
        }

        #[test]
        fn a_stored_organization_record_keeps_its_description() {
            assert_eq!(reconstructed(1, "organization", true)["description"], "はい");
        }

        #[test]
        fn a_stored_organization_record_keeps_its_sections() {
            assert_eq!(
                reconstructed(1, "organization", true)["sections"],
                json!(["はい"])
            );
        }

        #[test]
        fn an_index_of_another_version_is_rebuilt_as_not_recallable() {
            assert_eq!(reconstructed(2, "organization", true)["recallable"], false);
        }

        #[test]
        fn a_stored_conversation_record_is_not_recallable_after_reconstruction() {
            assert_eq!(reconstructed(1, "conversation", true)["recallable"], false);
        }

        #[test]
        fn a_conversation_record_keeps_its_description() {
            assert_eq!(reconstructed(1, "conversation", true)["description"], "はい");
        }

        #[test]
        fn a_conversation_record_keeps_its_sections() {
            assert_eq!(
                reconstructed(1, "conversation", true)["sections"],
                json!(["はい"])
            );
        }

        #[test]
        fn an_organization_record_stored_as_not_recallable_stays_so() {
            assert_eq!(reconstructed(1, "organization", false)["recallable"], false);
        }

        #[test]
        fn a_not_recallable_organization_record_keeps_its_description() {
            assert_eq!(reconstructed(1, "organization", false)["description"], "はい");
        }

        #[test]
        fn a_not_recallable_organization_record_keeps_its_sections() {
            assert_eq!(
                reconstructed(1, "organization", false)["sections"],
                json!(["はい"])
            );
        }
    }
    mod read_document_dates {
        use super::*;

        const SOURCE_DATE: &str = "2020-04-01T00:00:00Z";
        const STORED_DATE: &str = "2026-11-06T00:00:00Z";

        fn read(id: &str) -> Value {
            let original = json!({"id":"original-2020","containerTag":"memories","content":"2020年に確認した根拠と採用理由。",
                "createdAt":SOURCE_DATE,"updatedAt":SOURCE_DATE,
                "metadata":{"memoryIndex":{"version":1,"title":"Original evidence","description":"2020年の根拠","recallable":true,"sourceUpdatedAt":SOURCE_DATE}}});
            let summary = json!({"id":"summary-2026","containerTag":"memories","content":"2020年の原文を根拠に採用した結論。要約の生成日は2026年。",
                "createdAt":STORED_DATE,"updatedAt":STORED_DATE,
                "metadata":{"sm_organization":true,"memoryIndex":{"version":1,"title":"Generated summary","description":"2020年の根拠から整理した結論","recallable":true}}});
            let (config, handle, _) = fixture(vec![if id == "summary-2026" { summary } else { original }]);
            let result = read_document(&config, id).unwrap();
            handle.join().unwrap();
            result
        }

        #[test]
        fn a_generated_summary_has_no_source_date() {
            let generated = read("summary-2026");
            assert_eq!(generated["document"]["index"].get("sourceUpdatedAt"), None);
        }

        #[test]
        fn a_generated_summary_is_updated_on_its_storage_date() {
            let generated = read("summary-2026");
            assert_eq!(generated["document"]["index"]["updatedAt"], STORED_DATE);
        }

        #[test]
        fn a_generated_summary_is_created_on_its_storage_date() {
            let generated = read("summary-2026");
            assert_eq!(generated["document"]["index"]["createdAt"], STORED_DATE);
        }

        #[test]
        fn a_generated_summary_text_names_its_stored_date() {
            let generated = read("summary-2026");
            assert!(text(&generated["text"]).contains(&format!("storedDate={STORED_DATE}")));
        }

        #[test]
        fn a_generated_summary_text_names_no_source_date() {
            let generated = read("summary-2026");
            assert!(!text(&generated["text"]).contains("sourceDate="));
        }

        #[test]
        fn a_generated_summary_keeps_its_content_dates_in_the_body() {
            let generated = read("summary-2026");
            assert_eq!(
                text(&generated["document"]["content"]),
                "2020年の原文を根拠に採用した結論。要約の生成日は2026年。"
            );
        }

        #[test]
        fn an_original_record_keeps_its_source_date() {
            let source = read("original-2020");
            assert_eq!(source["document"]["index"]["sourceUpdatedAt"], SOURCE_DATE);
        }

        #[test]
        fn an_original_record_text_names_its_source_date() {
            let source = read("original-2020");
            assert!(text(&source["text"]).contains(&format!("sourceDate={SOURCE_DATE}")));
        }
    }

    mod ordinary_metadata_markers {
        use super::*;

        fn automatic_search(document: Value) -> Value {
            let response = json!({"searchScope":"all-containers","searchedContainers":["memories"],"spaceDiscoveryComplete":true,"results":[document]});
            let (config, handle, _) = fixture(vec![response]);
            let result = search_index(
                &config,
                &json!({"query":"Kiriha 選択解除","automatic":true}),
            )
            .unwrap();
            handle.join().unwrap();
            result["results"].clone()
        }

        fn ordinary() -> Value {
            row("ordinary", "Kiriha 選択解除")
        }

        #[test]
        fn an_ordinary_record_is_recalled() {
            let rows = automatic_search(ordinary());
            assert_eq!(rows[0]["id"], "ordinary");
        }

        #[test]
        fn an_ordinary_record_is_recallable() {
            let rows = automatic_search(ordinary());
            assert_eq!(rows[0]["recallable"], true);
        }

        #[test]
        fn a_manual_only_marker_does_not_disable_recall() {
            let mut document = ordinary();
            document["metadata"]["sm_organization_manual_only"] = json!(true);
            assert_eq!(automatic_search(document)[0]["id"], "ordinary");
        }

        #[test]
        fn a_manual_only_and_organization_marker_do_not_disable_recall() {
            let mut document = ordinary();
            document["metadata"]["sm_organization_manual_only"] = json!(true);
            document["metadata"]["sm_organization"] = json!(true);
            assert_eq!(automatic_search(document)[0]["id"], "ordinary");
        }

        #[test]
        fn an_explicit_opt_out_disables_recall() {
            let mut document = ordinary();
            document["metadata"]["sm_organization_manual_only"] = json!(true);
            document["metadata"]["sm_organization"] = json!(true);
            document["metadata"]["memoryIndex"]["recallable"] = json!(false);
            assert_eq!(automatic_search(document), json!([]));
        }
    }

    mod index_request_text {
        use super::*;

        #[test]
        fn a_structured_answer_is_rendered_with_its_question() {
            let request = r#"<send_user_message_question_reply>[{"question":"Which database?","answer":"Cloudflare D1"}]</send_user_message_question_reply>"#;
            assert_eq!(
                index_request_text(request),
                "回答: Cloudflare D1（質問: Which database?）"
            );
        }
    }

    mod prompt_escaping {
        use super::*;

        fn output() -> String {
            let mut index = document_index(&row("x", "<b>unsafe</b> & title"), "", &[]);
            index["description"] = json!("<img src=x>description & data");
            format_index_item(&index)
        }

        #[test]
        fn markup_in_a_description_is_removed() {
            assert!(!output().contains("<img"));
        }

        #[test]
        fn an_ampersand_in_a_description_is_escaped() {
            assert!(output().contains("&amp;"));
        }
    }

    mod short_text {
        use super::*;

        #[test]
        fn an_astral_character_cut_by_the_limit_is_replaced_by_an_ellipsis() {
            assert_eq!(short_text("a😀b", 3), "a…");
        }

        #[test]
        fn an_astral_character_inside_the_limit_is_kept() {
            assert_eq!(short_text("a😀b", 4), "a😀b");
        }
    }
    mod latest_revision_and_checkpoint {
        use super::*;

        fn searched() -> (Value, Vec<Value>) {
            let mut old = row("old", "UNLHA32 実装");
            old["metadata"]["sessionId"] = json!("prior");
            old["metadata"]["turn"] = json!(1);
            old["metadata"]["part"] = json!(1);
            old["metadata"]["memoryIndex"]["sourceUpdatedAt"] = json!("2026-09-01T00:00:00Z");
            let mut source = old.clone();
            source["id"] = json!("new");
            source["metadata"]["memoryIndex"]["sourceUpdatedAt"] = json!("2026-10-01T00:00:00Z");
            let mut checkpoint = row("checkpoint", "UNLHA32 実装");
            checkpoint["metadata"]["sm_consolidation"] = json!(true);
            checkpoint["metadata"]["sourceMemoryIds"] =
                json!([" new ", "new", "", " ", null, 7, "new"]);
            let (config, handle, requests) = fixture(vec![
                json!({"searchScope":"all-containers","searchedContainers":["memories"],"spaceDiscoveryComplete":true,"results":[old,source,checkpoint]}),
            ]);
            let result = search_index(
                &config,
                &json!({"query":"UNLHA32 実装","automatic":true,"limit":5}),
            )
            .unwrap();
            handle.join().unwrap();
            let sent = requests.lock().unwrap().clone();
            (result, sent)
        }

        #[test]
        fn a_checkpoint_replaces_the_revisions_it_consolidates() {
            let (result, _) = searched();
            assert_eq!(
                result["results"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|i| text(&i["id"]))
                    .collect::<Vec<_>>(),
                vec!["checkpoint"]
            );
        }

        #[test]
        fn an_automatic_search_asks_the_server_for_the_index_only() {
            let (_, sent) = searched();
            assert_eq!(sent[0]["body"]["indexOnly"], true);
        }

        #[test]
        fn the_checkpoint_is_labelled_in_the_rendered_result() {
            let (result, _) = searched();
            assert!(format_search_result(&result).contains("kind=consolidated-checkpoint"));
        }
    }

    mod legacy_hydration {
        use super::*;

        fn searched_and_read() -> (Value, Value, usize) {
            let doc = json!({"id":"legacy","containerTag":"memories","content":"# Kiriha\n\nSession: old\nTurn: 1\n\nPart: 1/2\n\n### User request\nKiriha 選択解除\n### Final assistant response\n完了", "metadata":{"captureVersion":2,"title":"Kiriha","sessionId":"old","turn":1,"part":1,"parts":2}});
            let (config, handle, requests) = fixture(vec![
                json!({"searchScope":"all-containers","searchedContainers":["memories"],"spaceDiscoveryComplete":true,"results":[{"id":"legacy","containerTag":"memories","semanticSimilarity":0.9}]}),
                doc.clone(),
                doc,
            ]);
            let result =
                search_index(&config, &json!({"query":"Kiriha","automatic":true})).unwrap();
            let read = read_document(&config, "legacy").unwrap();
            handle.join().unwrap();
            let count = requests.lock().unwrap().len();
            (result, read, count)
        }

        #[test]
        fn a_legacy_hit_is_described_by_its_user_request() {
            let (result, _, _) = searched_and_read();
            assert_eq!(result["results"][0]["description"], "Kiriha 選択解除");
        }

        #[test]
        fn a_read_document_drops_the_session_header() {
            let (_, read, _) = searched_and_read();
            assert!(!text(&read["document"]["content"]).contains("Session:"));
        }

        #[test]
        fn a_read_document_drops_the_part_header() {
            let (_, read, _) = searched_and_read();
            assert!(!text(&read["document"]["content"]).contains("Part:"));
        }

        #[test]
        fn a_search_and_a_read_make_three_requests() {
            let (_, _, count) = searched_and_read();
            assert_eq!(count, 3);
        }
    }
    mod organization_source_paging {
        use super::*;

        fn page() -> Value {
            json!({"protocol":1,"documentId":"summary","revision":"r1","sources":[
                {"id":"original","containerTag":"legacy/記憶","createdAt":"2026-11-01","updatedAt":"2026-11-02","sourceKind":"capturePart","groupId":"capture-group","part":21,"filepath":"D:/記憶/😀.md","content":"must not project"},
                {"id":"long-path","containerTag":"legacy/記憶","createdAt":"2026-11-01","updatedAt":"2026-11-02","sourceKind":"checkpoint","filepathTruncated":true}
            ],"hasMore":true,"nextCursor":"cursor&😀%"})
        }

        fn preview() -> Value {
            let doc = json!({"id":"summary","content":"Summary conclusion","organizationSources":page()});
            let (config, handle, _) = fixture(vec![doc]);
            let preview = read_document(&config, "summary").unwrap();
            handle.join().unwrap();
            preview
        }

        #[test]
        fn a_preview_projects_a_capture_part_source_without_its_content() {
            assert_eq!(
                preview()["document"]["organizationSources"]["sources"][0],
                json!({"id":"original","containerTag":"legacy/記憶","createdAt":"2026-11-01","updatedAt":"2026-11-02","sourceKind":"capturePart","groupId":"capture-group","part":21,"filepath":"D:/記憶/😀.md"})
            );
        }

        #[test]
        fn a_preview_projects_a_source_with_a_truncated_path() {
            assert_eq!(
                preview()["document"]["organizationSources"]["sources"][1],
                json!({"id":"long-path","containerTag":"legacy/記憶","createdAt":"2026-11-01","updatedAt":"2026-11-02","sourceKind":"checkpoint","filepathTruncated":true})
            );
        }

        #[test]
        fn a_preview_text_names_the_first_source() {
            assert!(text(&preview()["text"]).contains("original"));
        }

        #[test]
        fn a_preview_text_names_the_next_cursor() {
            assert!(text(&preview()["text"]).contains("nextCursor"));
        }

        #[test]
        fn a_preview_text_shows_the_file_path() {
            assert!(text(&preview()["text"]).contains("D:/記憶/😀.md"));
        }

        #[test]
        fn a_preview_text_flags_the_truncated_path() {
            assert!(text(&preview()["text"]).contains("filepathTruncated"));
        }

        #[test]
        fn a_page_has_no_document_content() {
            let (config, handle, _) = fixture(vec![json!({"organizationSources":page()})]);
            let next = read_document_page(&config, "summary", Some("cursor&😀%")).unwrap();
            handle.join().unwrap();
            assert_eq!(next["document"].get("content"), None);
        }

        #[test]
        fn a_page_cursor_is_percent_encoded_in_the_request_path() {
            let (config, handle, requests) = fixture(vec![json!({"organizationSources":page()})]);
            read_document_page(&config, "summary", Some("cursor&😀%")).unwrap();
            handle.join().unwrap();
            assert_eq!(
                requests.lock().unwrap()[0]["path"],
                "/v3/documents/summary?sourceCursor=cursor%26%F0%9F%98%80%25"
            );
        }

        fn empty_page() -> Value {
            let mut empty = page();
            empty["sources"] = json!([]);
            let (config, handle, _) = fixture(vec![json!({"organizationSources":empty})]);
            let read = read_document_page(&config, "summary", Some("cursor")).unwrap();
            handle.join().unwrap();
            read["document"]["organizationSources"].clone()
        }

        #[test]
        fn an_empty_page_keeps_the_has_more_flag() {
            assert_eq!(empty_page()["hasMore"], true);
        }

        #[test]
        fn an_empty_page_lists_no_sources() {
            assert_eq!(empty_page()["sources"], json!([]));
        }

        #[test]
        fn a_server_without_source_paging_is_reported() {
            let (config, handle, _) =
                fixture(vec![json!({"id":"old","content":"Old server document"})]);
            let error = read_document_page(&config, "old", Some("cursor")).unwrap_err();
            handle.join().unwrap();
            assert_eq!(
                error.to_string(),
                "Organization source paging is unavailable; retrieve the summary again with a supported server."
            );
        }
    }
    mod mixed_index_and_legacy_hydration {
        use super::*;

        fn searched(document: Value) -> (Value, Vec<Value>) {
            let (config, handle, requests) = fixture(vec![
                json!({"searchScope":"all-containers","searchedContainers":["memories"],"spaceDiscoveryComplete":true,"results":[row("first","Kiriha first"),{"id":"legacy","containerTag":"memories","semanticSimilarity":0.9},row("last","Kiriha last")]}),
                document,
            ]);
            let result =
                search_index(&config, &json!({"query":"Kiriha","automatic":true})).unwrap();
            handle.join().unwrap();
            let sent = requests.lock().unwrap().clone();
            (result, sent)
        }

        fn valid() -> Value {
            json!({"id":"legacy","containerTag":"memories","content":"### User request\nKiriha legacy detail\n### Final assistant response\n完了","metadata":{"title":"Kiriha legacy"}})
        }

        fn wrong() -> Value {
            json!({"id":"wrong-document","content":"Kiriha"})
        }

        fn ids(result: &Value) -> Vec<String> {
            result["results"]
                .as_array()
                .unwrap()
                .iter()
                .map(|r| text(&r["id"]).to_owned())
                .collect()
        }

        #[test]
        fn a_hydrated_legacy_hit_joins_the_index_hits() {
            let (result, _) = searched(valid());
            let mut found = ids(&result);
            found.sort();
            assert_eq!(found, vec!["first", "last", "legacy"]);
        }

        #[test]
        fn a_hydrated_legacy_hit_is_not_a_failure() {
            let (result, _) = searched(valid());
            assert_eq!(result["failedDocuments"], json!([]));
        }

        #[test]
        fn a_hydrated_legacy_hit_is_read_by_its_id() {
            let (_, sent) = searched(valid());
            assert_eq!(
                sent.iter().map(|r| r["path"].clone()).collect::<Vec<_>>(),
                vec![json!("/v4/search"), json!("/v3/documents/legacy")]
            );
        }

        #[test]
        fn a_wrong_document_leaves_the_index_hits_in_place() {
            let (result, _) = searched(wrong());
            let mut found = ids(&result);
            found.sort();
            assert_eq!(found, vec!["first", "last"]);
        }

        #[test]
        fn a_wrong_document_is_reported_as_a_failed_document() {
            let (result, _) = searched(wrong());
            assert_eq!(result["failedDocuments"], json!(["legacy"]));
        }

        #[test]
        fn a_wrong_document_is_read_once() {
            let (_, sent) = searched(wrong());
            assert_eq!(sent[1]["path"], "/v3/documents/legacy");
        }
    }

    #[test]
    fn older_server_recent_list_is_not_recent_work() {
        let (config, handle, _) = fixture(vec![json!({"documents":[row("x","Kiriha")]})]);
        assert_eq!(recent_task_index(&config, &json!({})).unwrap(), json!([]));
        handle.join().unwrap();
    }

    mod legacy_global_shape {
        use super::*;

        fn searched() -> (Value, Vec<Value>) {
            let (config, handle, requests) = fixture(vec![
                json!({"results":[]}),
                json!({"spaces":[{"containerTag":"memories","memoryCount":2},{"containerTag":"empty","memoryCount":0}]}),
                json!({"results":[row("kiriha","Kiriha 選択解除")]}),
            ]);
            let result = search_index(&config, &json!({"query":"Kiriha"})).unwrap();
            handle.join().unwrap();
            let sent = requests.lock().unwrap().clone();
            (result, sent)
        }

        #[test]
        fn the_scope_is_the_discovered_containers() {
            let (result, _) = searched();
            assert_eq!(result["searchScope"], "all-discovered-containers");
        }

        #[test]
        fn only_non_empty_spaces_are_searched() {
            let (result, _) = searched();
            assert_eq!(result["searchedContainers"], json!(["memories"]));
        }

        #[test]
        fn the_hit_is_returned() {
            let (result, _) = searched();
            assert_eq!(result["results"][0]["id"], "kiriha");
        }

        #[test]
        fn spaces_are_discovered_from_the_container_tags() {
            let (_, sent) = searched();
            assert_eq!(sent[1]["path"], "/v3/container-tags");
        }

        #[test]
        fn the_explicit_search_body_is_sent_to_each_space() {
            let (_, sent) = searched();
            assert_eq!(
                sent[2]["body"],
                json!({"containerTag":"memories","q":"Kiriha","limit":20})
            );
        }
    }
    #[test]
    fn historical_dates_preserve_source_text_and_use_javascript_timezones() {
        assert_eq!(
            date_number("2025-03-01"),
            date_number("2025-03-01T00:00:00Z")
        );
        assert_eq!(
            date_number("Sat, 1 Mar 2025 12:00:00 +0000"),
            date_number("2025-03-01T12:00:00Z")
        );
        let naive = chrono::NaiveDate::from_ymd_opt(2025, 3, 1)
            .unwrap()
            .and_hms_opt(12, 0, 0)
            .unwrap();
        let expected = chrono::Local
            .from_local_datetime(&naive)
            .earliest()
            .unwrap()
            .timestamp_millis();
        for value in [
            "2025-03-01T12:00:00",
            "2025-03-01 12:00:00",
            "2025-03-01T12:00",
        ] {
            assert_eq!(date_number(value), expected, "{value}");
            assert_eq!(
                date(value),
                if value.contains('T') {
                    Some(value)
                } else {
                    None
                }
            );
        }
        assert_eq!(
            date_number("2025-03-01T12:00:00+09:00"),
            date_number("2025-03-01T03:00:00Z")
        );
        for (source, expected) in [
            ("2025-03-01T12:00Z", "2025-03-01T12:00:00Z"),
            ("2025-03-01T12:00+09:00", "2025-03-01T03:00:00Z"),
        ] {
            assert_eq!(date_number(source), date_number(expected));
            assert_eq!(date(source), Some(source));
        }
        assert_eq!(date_number("2025-03-01 12:00:00.125"), expected + 125);
        for comparison_only in [
            "2025-03-01 12:00:00",
            "2025-03-01",
            "Sat, 1 Mar 2025 12:00:00 +0000",
        ] {
            assert!(date_millis(comparison_only).is_some());
            assert_eq!(date(comparison_only), None);
        }
        for invalid in [
            "2025-13-01",
            "2025-03-01 25:00:00",
            "next Tuesday",
            "1740830400000",
            "",
        ] {
            assert_eq!(date(invalid), None, "{invalid}");
        }
    }
    #[test]
    fn historical_dates_cross_api_revision_project_ranking_and_recent_boundaries() {
        let dates = [
            "2025-03-01T12:00:00",
            "2025-03-01 12:00:00",
            "2025-03-01",
            "Sat, 1 Mar 2025 12:00:00 +0000",
            "2025-03-01T12:00Z",
            "2025-03-01T12:00+09:00",
        ];
        let mut revisions = vec![];
        let mut recent = vec![];
        for (i, date) in dates.iter().enumerate() {
            let mut old = row(&format!("old-{i}"), "Kiriha selection");
            old["createdAt"] = json!("2030-01-01T00:00:00Z");
            old["metadata"]["sessionId"] = json!(format!("session-{i}"));
            old["metadata"]["turn"] = json!(1);
            old["metadata"]["part"] = json!(1);
            old["metadata"]["memoryIndex"]["sourceUpdatedAt"] = json!("2000-01-01T00:00:00Z");
            if (1..=3).contains(&i) {
                old["createdAt"] = json!("2019-01-01T00:00:00Z");
                old["metadata"]["memoryIndex"]["sourceUpdatedAt"] = json!("invalid");
            }
            let mut latest = old.clone();
            latest["id"] = json!(format!("latest-{i}"));
            latest["createdAt"] = json!("2020-01-01T00:00:00Z");
            latest["metadata"]["memoryIndex"]["sourceUpdatedAt"] = json!(date);
            revisions.push(old);
            revisions.push(latest.clone());
            recent.push(latest);
        }
        let project_row = |id: &str, date: &str| {
            let mut row = row(id, "Selection state");
            row["metadata"]["project"] = json!("Kiriha");
            row["metadata"]["memoryIndex"]["sourceUpdatedAt"] = json!(date);
            row
        };
        let global = |rows: Value| json!({"searchScope":"all-containers","searchedContainers":["memories"],"spaceDiscoveryComplete":true,"results":rows});
        let (config, handle, _) = fixture(vec![
            global(json!(revisions)),
            global(json!([
                project_row("project-old", "2000-01-01T00:00:00Z"),
                project_row("project-middle", "2024-03-01T12:00:00"),
                project_row("project-new", "2025-03-01T12:00:00")
            ])),
            json!({"recentTasks":true,"documents":recent}),
        ]);
        let automatic = search_index(
            &config,
            &json!({"query":"Kiriha","automatic":true,"limit":10}),
        )
        .unwrap();
        let entries = automatic["results"].as_array().unwrap();
        assert_eq!(entries.len(), 6);
        for (i, index) in entries.iter().enumerate() {
            assert_eq!(index["id"], format!("latest-{i}"));
            if i == 0 || i >= 4 {
                assert_eq!(index["sourceUpdatedAt"], dates[i]);
                assert_eq!(public_index(index)["sourceUpdatedAt"], dates[i]);
                assert!(format_index_item(index).contains(&format!("sourceDate={}", dates[i])));
            } else {
                assert!(index.get("sourceUpdatedAt").is_none());
                assert!(public_index(index).get("sourceUpdatedAt").is_none());
                assert!(format_index_item(index).contains("storedDate=2020-01-01T00:00:00Z"));
            }
        }
        let manual = search_index(
            &config,
            &json!({"query":"Kiriha","settings":{"maxMemories":2.5,"minimumSimilarity":0.7}}),
        )
        .unwrap();
        assert_eq!(
            manual["results"]
                .as_array()
                .unwrap()
                .iter()
                .map(|i| text(&i["id"]))
                .collect::<Vec<_>>(),
            vec!["project-new", "project-middle"]
        );
        let recent = recent_task_index(&config, &json!({"limit":6})).unwrap();
        handle.join().unwrap();
        for (i, index) in recent.as_array().unwrap().iter().enumerate() {
            if i == 0 || i >= 4 {
                assert_eq!(index["sourceUpdatedAt"], dates[i]);
                assert!(format_recent_task(index).contains(&format!("sourceDate={}", dates[i])));
            } else {
                assert!(index.get("sourceUpdatedAt").is_none());
                assert!(format_recent_task(index).contains("storedDate=2020-01-01T00:00:00Z"));
            }
        }
    }
    mod session_filter {
        use super::*;

        fn filter(options: Value) -> SessionFilter {
            SessionFilter::from_options(&options)
        }

        fn id_lengths(filter: &SessionFilter) -> Vec<usize> {
            filter.ids.iter().map(|(id, _)| id.len()).collect()
        }

        fn current_codex() -> SessionFilter {
            filter(json!({
                "onlySessionId": "now",
                "onlySessionIds": [{"id": "old", "until": "2026-01-01T00:00:00Z"}],
                "onlySessionSource": "codex"
            }))
        }

        fn doc(id: &str, source: Option<&str>, at: Option<&str>) -> Value {
            let mut v = json!({"sessionId": id});
            if let Some(source) = source {
                v["sessionSource"] = json!(source)
            }
            if let Some(at) = at {
                v["sourceUpdatedAt"] = json!(at)
            }
            v
        }

        mod from_options {
            use super::*;

            #[test]
            fn a_blank_current_id_disables_the_filter_despite_other_options() {
                let none = filter(json!({
                    "onlySessionId": "  ",
                    "onlySessionIds": [{"id": "old"}],
                    "onlySessionSource": "codex"
                }));
                assert!(!none.is_active());
            }

            #[test]
            fn a_blank_current_id_sends_no_request_fields() {
                let none = filter(json!({
                    "onlySessionId": "  ",
                    "onlySessionIds": [{"id": "old"}],
                    "onlySessionSource": "codex"
                }));
                assert_eq!(none.request_fields(), json!({}));
            }

            #[test]
            fn extra_ids_are_kept_only_when_within_160_bytes_and_a_valid_limit() {
                let long = "x".repeat(200);
                let filter = filter(json!({
                    "onlySessionId": long,
                    "onlySessionIds": [
                        {"id": "y".repeat(161)}, {"id": "y".repeat(160)}, {"id": long},
                        {"id": "bad", "until": "not a date"}, {"id": "ok", "until": "2026-01-01T00:00:00Z"}
                    ]
                }));
                assert_eq!(id_lengths(&filter), [200, 160, 2]);
            }

            fn many() -> SessionFilter {
                let many: Vec<_> = (0..20).map(|i| json!({"id": format!("s{i}")})).collect();
                filter(json!({"onlySessionId": "now", "onlySessionIds": many}))
            }

            #[test]
            fn at_most_eight_ids_are_kept_including_the_current_one() {
                assert_eq!(many().ids.len(), 8);
            }

            #[test]
            fn the_ids_past_the_limit_are_the_last_ones_dropped() {
                assert_eq!(many().ids[7].0, "s6");
            }
        }

        mod request_fields {
            use super::*;

            #[test]
            fn one_id() {
                let one = filter(json!({"onlySessionId": "a"}));
                assert_eq!(one.request_fields(), json!({"sessionId": "a"}));
            }

            #[test]
            fn one_id_with_a_source() {
                let one = filter(json!({"onlySessionId": "a", "onlySessionSource": "codex"}));
                assert_eq!(
                    one.request_fields(),
                    json!({"sessionId": "a", "sessionSource": "codex"})
                );
            }

            #[test]
            fn several_ids_with_a_limit() {
                let two = filter(json!({
                    "onlySessionId": "a",
                    "onlySessionIds": [{"id": "b", "until": " 2026-01-01T00:00:00.000Z "}, {"id": "c"}, {"id": "a"}]
                }));
                assert_eq!(
                    two.request_fields(),
                    json!({"sessionIds": ["a", "b", "c"], "sessionUntil": {"b": "2026-01-01T00:00:00.000Z"}})
                );
            }
        }

        mod accepts {
            use super::*;

            #[test]
            fn the_current_session_needs_no_time() {
                assert!(current_codex().accepts(&doc("now", Some("codex"), None)));
            }

            #[test]
            fn a_legacy_record_without_a_source_passes_on_its_id() {
                assert!(current_codex().accepts(&doc("now", None, None)));
            }

            #[test]
            fn the_current_session_from_another_source() {
                assert!(!current_codex().accepts(&doc("now", Some("claude-code"), None)));
            }

            #[test]
            fn another_session() {
                assert!(!current_codex().accepts(&doc("other", Some("codex"), None)));
            }

            #[test]
            fn a_record_without_a_session() {
                assert!(!current_codex().accepts(&json!({})));
            }

            #[test]
            fn an_older_session_at_its_limit() {
                assert!(current_codex().accepts(&doc("old", None, Some("2026-01-01T00:00:00Z"))));
            }

            #[test]
            fn an_older_session_after_its_limit() {
                assert!(!current_codex().accepts(&doc("old", None, Some("2026-01-01T00:00:01Z"))));
            }

            #[test]
            fn an_older_session_without_a_time() {
                assert!(!current_codex().accepts(&doc("old", None, None)));
            }

            #[test]
            fn an_older_session_with_an_unparsable_time() {
                assert!(!current_codex().accepts(&doc("old", None, Some("garbage"))));
            }

            fn unbounded() -> SessionFilter {
                filter(json!({"onlySessionId": "now", "onlySessionIds": [{"id": "nolimit"}]}))
            }

            #[test]
            fn an_older_session_without_a_limit_passes_without_a_time() {
                assert!(unbounded().accepts(&doc("nolimit", None, None)));
            }

            #[test]
            fn an_older_session_without_a_limit_passes_with_an_unparsable_time() {
                assert!(unbounded().accepts(&doc("nolimit", None, Some("garbage"))));
            }
        }
    }
    mod manual_session_id {
        use super::*;

        #[test]
        fn a_manual_session_id_is_the_current_session_id() {
            let manual = SessionFilter::from_options(&json!({"sessionId": " mine "}));
            assert_eq!(manual.request_fields(), json!({"sessionId": "mine"}));
        }

        #[test]
        fn an_automatic_recall_ignores_the_manual_session_id() {
            let automatic =
                SessionFilter::from_options(&json!({"sessionId": "mine", "automatic": true}));
            assert!(!automatic.is_active());
        }

        #[test]
        fn the_only_session_id_wins_over_the_manual_one() {
            let both =
                SessionFilter::from_options(&json!({"sessionId": "mine", "onlySessionId": "now"}));
            assert_eq!(both.request_fields(), json!({"sessionId": "now"}));
        }

        fn searched() -> (Value, Vec<Value>) {
            let session_row = |id: &str, session: &str| {
                let mut row = row(id, "Selection state");
                row["metadata"]["sessionId"] = json!(session);
                row
            };
            let (config, handle, requests) = fixture(vec![
                json!({"searchScope":"all-containers","searchedContainers":["memories"],"spaceDiscoveryComplete":true,"results":[session_row("other", "elsewhere"), session_row("mine", "mine")]}),
            ]);
            let result =
                search_index(&config, &json!({"query":"Selection state","sessionId":"mine"}))
                    .unwrap();
            handle.join().unwrap();
            let sent = requests.lock().unwrap().clone();
            (result, sent)
        }

        #[test]
        fn an_old_server_row_of_another_session_is_not_returned() {
            let (result, _) = searched();
            let ids: Vec<_> = result["results"]
                .as_array()
                .unwrap()
                .iter()
                .map(|i| text(&i["id"]))
                .collect();
            assert_eq!(ids, vec!["mine"]);
        }

        #[test]
        fn the_request_carries_the_session_id() {
            let (_, sent) = searched();
            assert_eq!(sent[0]["body"]["sessionId"], "mine");
        }

        #[test]
        fn a_manual_search_does_not_ask_for_the_index_only() {
            let (_, sent) = searched();
            assert_eq!(sent[0]["body"].get("indexOnly"), None);
        }
    }
    mod continuation_wait {
        use super::*;

        macro_rules! waiting {
            ($($name:ident: $text:expr;)*) => {$(
                #[test]
                fn $name() {
                    assert!(continuation_wait($text));
                }
            )*};
        }
        macro_rules! not_waiting {
            ($($name:ident: $text:expr;)*) => {$(
                #[test]
                fn $name() {
                    assert!(!continuation_wait($text));
                }
            )*};
        }

        waiting! {
            waiting_for_a_test_to_finish: "テストの完了を待っています。";
            awaiting_review: "審査待ちです。";
            still_running: "まだ実行中です。";
            waiting_in_the_background: "バックグラウンドで待機します。";
            english_waiting_for_the_build: "Waiting for the build.";
            english_still_running: "The job is still running.";
            a_start_report_followed_by_waiting_and_an_emoji: "実行を開始しました。完了を待っています。🙂";
            an_acknowledgement_then_a_promise_to_report_then_running: "了解しました。結果が出たら報告します。まだ実行中です。";
        }

        not_waiting! {
            a_finished_test: "テストは終わりました。";
            a_denied_wait: "変更していません。待機はしていません。";
            a_cleaned_up_report: "片付け済みです。";
            nothing_found: "問題は見つかりませんでした。";
            a_cancelled_process_that_still_says_waiting: "処理は取り消されました。待っています。";
            a_past_wait_that_ended_without_completion: "60分待っても完了しなかった。";
            a_wait_followed_by_a_fix: "CIの結果を待ってから修正を入れました。";
            only_a_start_report: "実行を開始しました。";
            a_long_report_with_emoji_about_an_accepted_bootstrap: "bootstrap も受理されたよ 🎉 Setup の run を待ってるね ⏳";
            a_draft_report_that_ends_in_waiting_for_ci: "Draft is 230 weighted characters ✅ Waiting for CI to finish.";
            a_wait_followed_by_a_list: "待っています。\n- 項目";
            a_completed_test_followed_by_review_wait: "テストが完了し、次は審査待ちです。";
            a_failed_build_followed_by_a_rerun_wait: "ビルドに失敗したので、再実行を待ちます。";
            english_build_completed_then_review_wait: "Build completed. Waiting for review.";
            english_tests_passed_then_ci_wait: "Tests passed; waiting for CI.";
            a_question_about_a_choice: "どちらにするか待っていますが、どちらですか？";
            an_empty_response: "";
            a_response_with_a_heading: "### 結果\n待機します。";
        }

        #[test]
        fn a_wait_followed_by_a_long_text() {
            assert!(!continuation_wait(&format!(
                "待機します。{}",
                "あ".repeat(300)
            )));
        }
    }

    mod continuation_label_description {
        use super::*;

        const LABEL: &str = crate::claude_transcript::CONTINUATION_LABEL;
        const CONTINUATION_REQUEST: &str = "### User request\n(Continuation after a background notification)";

        fn doc(content: &str) -> Value {
            json!({"id":"c","content":content,"metadata":{"memoryIndex":{
                "version":1,"title":"Task","description":LABEL,"recallable":true,"sourceKind":"conversation"}}})
        }

        fn continuation(response: &str) -> Value {
            document_index(
                &doc(&format!(
                    "{CONTINUATION_REQUEST}\n\n### Final assistant response\n{response}"
                )),
                "memories",
                &[],
            )
        }

        fn derived() -> Value {
            let derived = json!({"id":"c","content":"### User request\n(Continuation after a background notification)\n\n### Final assistant response\n待機します。","metadata":{"memoryIndex":{
                "version":1,"title":"Task","description":"待機します。","recallable":true,"sourceKind":"conversation"}}});
            document_index(&derived, "memories", &[])
        }

        #[test]
        fn a_waiting_response_replaces_the_label_as_the_description() {
            assert_eq!(
                continuation("テストの完了を待っています。")["description"],
                "テストの完了を待っています。"
            );
        }

        #[test]
        fn a_waiting_response_marks_the_record_low_information() {
            assert_eq!(
                continuation("テストの完了を待っています。")["lowInformation"],
                true
            );
        }

        #[test]
        fn a_stored_description_derived_from_the_response_keeps_it() {
            assert_eq!(derived()["description"], "待機します。");
        }

        #[test]
        fn a_stored_description_derived_from_the_response_still_marks_the_wait() {
            assert_eq!(derived()["lowInformation"], true);
        }

        #[test]
        fn a_waiting_continuation_stays_recallable() {
            assert_eq!(derived()["recallable"], true);
        }

        #[test]
        fn a_continuation_without_a_response_is_not_marked() {
            let partial = doc(CONTINUATION_REQUEST);
            assert_eq!(
                document_index(&partial, "memories", &[]).get("lowInformation"),
                None
            );
        }

        #[test]
        fn a_result_response_replaces_the_label_as_the_description() {
            assert_eq!(
                continuation("修正が終わり、全テストが通りました。")["description"],
                "修正が終わり、全テストが通りました。"
            );
        }

        #[test]
        fn a_result_response_is_not_marked_low_information() {
            assert_eq!(
                continuation("修正が終わり、全テストが通りました。").get("lowInformation"),
                None
            );
        }

        #[test]
        fn an_empty_body_keeps_the_label() {
            assert_eq!(
                document_index(&doc(""), "memories", &[])["description"],
                LABEL
            );
        }

        #[test]
        fn an_empty_body_is_not_marked_low_information() {
            assert_eq!(
                document_index(&doc(""), "memories", &[]).get("lowInformation"),
                None
            );
        }

        #[test]
        fn a_stored_low_information_flag_is_not_read() {
            let stored = json!({"id":"s","content":"x","metadata":{"memoryIndex":{
                "version":1,"title":"Task","description":"待つだけ","lowInformation":true}}});
            assert_eq!(
                document_index(&stored, "memories", &[]).get("lowInformation"),
                None
            );
        }
    }
    #[test]
    fn low_information_records_sort_after_equal_relevance_records() {
        // サーバーは memoryIndex を7項目だけで作り直して返すため、保存した印には頼らず、
        // 本文の依頼節（固定ラベル）と回答から検索側が判定する。
        let label = crate::claude_transcript::CONTINUATION_LABEL;
        let served = |id: &str, request: &str, response: &str| {
            let index = build_memory_index("Selection state", request, response, "2026-10-01T00:00:00.000Z", "conversation");
            let keys = ["version", "title", "description", "sections", "recallable", "sourceKind", "sourceUpdatedAt"];
            let seven: Value = keys.iter().map(|k| (k.to_string(), index[*k].clone())).collect::<serde_json::Map<_, _>>().into();
            assert_eq!(index.as_object().unwrap().len(), keys.len());
            json!({"id":id,"containerTag":"memories",
                "content":format!("### User request\n{request}\n\n### Final assistant response\n{response}"),
                "metadata":{"memoryIndex":seven}})
        };
        let low = served("low", label, "Selection state の結果を待っています。");
        let normal = served("normal", label, "Selection state の修正が終わりました。");
        let (config, handle, _) = fixture(vec![
            json!({"searchScope":"all-containers","searchedContainers":["memories"],"spaceDiscoveryComplete":true,"results":[low,normal]}),
        ]);
        let result = search_index(&config, &json!({"query":"Selection state"})).unwrap();
        handle.join().unwrap();
        let ids: Vec<_> = result["results"].as_array().unwrap().iter().map(|i| text(&i["id"])).collect();
        assert_eq!(ids, vec!["normal", "low"]);
    }
    #[test]
    fn expired_deadline_rejects_before_network() {
        assert!(timeout(&json!({"deadlineEpochMs":1})).is_err());
        assert_eq!(timeout(&json!({"timeoutMs":300})).unwrap(), 300);
    }

    fn offline_config() -> Config {
        Config {
            base_url: "http://127.0.0.1:9".into(),
            api_key: "fixture-key".into(),
            raw: json!({}),
            codex_home: std::path::PathBuf::new(),
            roots: crate::paths::Roots {
                config: std::path::PathBuf::new(),
                state: std::path::PathBuf::new(),
            },
        }
    }

    mod date_millis {
        use super::*;

        const OCT_1_2026_UTC: i64 = 1_790_812_800_000;

        #[test]
        fn an_rfc3339_timestamp_with_an_offset() {
            assert_eq!(date_millis("2026-10-01T09:00:00+09:00"), Some(OCT_1_2026_UTC));
        }

        #[test]
        fn an_rfc3339_timestamp_with_milliseconds() {
            assert_eq!(date_millis("2026-10-01T00:00:00.123Z"), Some(OCT_1_2026_UTC + 123));
        }

        #[test]
        fn minute_precision_with_an_offset() {
            assert_eq!(date_millis("2026-10-01T09:00+09:00"), Some(OCT_1_2026_UTC));
        }

        #[test]
        fn an_rfc2822_timestamp() {
            assert_eq!(date_millis("Thu, 01 Oct 2026 00:00:00 +0000"), Some(OCT_1_2026_UTC));
        }

        #[test]
        fn a_date_only_is_utc_midnight() {
            assert_eq!(date_millis("2026-10-01"), Some(OCT_1_2026_UTC));
        }

        #[test]
        fn a_time_without_a_zone_is_local() {
            let local = chrono::Local
                .with_ymd_and_hms(2026, 10, 1, 12, 30, 0)
                .earliest()
                .unwrap()
                .timestamp_millis();
            assert_eq!(date_millis("2026-10-01 12:30:00"), Some(local));
        }

        #[test]
        fn a_time_without_seconds_or_a_zone_is_local() {
            let local = chrono::Local
                .with_ymd_and_hms(2026, 10, 1, 12, 30, 0)
                .earliest()
                .unwrap()
                .timestamp_millis();
            assert_eq!(date_millis("2026-10-01T12:30"), Some(local));
        }

        #[test]
        fn an_impossible_calendar_date() {
            assert_eq!(date_millis("2026-13-45"), None);
        }

        #[test]
        fn an_impossible_zoneless_time() {
            assert_eq!(date_millis("2026-02-30T10:00:00"), None);
        }

        #[test]
        fn text_that_is_not_a_date() {
            assert_eq!(date_millis("yesterday"), None);
        }

        #[test]
        fn an_empty_string() {
            assert_eq!(date_millis(""), None);
        }
    }

    mod meaningful {
        use super::*;

        fn lines(s: &str) -> Vec<String> {
            meaningful(s).collect()
        }

        #[test]
        fn plain_lines_pass_through() {
            assert_eq!(lines("first\nsecond"), vec!["first", "second"]);
        }

        #[test]
        fn markdown_headings_are_dropped() {
            assert_eq!(lines("# Title\n### Sub\nbody"), vec!["body"]);
        }

        #[test]
        fn fenced_code_is_dropped() {
            assert_eq!(lines("before\n```rust\nlet x = 1;\n```\nafter"), vec!["before", "after"]);
        }

        #[test]
        fn an_unclosed_fence_drops_the_rest() {
            assert_eq!(lines("before\n```\nhidden\nalso hidden"), vec!["before"]);
        }

        #[test]
        fn list_markers_and_emphasis_are_stripped() {
            assert_eq!(lines("- **bold** item\n1. `code` step"), vec!["bold item", "code step"]);
        }

        #[test]
        fn thread_links_alone_on_a_line_are_dropped() {
            assert_eq!(lines("[task](codex://thread/abc)\nkept"), vec!["kept"]);
        }

        #[test]
        fn metadata_lines_are_dropped() {
            assert_eq!(lines("Session: s1\nupdated_at: 2026-10-01\ncwd: C:/x\nkept"), vec!["kept"]);
        }

        #[test]
        fn blank_input() {
            assert_eq!(lines(" \n\n"), Vec::<String>::new());
        }
    }

    mod matching_section {
        use super::*;

        const DOC: &str = "# Alpha\nalpha body\n## Beta\nbeta body\n## Gamma\ngamma body\n# Delta\ndelta body";

        fn terms(t: &[&str]) -> Vec<String> {
            t.iter().map(|s| s.to_string()).collect()
        }

        #[test]
        fn no_terms_keeps_the_whole_text() {
            assert_eq!(matching_section(DOC, &[]), DOC);
        }

        #[test]
        fn a_term_that_matches_no_heading_keeps_the_whole_text() {
            assert_eq!(matching_section(DOC, &terms(&["body"])), DOC);
        }

        #[test]
        fn a_sub_section_ends_at_the_next_heading_of_the_same_level() {
            assert_eq!(matching_section(DOC, &terms(&["beta"])), "## Beta\nbeta body\n");
        }

        #[test]
        fn the_last_sub_section_ends_at_the_next_higher_heading() {
            assert_eq!(matching_section(DOC, &terms(&["gamma"])), "## Gamma\ngamma body\n");
        }

        #[test]
        fn a_top_section_includes_its_sub_sections() {
            assert_eq!(
                matching_section(DOC, &terms(&["alpha"])),
                "# Alpha\nalpha body\n## Beta\nbeta body\n## Gamma\ngamma body\n"
            );
        }

        #[test]
        fn the_last_section_runs_to_the_end() {
            assert_eq!(matching_section(DOC, &terms(&["delta"])), "# Delta\ndelta body");
        }

        #[test]
        fn the_heading_with_more_matching_terms_wins() {
            let doc = "# Alpha beta\nx\n# Alpha beta gamma\ny\n";
            assert_eq!(
                matching_section(doc, &terms(&["alpha", "beta", "gamma"])),
                "# Alpha beta gamma\ny\n"
            );
        }

        #[test]
        fn the_import_heading_never_selects() {
            let doc = "# Codex saved memory import: gamma\nbody";
            assert_eq!(matching_section(doc, &terms(&["gamma"])), doc);
        }
    }

    mod list_topics {
        use super::*;

        fn valid() -> Value {
            json!({"topics":[{"topic":"rust","documentCount":3,"extra":1}],"unclassifiedCount":2})
        }

        #[test]
        fn a_plain_listing_has_no_query_string() {
            let (config, handle, requests) = fixture(vec![valid()]);
            let result = list_topics(&config, &json!({})).unwrap();
            handle.join().unwrap();
            assert_eq!(
                result,
                json!({"topics":[{"topic":"rust","documentCount":3}],"unclassifiedCount":2})
            );
            assert_eq!(requests.lock().unwrap()[0]["path"], "/v4/topics");
        }

        #[test]
        fn a_page_request_sends_page_and_limit() {
            let (config, handle, requests) = fixture(vec![valid()]);
            list_topics(&config, &json!({"page":2})).unwrap();
            handle.join().unwrap();
            assert_eq!(requests.lock().unwrap()[0]["path"], "/v4/topics?page=2&limit=100");
        }

        #[test]
        fn pagination_is_passed_through() {
            let mut response = valid();
            response["pagination"] = json!({"page":1,"limit":10,"total":1});
            let (config, handle, _) = fixture(vec![response]);
            let result = list_topics(&config, &json!({"limit":10})).unwrap();
            handle.join().unwrap();
            assert_eq!(result["pagination"], json!({"page":1,"limit":10,"total":1}));
        }

        fn error_of(response: Value) -> String {
            let (config, handle, _) = fixture(vec![response]);
            let error = list_topics(&config, &json!({})).unwrap_err();
            handle.join().unwrap();
            error.to_string()
        }

        #[test]
        fn topics_that_are_not_a_list() {
            assert_eq!(
                error_of(json!({"topics":"x","unclassifiedCount":0})),
                "Invalid memory topic-list response"
            );
        }

        #[test]
        fn a_missing_unclassified_count() {
            assert_eq!(
                error_of(json!({"topics":[]})),
                "Invalid memory topic-list response"
            );
        }

        #[test]
        fn a_topic_without_a_name() {
            assert_eq!(
                error_of(json!({"topics":[{"topic":"","documentCount":1}],"unclassifiedCount":0})),
                "Invalid memory topic-list response"
            );
        }

        #[test]
        fn a_topic_without_a_count() {
            assert_eq!(
                error_of(json!({"topics":[{"topic":"rust"}],"unclassifiedCount":0})),
                "Invalid memory topic-list response"
            );
        }
    }

    mod latest {
        use super::*;

        fn candidate(id: &str, index: Value) -> Candidate {
            let mut index = index;
            index["id"] = json!(id);
            Candidate {
                row: json!({}),
                index,
                rank: 0,
                relevance: 0.,
                index_relevance: 0.,
                matches: vec![],
                project_only: false,
            }
        }
        fn turn(source: &str, created: &str) -> Value {
            json!({"containerTag":"c","sessionId":"s","turn":1,"part":1,
                "sourceUpdatedAt":source,"createdAt":created})
        }
        fn ids(candidates: Vec<Candidate>) -> Vec<String> {
            candidates.iter().map(|c| text(&c.index["id"]).to_owned()).collect()
        }

        #[test]
        fn the_later_source_date_replaces_the_earlier_revision() {
            let kept = latest(vec![
                candidate("old", turn("2026-09-01T00:00:00Z", "")),
                candidate("new", turn("2026-10-01T00:00:00Z", "")),
            ]);
            assert_eq!(ids(kept), vec!["new"]);
        }

        #[test]
        fn an_earlier_revision_listed_later_is_dropped() {
            let kept = latest(vec![
                candidate("new", turn("2026-10-01T00:00:00Z", "")),
                candidate("old", turn("2026-09-01T00:00:00Z", "")),
            ]);
            assert_eq!(ids(kept), vec!["new"]);
        }

        #[test]
        fn equal_source_dates_fall_back_to_the_creation_date() {
            let kept = latest(vec![
                candidate("first", turn("2026-10-01T00:00:00Z", "2026-10-02T00:00:00Z")),
                candidate("second", turn("2026-10-01T00:00:00Z", "2026-10-03T00:00:00Z")),
            ]);
            assert_eq!(ids(kept), vec!["second"]);
        }

        #[test]
        fn equal_dates_keep_the_first_revision() {
            let kept = latest(vec![
                candidate("first", turn("2026-10-01T00:00:00Z", "")),
                candidate("second", turn("2026-10-01T00:00:00Z", "")),
            ]);
            assert_eq!(ids(kept), vec!["first"]);
        }

        #[test]
        fn different_parts_are_both_kept() {
            let mut other = turn("2026-10-01T00:00:00Z", "");
            other["part"] = json!(2);
            let kept = latest(vec![candidate("p1", turn("2026-10-01T00:00:00Z", "")), candidate("p2", other)]);
            assert_eq!(ids(kept), vec!["p1", "p2"]);
        }

        #[test]
        fn different_containers_are_both_kept() {
            let mut other = turn("2026-10-01T00:00:00Z", "");
            other["containerTag"] = json!("d");
            let kept = latest(vec![candidate("c", turn("2026-09-01T00:00:00Z", "")), candidate("d", other)]);
            assert_eq!(ids(kept), vec!["c", "d"]);
        }

        #[test]
        fn a_consolidation_is_never_replaced() {
            let mut checkpoint = turn("2026-09-01T00:00:00Z", "");
            checkpoint["consolidation"] = json!(true);
            let kept = latest(vec![
                candidate("checkpoint", checkpoint),
                candidate("turn", turn("2026-10-01T00:00:00Z", "")),
            ]);
            assert_eq!(ids(kept), vec!["checkpoint", "turn"]);
        }

        #[test]
        fn a_record_without_a_session_is_kept() {
            let kept = latest(vec![
                candidate("a", json!({"containerTag":"c","turn":1,"part":1})),
                candidate("b", json!({"containerTag":"c","turn":1,"part":1})),
            ]);
            assert_eq!(ids(kept), vec!["a", "b"]);
        }

        #[test]
        fn a_record_without_a_turn_number_is_kept() {
            let kept = latest(vec![
                candidate("a", json!({"containerTag":"c","sessionId":"s","part":1})),
                candidate("b", json!({"containerTag":"c","sessionId":"s","part":1})),
            ]);
            assert_eq!(ids(kept), vec!["a", "b"]);
        }

        #[test]
        fn the_project_id_separates_otherwise_equal_keys() {
            let mut a = turn("2026-09-01T00:00:00Z", "");
            a["provenance"] = json!({"projectId":"p1"});
            let mut b = turn("2026-10-01T00:00:00Z", "");
            b["provenance"] = json!({"projectId":"p2"});
            assert_eq!(ids(latest(vec![candidate("a", a), candidate("b", b)])), vec!["a", "b"]);
        }

        #[test]
        fn no_candidates() {
            assert_eq!(ids(latest(vec![])), Vec::<String>::new());
        }
    }

    mod format_index_item {
        use super::*;

        fn lines(v: Value) -> Vec<String> {
            format_index_item(&v).lines().map(str::to_owned).collect()
        }

        #[test]
        fn the_minimum_item() {
            assert_eq!(
                lines(json!({"id":"a","title":"T","containerTag":"c","updatedAt":"2020-01-01T00:00:00Z"})),
                vec!["- ◪ T", "  id=a | container=c | storedDate=2020-01-01T00:00:00Z"]
            );
        }

        #[test]
        fn a_missing_container_reads_unknown() {
            assert_eq!(lines(json!({"id":"a","title":"T"}))[1].split(" | ").nth(1), Some("container=unknown"));
        }

        #[test]
        fn a_source_date_is_labelled_as_such() {
            assert!(lines(json!({"id":"a","title":"T","sourceUpdatedAt":"2026-10-01T00:00:00Z"}))[1]
                .ends_with(" | sourceDate=2026-10-01T00:00:00Z"));
        }

        #[test]
        fn a_description_equal_to_the_title_is_omitted() {
            assert_eq!(lines(json!({"id":"a","title":"T","description":"T"}))[0], "- ◪ T");
        }

        #[test]
        fn a_different_description_follows_the_title() {
            assert!(lines(json!({"id":"a","title":"T","description":"D"}))[0].starts_with("- ◪ T — "));
            assert!(lines(json!({"id":"a","title":"T","description":"D"}))[0].ends_with(": D"));
        }

        #[test]
        fn markup_in_the_title_is_stripped_and_ampersands_escaped() {
            assert_eq!(lines(json!({"id":"a","title":"<b>x</b> & y"}))[0], "- ◪ x &amp; y");
        }

        #[test]
        fn only_the_first_three_topics_are_shown() {
            assert!(lines(json!({"id":"a","title":"T","topics":["t1","t2","t3","t4"]}))[1]
                .contains(" | topics=t1, t2, t3 | "));
        }

        #[test]
        fn only_the_first_two_sections_are_covered() {
            let line = lines(json!({"id":"a","title":"T","sections":["s1","s2","s3"]}))[0].clone();
            assert!(line.contains("s1") && line.contains("s2") && !line.contains("s3"));
        }

        #[test]
        fn provenance_with_a_project_and_an_id() {
            assert!(lines(json!({"id":"a","title":"T","provenance":{"project":"P","projectId":"repo_p"}}))[1]
                .contains(" | provenance=P (repo_p) | "));
        }

        #[test]
        fn provenance_falls_back_to_the_container() {
            assert!(lines(json!({"id":"a","title":"T","provenance":{"containerTag":"box"}}))[1]
                .contains(" | provenance=box | "));
        }

        #[test]
        fn a_multi_part_record_shows_its_part() {
            assert!(lines(json!({"id":"a","title":"T","part":1,"parts":2}))[1].contains(" | part=1/2"));
        }

        #[test]
        fn a_single_part_record_hides_its_part() {
            assert!(!lines(json!({"id":"a","title":"T","part":1,"parts":1}))[1].contains("part="));
        }

        #[test]
        fn a_consolidation_is_a_checkpoint() {
            assert!(lines(json!({"id":"a","title":"T","consolidation":true}))[1]
                .ends_with(" | kind=consolidated-checkpoint"));
        }

        #[test]
        fn special_source_kinds_are_shown() {
            for kind in ["compaction-summary", "mid-turn-message", "question-answer"] {
                assert!(lines(json!({"id":"a","title":"T","sourceKind":kind}))[1]
                    .ends_with(&format!(" | kind={kind}")));
            }
        }

        #[test]
        fn an_ordinary_source_kind_is_hidden() {
            assert!(!lines(json!({"id":"a","title":"T","sourceKind":"conversation"}))[1].contains("kind="));
        }

        #[test]
        fn a_search_excerpt_adds_a_line() {
            let all = lines(json!({"id":"a","title":"T","searchExcerpt":"found <i>it</i>"}));
            assert_eq!(all.len(), 3);
            assert!(all[2].ends_with(": found it"));
        }
    }

    mod build_memory_index {
        use super::*;

        fn build(title: &str, request: &str, response: &str, at: &str) -> Value {
            build_memory_index(title, request, response, at, "conversation")
        }

        const INVOCATION: &str = "<skill><name>gogo</name><path>x</path>definition</skill>\n/gogo";

        fn expected(title: &str, description: &str, sections: &[&str], recallable: bool) -> Value {
            json!({"version":1,"title":title,"description":description,"sections":sections,
                "recallable":recallable,"sourceKind":"conversation","sourceUpdatedAt":"2026-10-01T00:00:00Z"})
        }

        fn built(title: &str, request: &str, response: &str) -> Value {
            build(title, request, response, "2026-10-01T00:00:00Z")
        }

        fn long_response() -> String {
            format!(
                "## 検証\n```rust\nignored answer\n```\nSession: metadata\n[task](codex://thread/old)\nありがとう。\n了解です。\n- [保持した根拠](https://example.test)\n## 理由\n{}",
                "後続の詳しい説明。\n".repeat(100)
            )
        }

        #[test]
        fn a_detailed_response_with_a_request_keeps_the_request_and_its_headings() {
            assert_eq!(
                built("Kiriha", "選択を直す", &long_response()),
                expected("Kiriha", "選択を直す", &["検証", "理由"], true)
            );
        }

        #[test]
        fn a_brief_request_and_a_brief_response_are_not_recallable() {
            assert_eq!(
                built("Kiriha", "はい", "完了です。"),
                expected("Kiriha", "はい", &[], false)
            );
        }

        #[test]
        fn a_brief_request_with_a_sectioned_response_is_described_by_the_title() {
            assert_eq!(
                built("Kiriha", "はい", "## 検証\n修正済み"),
                expected("Kiriha", "Kirihaの継続結果・詳細", &["検証"], true)
            );
        }

        #[test]
        fn a_brief_request_with_a_response_just_below_the_detail_length() {
            let below = format!("{}x", "😀".repeat(79));
            assert_eq!(
                built("Kiriha", "はい", &below),
                expected("Kiriha", "はい", &[], false)
            );
        }

        #[test]
        fn a_brief_request_with_a_response_at_the_detail_length() {
            assert_eq!(
                built("Kiriha", "はい", &"😀".repeat(80)),
                expected("Kiriha", "Kirihaの継続結果・詳細", &[], true)
            );
        }

        #[test]
        fn a_bare_invocation_with_a_detailed_response_is_described_by_the_response() {
            let boundary = "😀".repeat(80);
            assert_eq!(
                built("Kiriha", INVOCATION, &boundary),
                expected("Kiriha", &boundary, &[], true)
            );
        }

        #[test]
        fn a_bare_invocation_with_a_brief_response_is_not_recallable() {
            assert_eq!(
                built("Kiriha", INVOCATION, "完了です。"),
                expected("Kiriha", "完了です。", &[], false)
            );
        }

        #[test]
        fn a_bare_slash_command_is_its_own_description() {
            assert_eq!(
                built("Kiriha", "/gogo", "完了です。"),
                expected("Kiriha", "/gogo", &[], true)
            );
        }

        #[test]
        fn a_thanks_request_is_described_by_the_response() {
            assert_eq!(
                built("Kiriha", "ありがとう。", "完了です。"),
                expected("Kiriha", "完了です。", &[], false)
            );
        }

        #[test]
        fn an_empty_request_is_described_by_the_first_kept_response_line() {
            assert_eq!(
                built("Kiriha", "", &long_response()),
                expected("Kiriha", "保持した根拠", &["検証", "理由"], false)
            );
        }

        #[test]
        fn a_placeholder_title_with_nothing_else_reads_saved_record() {
            assert_eq!(
                built("Codex task", "", ""),
                expected("保存された記録", "", &[], false)
            );
        }

        #[test]
        fn a_manual_record_without_a_title_is_named_by_its_request() {
            assert_eq!(
                built("", "手動記録を保存", &"未使用の回答\n".repeat(100)),
                expected("手動記録を保存", "手動記録を保存", &[], true)
            );
        }

        #[test]
        fn a_request_names_the_description() {
            let index = build("Task", "fix the bug", "", "");
            assert_eq!((index["title"].clone(), index["description"].clone()), (json!("Task"), json!("fix the bug")));
        }

        #[test]
        fn a_placeholder_title_falls_back_to_the_request_line() {
            assert_eq!(build("s", "fix the bug", "", "")["title"], "fix the bug");
        }

        #[test]
        fn no_title_and_no_request_reads_saved_record() {
            assert_eq!(build("", "", "", "")["title"], "保存された記録");
        }

        #[test]
        fn headings_in_the_response_become_unique_sections() {
            let index = build("T", "r", "# One\n## Two\n## One\ntext", "");
            assert_eq!(index["sections"], json!(["One", "Two"]));
        }

        #[test]
        fn at_most_four_sections_are_kept() {
            let index = build("T", "r", "# a\n# b\n# c\n# d\n# e", "");
            assert_eq!(index["sections"], json!(["a", "b", "c", "d"]));
        }

        #[test]
        fn a_valid_source_timestamp_is_kept() {
            assert_eq!(build("T", "r", "", "2026-10-01T00:00:00Z")["sourceUpdatedAt"], "2026-10-01T00:00:00Z");
        }

        #[test]
        fn an_invalid_source_timestamp_is_dropped() {
            assert!(build("T", "r", "", "2026-10-01").get("sourceUpdatedAt").is_none());
        }

        #[test]
        fn an_empty_request_is_not_recallable() {
            assert_eq!(build("T", "", "", "")["recallable"], false);
        }

        #[test]
        fn a_bare_invocation_with_a_detailed_answer_is_recallable() {
            let request = "<skill><name>gogo</name><path>x</path>definition</skill>\n/gogo";
            assert_eq!(build("T", request, "# 検証\n結果", "")["recallable"], true);
        }

        #[test]
        fn a_bare_invocation_without_detail_is_not_recallable() {
            let request = "<skill><name>gogo</name><path>x</path>definition</skill>\n/gogo";
            assert_eq!(build("T", request, "", "")["recallable"], false);
        }

        #[test]
        fn a_brief_acknowledgement_is_not_recallable() {
            assert_eq!(build("T", "はい", "", "")["recallable"], false);
        }

        #[test]
        fn the_description_without_a_request_comes_from_the_response() {
            assert_eq!(build("T", "", "first answer line", "")["description"], "first answer line");
        }

        #[test]
        fn the_source_kind_is_recorded() {
            assert_eq!(build_memory_index("T", "r", "", "", "organization")["sourceKind"], "organization");
        }
    }

    mod document_index {
        use super::*;

        fn index(doc: Value) -> Value {
            document_index(&doc, "fallback", &[])
        }

        #[test]
        fn the_container_tag_wins_over_the_tag_list() {
            assert_eq!(index(json!({"id":"a","containerTag":"one","containerTags":["two"]}))["containerTag"], "one");
        }

        #[test]
        fn the_first_listed_tag_is_the_container_without_a_container_tag() {
            assert_eq!(index(json!({"id":"a","containerTags":["two"]}))["containerTag"], "two");
        }

        #[test]
        fn the_fallback_is_the_container_without_any_tag() {
            assert_eq!(index(json!({"id":"a"}))["containerTag"], "fallback");
        }

        #[test]
        fn topics_come_from_the_array_first() {
            assert_eq!(index(json!({"id":"a","topics":[" x ","x","y"],"topic":"z"}))["topics"], json!(["x","y"]));
        }

        #[test]
        fn a_single_topic_string_is_used() {
            assert_eq!(index(json!({"id":"a","topic":"z"}))["topics"], json!(["z"]));
        }

        #[test]
        fn metadata_topics_are_the_last_resort() {
            assert_eq!(index(json!({"id":"a","metadata":{"topics":["m"]}}))["topics"], json!(["m"]));
        }

        #[test]
        fn a_consolidation_lists_its_source_memories() {
            let doc = json!({"id":"a","metadata":{"sm_consolidation":true,"sourceMemoryIds":["x"," y ",""]}});
            let out = index(doc);
            assert_eq!((out["consolidation"].clone(), out["sourceMemoryIds"].clone()), (json!(true), json!(["x","y"])));
        }

        #[test]
        fn source_memory_ids_are_ignored_without_the_flag() {
            assert_eq!(index(json!({"id":"a","metadata":{"sourceMemoryIds":["x"]}}))["sourceMemoryIds"], json!([]));
        }

        #[test]
        fn a_search_excerpt_is_shortened_and_kept() {
            assert_eq!(index(json!({"id":"a","searchExcerpt":" <b>hit</b> "}))["searchExcerpt"], "hit");
        }

        #[test]
        fn a_blank_search_excerpt_is_dropped() {
            assert!(index(json!({"id":"a","searchExcerpt":"  "})).get("searchExcerpt").is_none());
        }

        #[test]
        fn session_fields_are_copied_from_the_metadata() {
            let out = index(json!({"id":"a","metadata":{"sessionId":"s","sm_source":"codex","turn":3,"part":1,"parts":2}}));
            assert_eq!(
                (out["sessionId"].clone(), out["sessionSource"].clone(), out["turn"].clone(), out["part"].clone(), out["parts"].clone()),
                (json!("s"), json!("codex"), json!(3), json!(1), json!(2))
            );
        }

        #[test]
        fn a_date_with_the_iso_shape_is_kept() {
            let out = index(json!({"id":"a","createdAt":"2026-10-01T00:00:00Z"}));
            assert_eq!(out["createdAt"], "2026-10-01T00:00:00Z");
        }

        #[test]
        fn a_date_without_a_time_is_dropped() {
            let out = index(json!({"id":"a","updatedAt":"2026-10-01"}));
            assert_eq!(out.get("updatedAt"), None);
        }

        #[test]
        fn a_saved_index_is_used_as_is() {
            let saved = build_memory_index("Saved", "request", "", "2026-10-01T00:00:00Z", "conversation");
            let out = index(json!({"id":"a","metadata":{"memoryIndex":saved}}));
            assert_eq!((out["title"].clone(), out["description"].clone()), (json!("Saved"), json!("request")));
        }

        #[test]
        fn a_degraded_saved_description_is_rebuilt_from_the_request_section() {
            let saved = json!({"version":1,"title":"Saved","description":"<skill><name>x</name>","sourceKind":"conversation"});
            let out = index(json!({"id":"a","content":"### User request\nreal request\n### Final assistant response\nok","metadata":{"memoryIndex":saved}}));
            assert_eq!(out["description"], "real request");
        }

        #[test]
        fn saved_sections_are_limited_to_four() {
            let saved = json!({"version":1,"title":"T","description":"d","sections":["a","b","c","d","e"]});
            assert_eq!(index(json!({"id":"a","metadata":{"memoryIndex":saved}}))["sections"], json!(["a","b","c","d"]));
        }

        #[test]
        fn a_saved_not_recallable_flag_wins() {
            let saved = json!({"version":1,"title":"T","description":"d","recallable":false});
            assert_eq!(index(json!({"id":"a","metadata":{"memoryIndex":saved}}))["recallable"], false);
        }

        #[test]
        fn an_organization_record_stays_recallable() {
            let saved = json!({"version":1,"title":"T","description":"はい","recallable":true,"sourceKind":"organization"});
            assert_eq!(index(json!({"id":"a","metadata":{"memoryIndex":saved}}))["recallable"], true);
        }

        #[test]
        fn a_legacy_record_with_nothing_to_show_is_not_recallable() {
            assert_eq!(index(json!({"id":"a","content":""}))["recallable"], false);
        }

        #[test]
        fn a_legacy_title_prefers_the_metadata_title() {
            assert_eq!(index(json!({"id":"a","title":"doc","metadata":{"title":"meta"},"content":"x"}))["title"], "meta");
        }

        #[test]
        fn a_placeholder_document_title_is_skipped() {
            assert_eq!(index(json!({"id":"a","title":"Memory abc123","content":"# Heading\nbody"}))["title"], "Heading");
        }

        #[test]
        fn a_conversation_type_sets_the_source_kind() {
            let out = index(json!({"id":"a","content":"# H\nbody","metadata":{"type":"conversation"}}));
            assert_eq!(out["sourceKind"], "conversation");
        }

        #[test]
        fn any_other_legacy_record_is_a_historical_document() {
            assert_eq!(index(json!({"id":"a","content":"# H\nbody"}))["sourceKind"], "historical-document");
        }

        #[test]
        fn terms_select_the_matching_section_of_a_legacy_record() {
            let doc = json!({"id":"a","content":"# Alpha\nx\n# Beta\ny"});
            let out = document_index(&doc, "", &["beta".to_owned()]);
            assert_eq!(out["title"], "Beta");
        }

        #[test]
        fn provenance_collects_the_non_empty_fields() {
            let out = index(json!({"id":"a","metadata":{"project":" P ","filepath":"src/a.rs","sm_project_id":"repo_p"}}));
            assert_eq!(out["provenance"], json!({"project":"P","projectId":"repo_p","containerTag":"fallback","filepath":"src/a.rs"}));
        }
    }

    mod query_terms {
        use super::*;

        #[test]
        fn an_empty_query() {
            assert_eq!(query_terms("", false), Vec::<String>::new());
        }

        #[test]
        fn words_are_lowercased_and_deduplicated() {
            assert_eq!(query_terms("Rust rust RUST", false), vec!["rust"]);
        }

        #[test]
        fn one_letter_words_are_dropped() {
            assert_eq!(query_terms("a rust b", false), vec!["rust"]);
        }

        #[test]
        fn at_most_thirty_terms_are_returned() {
            let query = (0..40).map(|i| format!("term{i:02}")).collect::<Vec<_>>().join(" ");
            assert_eq!(query_terms(&query, false).len(), 30);
        }

        #[test]
        fn identifiers_come_first_in_automatic_mode() {
            assert_eq!(query_terms("fix Rust_api-v2 here", true).first().map(String::as_str), Some("rust_api-v2"));
        }

        #[test]
        fn identifiers_are_split_in_manual_mode() {
            assert_eq!(query_terms("rust_api", false), vec!["rust_api"]);
        }

        #[test]
        fn adjacent_japanese_words_make_a_compound() {
            assert_eq!(query_terms("拡張機能", false), vec!["拡張機能"]);
        }

        #[test]
        fn a_path_in_an_automatic_query_is_reduced_to_its_project() {
            assert_eq!(query_terms(r#""D:\Dev\Remnifold\src" index"#, true), vec!["remnifold", "index"]);
        }
    }

    mod organization_source_page {
        use super::*;

        fn page() -> Value {
            json!({"protocol":1,"documentId":"doc","revision":"r1","hasMore":false,"nextCursor":null,
                "sources":[{"id":"s1","containerTag":"c","createdAt":"2026-10-01T00:00:00Z","updatedAt":"2026-10-02T00:00:00Z"}]})
        }
        fn source(page: &mut Value) -> &mut Value {
            &mut page["sources"][0]
        }
        fn is_invalid(page: &Value) -> bool {
            organization_source_page(page, "doc")
                .is_err_and(|e| e.to_string() == "Invalid organization source page.")
        }

        #[test]
        fn a_minimal_page_is_projected() {
            assert_eq!(organization_source_page(&page(), "doc").unwrap(), page());
        }

        #[test]
        fn unknown_fields_are_dropped() {
            let mut input = page();
            input["extra"] = json!(1);
            source(&mut input)["secret"] = json!("x");
            assert_eq!(organization_source_page(&input, "doc").unwrap(), page());
        }

        #[test]
        fn a_capture_part_keeps_its_group_and_part() {
            let mut input = page();
            source(&mut input)["sourceKind"] = json!("capturePart");
            source(&mut input)["groupId"] = json!("g");
            source(&mut input)["part"] = json!(10000);
            let out = organization_source_page(&input, "doc").unwrap();
            assert_eq!(
                (out["sources"][0]["groupId"].clone(), out["sources"][0]["part"].clone()),
                (json!("g"), json!(10000))
            );
        }

        #[test]
        fn a_capture_part_without_a_group() {
            let mut input = page();
            source(&mut input)["sourceKind"] = json!("capturePart");
            source(&mut input)["part"] = json!(1);
            assert!(is_invalid(&input));
        }

        #[test]
        fn a_capture_part_number_outside_the_range() {
            for part in [0, 10001] {
                let mut input = page();
                source(&mut input)["sourceKind"] = json!("capturePart");
                source(&mut input)["groupId"] = json!("g");
                source(&mut input)["part"] = json!(part);
                assert!(is_invalid(&input), "part {part}");
            }
        }

        #[test]
        fn an_unknown_source_kind() {
            let mut input = page();
            source(&mut input)["sourceKind"] = json!("other");
            assert!(is_invalid(&input));
        }

        #[test]
        fn a_known_source_kind_is_kept() {
            let mut input = page();
            source(&mut input)["sourceKind"] = json!("checkpoint");
            assert_eq!(organization_source_page(&input, "doc").unwrap()["sources"][0]["sourceKind"], "checkpoint");
        }

        #[test]
        fn a_wrong_protocol() {
            let mut input = page();
            input["protocol"] = json!(2);
            assert!(is_invalid(&input));
        }

        #[test]
        fn a_page_for_another_document() {
            let mut input = page();
            input["documentId"] = json!("other");
            assert!(is_invalid(&input));
        }

        #[test]
        fn a_has_more_flag_that_is_not_a_boolean() {
            let mut input = page();
            input["hasMore"] = json!("no");
            assert!(is_invalid(&input));
        }

        #[test]
        fn more_pages_need_a_cursor() {
            let mut input = page();
            input["hasMore"] = json!(true);
            assert!(is_invalid(&input));
        }

        #[test]
        fn more_pages_keep_their_cursor() {
            let mut input = page();
            input["hasMore"] = json!(true);
            input["nextCursor"] = json!("next");
            assert_eq!(organization_source_page(&input, "doc").unwrap()["nextCursor"], "next");
        }

        #[test]
        fn the_last_page_must_not_have_a_cursor() {
            let mut input = page();
            input["nextCursor"] = json!("next");
            assert!(is_invalid(&input));
        }

        #[test]
        fn more_than_fifty_sources() {
            let mut input = page();
            input["sources"] = json!(vec![page()["sources"][0].clone(); 51]);
            assert!(is_invalid(&input));
        }

        #[test]
        fn exactly_fifty_sources() {
            let mut input = page();
            input["sources"] = json!(vec![page()["sources"][0].clone(); 50]);
            assert!(organization_source_page(&input, "doc").is_ok());
        }

        #[test]
        fn a_source_id_over_sixty_four_bytes() {
            let mut input = page();
            source(&mut input)["id"] = json!("x".repeat(65));
            assert!(is_invalid(&input));
        }

        #[test]
        fn an_empty_source_id() {
            let mut input = page();
            source(&mut input)["id"] = json!("");
            assert!(is_invalid(&input));
        }

        #[test]
        fn a_blank_file_path() {
            let mut input = page();
            source(&mut input)["filepath"] = json!("  ");
            assert!(is_invalid(&input));
        }

        #[test]
        fn a_file_path_over_the_utf16_limit() {
            let mut input = page();
            source(&mut input)["filepath"] = json!("あ".repeat(4097));
            assert!(is_invalid(&input));
        }

        #[test]
        fn a_file_path_at_the_utf16_limit() {
            let mut input = page();
            source(&mut input)["filepath"] = json!("あ".repeat(4096));
            assert!(organization_source_page(&input, "doc").is_ok());
        }

        #[test]
        fn a_truncated_flag_replaces_the_file_path() {
            let mut input = page();
            source(&mut input)["filepathTruncated"] = json!(true);
            assert_eq!(organization_source_page(&input, "doc").unwrap()["sources"][0]["filepathTruncated"], true);
        }

        #[test]
        fn a_truncated_flag_beside_a_file_path() {
            let mut input = page();
            source(&mut input)["filepath"] = json!("a.rs");
            source(&mut input)["filepathTruncated"] = json!(true);
            assert!(is_invalid(&input));
        }

        #[test]
        fn a_false_truncated_flag() {
            let mut input = page();
            source(&mut input)["filepathTruncated"] = json!(false);
            assert!(is_invalid(&input));
        }

        #[test]
        fn a_missing_revision() {
            let mut input = page();
            input["revision"] = Value::Null;
            assert!(is_invalid(&input));
        }

        #[test]
        fn a_projection_over_sixty_four_kilobytes() {
            let mut input = page();
            let mut row = page()["sources"][0].clone();
            row["containerTag"] = json!("c".repeat(640));
            row["filepath"] = json!("p".repeat(4096));
            input["sources"] = json!(vec![row; 50]);
            assert!(is_invalid(&input));
        }
    }

    mod read_document_page {
        use super::*;

        #[test]
        fn an_empty_cursor_is_rejected_before_any_request() {
            let error = read_document_page(&offline_config(), "doc", Some("")).unwrap_err();
            assert_eq!(error.to_string(), "Invalid organization source cursor.");
        }

        #[test]
        fn a_cursor_over_2048_bytes_is_rejected_before_any_request() {
            let error = read_document_page(&offline_config(), "doc", Some(&"c".repeat(2049))).unwrap_err();
            assert_eq!(error.to_string(), "Invalid organization source cursor.");
        }

        #[test]
        fn a_cursor_is_percent_encoded_into_the_path() {
            let page = json!({"organizationSources":{"protocol":1,"documentId":"a/b","revision":"r","hasMore":false,"sources":[]}});
            let (config, handle, requests) = fixture(vec![page]);
            read_document_page(&config, "a/b", Some("x y")).unwrap();
            handle.join().unwrap();
            assert_eq!(requests.lock().unwrap()[0]["path"], "/v3/documents/a%2Fb?sourceCursor=x%20y");
        }

        #[test]
        fn a_full_document_in_a_page_response_is_rejected() {
            let page = json!({"content":"x","organizationSources":{"protocol":1,"documentId":"doc","revision":"r","hasMore":false,"sources":[]}});
            let (config, handle, _) = fixture(vec![page]);
            let error = read_document_page(&config, "doc", Some("c")).unwrap_err();
            handle.join().unwrap();
            assert!(error.to_string().starts_with("Organization source paging is unavailable"));
        }

        #[test]
        fn enrichment_keeps_only_the_status_fields() {
            let doc = json!({"id":"doc","content":"body","enrichment":{"embeddingStatus":"done","error":null,"secret":"x"}});
            let (config, handle, _) = fixture(vec![doc]);
            let read = read_document_page(&config, "doc", None).unwrap();
            handle.join().unwrap();
            assert_eq!(read["document"]["enrichment"], json!({"embeddingStatus":"done","error":null}));
        }

        #[test]
        fn a_document_without_enrichment_has_no_enrichment_field() {
            let (config, handle, _) = fixture(vec![json!({"id":"doc","content":"body"})]);
            let read = read_document_page(&config, "doc", None).unwrap();
            handle.join().unwrap();
            assert!(read["document"].get("enrichment").is_none());
        }

        #[test]
        fn the_summary_is_used_when_there_is_no_content() {
            let (config, handle, _) = fixture(vec![json!({"id":"doc","summary":"only summary"})]);
            let read = read_document_page(&config, "doc", None).unwrap();
            handle.join().unwrap();
            assert_eq!(read["document"]["content"], "only summary");
        }
    }

    mod search_index {
        use super::*;

        #[test]
        fn an_empty_query_returns_nothing_without_a_request() {
            let result = search_index(&offline_config(), &json!({"query":"  "})).unwrap();
            assert_eq!(result["total"], 0);
            assert_eq!(result["searchScope"], "none");
        }

        #[test]
        fn an_automatic_query_without_useful_terms_is_cleared() {
            let result = search_index(&offline_config(), &json!({"query":"修正してください","automatic":true})).unwrap();
            assert_eq!(result["query"], "");
        }

        #[test]
        fn an_explicit_container_is_searched_alone() {
            let found = json!({"results":[row("hit", "Kiriha 選択")]});
            let (config, handle, requests) = fixture(vec![found]);
            let result = search_index(&config, &json!({"query":"Kiriha","containerTag":"memories"})).unwrap();
            handle.join().unwrap();
            assert_eq!(result["searchScope"], "explicit-container");
            assert_eq!(result["results"][0]["id"], "hit");
            assert_eq!(requests.lock().unwrap()[0]["body"], json!({"containerTag":"memories","q":"Kiriha","limit":20}));
        }

        #[test]
        fn every_space_failing_is_an_error() {
            let (config, handle, _) = fixture(vec![json!({"__status":500,"error":"x"})]);
            let error = search_index(&config, &json!({"query":"Kiriha","containerTag":"memories"})).unwrap_err();
            handle.join().unwrap();
            assert_eq!(error.to_string(), "Remnifold search unavailable for all requested spaces");
        }

        #[test]
        fn a_failed_hydration_marks_the_document_and_hides_it_from_automatic_recall() {
            let legacy = json!({"id":"legacy","containerTag":"memories","semanticSimilarity":0.9});
            let (config, handle, _) = fixture(vec![
                json!({"searchScope":"all-containers","searchedContainers":["memories"],"spaceDiscoveryComplete":true,"results":[legacy]}),
                json!({"__status":500,"error":"x"}),
            ]);
            let result = search_index(&config, &json!({"query":"Kiriha"})).unwrap();
            handle.join().unwrap();
            assert_eq!(result["failedDocuments"], json!(["legacy"]));
        }

        #[test]
        fn the_limit_caps_the_results() {
            let rows = vec![row("a", "Kiriha one"), row("b", "Kiriha two")];
            let (config, handle, _) = fixture(vec![
                json!({"searchScope":"all-containers","searchedContainers":["memories"],"spaceDiscoveryComplete":true,"results":rows}),
            ]);
            let result = search_index(&config, &json!({"query":"Kiriha","limit":1})).unwrap();
            handle.join().unwrap();
            assert_eq!(result["total"], 1);
        }

        #[test]
        fn an_invalid_global_response_is_an_error() {
            let (config, handle, _) = fixture(vec![json!({"searchScope":"all-containers","results":[]})]);
            let error = search_index(&config, &json!({"query":"Kiriha"})).unwrap_err();
            handle.join().unwrap();
            assert_eq!(error.to_string(), "Invalid global memory search response");
        }
    }

    mod request {
        use super::*;

        fn state_config(config: &mut Config) -> std::path::PathBuf {
            let dir = std::env::temp_dir().join(format!("remnifold-search-request-{}", uuid::Uuid::new_v4()));
            config.roots.state = dir.clone();
            dir
        }
        fn deadline() -> Value {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_millis() as u64;
            json!({"deadlineEpochMs": now + 9000})
        }

        #[test]
        fn a_call_without_a_deadline_sends_once_and_returns_the_error() {
            let (config, handle, requests) = fixture(vec![json!({"__status":503,"error":"busy"})]);
            let result = request(&config, "/v3/x", None, &json!({}));
            handle.join().unwrap();
            assert!(result.is_err());
            assert_eq!(requests.lock().unwrap().len(), 1);
        }

        #[test]
        fn the_method_follows_the_body() {
            let (config, handle, requests) = fixture(vec![json!({"ok":true})]);
            request(&config, "/v3/x", Some(&json!({"a":1})), &json!({})).unwrap();
            handle.join().unwrap();
            assert_eq!(requests.lock().unwrap()[0]["body"], json!({"a":1}));
        }

        #[test]
        fn a_call_with_a_deadline_returns_the_response() {
            let (mut config, handle, _) = fixture(vec![json!({"ok":true})]);
            let dir = state_config(&mut config);
            let result = request(&config, "/v3/x", None, &deadline()).unwrap();
            handle.join().unwrap();
            discard(&dir);
            assert_eq!(result, json!({"ok":true}));
        }

        #[test]
        fn a_temporary_error_is_retried_within_the_deadline() {
            let (mut config, handle, requests) =
                fixture(vec![json!({"__status":503,"error":"busy"}), json!({"ok":true})]);
            let dir = state_config(&mut config);
            let result = request(&config, "/v3/x", None, &deadline()).unwrap();
            handle.join().unwrap();
            discard(&dir);
            assert_eq!(result, json!({"ok":true}));
            assert_eq!(requests.lock().unwrap().len(), 2);
        }

        #[test]
        fn a_permanent_error_is_not_retried() {
            let (mut config, handle, requests) = fixture(vec![json!({"__status":400,"error":"bad"})]);
            let dir = state_config(&mut config);
            let result = request(&config, "/v3/x", None, &deadline());
            handle.join().unwrap();
            discard(&dir);
            assert!(result.is_err());
            assert_eq!(requests.lock().unwrap().len(), 1);
        }

        #[test]
        fn an_expired_deadline_fails_before_sending() {
            let result = request(&offline_config(), "/v3/x", None, &json!({"deadlineEpochMs":1}));
            assert_eq!(result.unwrap_err().to_string(), "Memory request deadline exceeded");
        }
    }
}
