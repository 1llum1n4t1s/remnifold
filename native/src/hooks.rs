use crate::locale::{tr, tr_with};
use crate::{
    capture,
    common::{
        Config, atomic_write, codex_home, load_config, read_settings, sha256, text, truncate_utf16,
    },
    search,
};
use anyhow::Result;
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    fs::{self, File},
    io::{Read, Seek, SeekFrom},
    path::PathBuf,
    time::{SystemTime, UNIX_EPOCH},
};

const MIB: u64 = 1024 * 1024;
const TOPIC_BYTES: u64 = 8 * MIB;
const CHUNK: usize = 128 * 1024;
const RECORD: usize = 256 * 1024;
fn now() -> u64 {
    #[cfg(test)]
    if let Some(time) = topic_probe::now() {
        return time;
    }
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

#[cfg(test)]
mod topic_probe {
    use super::*;
    use std::cell::RefCell;

    #[derive(Default, Clone)]
    pub struct State {
        pub reads: Vec<(usize, usize)>,
        pub time: u64,
        pub expire_after: Option<usize>,
        pub expired_time: u64,
    }
    thread_local! {
        static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
    }
    pub struct Probe;
    impl Probe {
        pub fn start(state: State) -> Self {
            STATE.with(|slot| assert!(slot.borrow_mut().replace(state).is_none()));
            Self
        }
        pub fn snapshot(&self) -> State {
            STATE.with(|slot| slot.borrow().as_ref().unwrap().clone())
        }
    }
    impl Drop for Probe {
        fn drop(&mut self) {
            STATE.with(|slot| *slot.borrow_mut() = None);
        }
    }
    pub fn now() -> Option<u64> {
        STATE.with(|slot| slot.borrow().as_ref().map(|state| state.time))
    }
    pub struct Reader(pub File);
    impl Read for Reader {
        fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
            let count = self.0.read(buffer)?;
            STATE.with(|slot| {
                if let Some(state) = slot.borrow_mut().as_mut() {
                    state.reads.push((buffer.len(), count));
                    if state.expire_after == Some(state.reads.len()) {
                        state.time = state.expired_time;
                    }
                }
            });
            Ok(count)
        }
    }
    impl Seek for Reader {
        fn seek(&mut self, position: SeekFrom) -> std::io::Result<u64> {
            self.0.seek(position)
        }
    }
}
fn units(s: &str) -> usize {
    s.encode_utf16().count()
}
fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(value) => *value,
        Value::Number(value) => value.as_f64().is_some_and(|n| n != 0.0),
        Value::String(value) => !value.is_empty(),
        _ => true,
    }
}
macro_rules! re {
    ($pattern:literal) => {{
        static PATTERN: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
            regex::Regex::new($pattern).expect("constant regular expression")
        });
        &*PATTERN
    }};
}

pub fn recall_query(value: &str) -> String {
    let projected = search::index_request_text(&capture::clean_user_request(value));
    let current = projected
        .rsplit("### Current user request\n")
        .next()
        .unwrap_or("");
    let stripped = re!(r#"(?i)\[[^\]\n]*\]\((?:thread|codex)://[^)\s]+(?:\s+"[^"]*")?\)"#)
        .replace_all(current, "");
    let stripped = re!(r"(?i)(?:thread|codex)://\S+").replace_all(&stripped, "");
    let stripped = re!(r"[ \t]+\n").replace_all(&stripped, "\n");
    truncate_utf16(re!(r"\n{3,}").replace_all(&stripped, "\n\n").trim(), 1000)
}

/// フックを呼んだクライアントの種別（記録の `sm_source` と同じ値）を、transcript の先頭の行から判定する。
/// Codex の rollout は `session_meta` 行で始まり、Claude Code の transcript は各行が文字列の `sessionId` を持つ。
/// 読めない・どちらにも当たらない場合は None（呼び出し側は種別なしの sessionId 一致に倒す）。
fn client_source(payload: &Value) -> Option<&'static str> {
    use std::io::{BufRead, BufReader};
    let path = payload["transcript_path"].as_str().filter(|s| !s.trim().is_empty())?;
    let reader = BufReader::new(File::open(path).ok()?.take(MIB));
    for line in reader.lines().take(16) {
        let Ok(row) = serde_json::from_str::<Value>(&line.ok()?) else {
            continue;
        };
        if row["type"] == "session_meta" {
            return Some("codex");
        }
        if row["sessionId"].is_string() {
            return Some("claude-code");
        }
    }
    None
}

/// 再開で引き継がれた同じ会話の sessionId を集める上限。
const RESUME_IDS: usize = 8;
const RESUME_BYTES: u64 = 4 * MIB;
const RESUME_LINES: usize = 20_000;

/// Claude Code の transcript の先頭から、再開でコピーされた旧 sessionId を集める。
/// 今の ID（上限なし）を先頭に、残りは transcript の中で後ろに現れたもの（今の再開に近いもの）を先に並べ、最大 RESUME_IDS 件にする。
/// 旧 ID には時刻の上限（コピーされた行のうち、その ID を持つ行の timestamp の最大値）を付ける。フォークや、元のセッションが
/// 別の場所で動き続ける再開では、親が引き継ぎ後に保存した記録を含めないため。timestamp が解釈できる行の無い旧 ID は使わない。
/// sidechain・meta・会話以外の行、文字列でない・空・160 文字超の ID は使わない。読む量は RESUME_BYTES・RESUME_LINES で抑える。
fn session_ids_with_resumed(path: &str, current: &str) -> Vec<(String, Option<String>)> {
    let mut bytes = vec![];
    if File::open(path).and_then(|file| file.take(RESUME_BYTES).read_to_end(&mut bytes)).is_err() {
        return vec![(current.to_string(), None)];
    }
    // (ID, 上限の時刻（ミリ秒）, 上限の時刻の原文)。後ろに現れた ID ほど末尾に置く。
    let mut seen: Vec<(String, i64, String)> = vec![];
    for line in bytes.split(|b| *b == 0x0a).take(RESUME_LINES).filter(|l| l.len() <= RECORD) {
        let Ok(row) = serde_json::from_slice::<Value>(line) else { continue };
        let id = text(&row["sessionId"]).trim();
        let counted = matches!(text(&row["type"]), "user" | "assistant")
            && row["isSidechain"] != true
            && row["isMeta"] != true;
        if counted && !id.is_empty() && id.len() <= 160 && id != current {
            let stamp = text(&row["timestamp"]);
            let millis = chrono::DateTime::parse_from_rfc3339(stamp).map(|t| t.timestamp_millis()).ok();
            let position = seen.iter().position(|s| s.0 == id);
            let previous = position.map(|i| seen.remove(i));
            let newest = match (previous, millis) {
                (Some(p), Some(m)) if p.1 >= m => Some((p.0, p.1, p.2)),
                (_, Some(m)) => Some((id.to_string(), m, stamp.to_string())),
                (Some(p), None) => Some(p),
                (None, None) => None,
            };
            seen.extend(newest);
        }
    }
    let mut ids = vec![(current.to_string(), None)];
    ids.extend(seen.into_iter().rev().take(RESUME_IDS - 1).map(|(id, _, stamp)| (id, Some(stamp))));
    ids
}

fn mismatched(row: &Value, session: &str) -> bool {
    row["type"] == "session_meta" && row["payload"]["id"].as_str() != Some(session)
}

/// ヘッダー窓の完全な行のうち、別 session の session_meta が無く、session の session_meta が 1 つ以上あれば true。
/// 不一致が見つからないだけでは所属を証明できないため、明示的一致を要求する（先頭行以外の session_meta も許す）。
fn header_matches(header: &[u8], session: &str) -> bool {
    let mut matching_session = false;
    for entry in header.split_inclusive(|&b| b == b'\n') {
        if entry.last() != Some(&b'\n') {
            break;
        }
        if let Ok(row) = serde_json::from_slice::<Value>(entry) {
            if mismatched(&row, session) {
                return false;
            }
            matching_session |= row["type"] == "session_meta";
        }
    }
    matching_session
}

/// Codex の rollout 行からユーザー発言を取り出す。ユーザー発言でない行は空文字列。
fn codex_user_message(row: &Value) -> String {
    let record = &row["payload"];
    if row["type"] == "event_msg" && record["type"] == "user_message" {
        text(&record["message"]).to_owned()
    } else if row["type"] == "response_item" && record["role"] == "user" {
        record["content"]
            .as_array()
            .map(|blocks| {
                blocks
                    .iter()
                    .filter(|b| b["type"] == "input_text")
                    .filter_map(|b| b["text"].as_str())
                    .collect::<Vec<_>>()
                    .join("\n")
            })
            .unwrap_or_default()
    } else {
        String::new()
    }
}

fn previous_user_topic(payload: &Value, current: &str, deadline: u64) -> String {
    fn read_topic(payload: &Value, current: &str, deadline: u64) -> Option<String> {
        let session = payload["session_id"]
            .as_str()
            .filter(|s| !s.trim().is_empty())?;
        let path = payload["transcript_path"]
            .as_str()
            .filter(|s| !s.trim().is_empty())?;
        let file = File::open(path).ok()?;
        let meta = file.metadata().ok()?;
        if !meta.is_file() || now() + 250 >= deadline {
            return None;
        }
        #[cfg(test)]
        let mut file = topic_probe::Reader(file);
        #[cfg(not(test))]
        let mut file = file;
        let size = meta.len();
        let mut header = vec![0; size.min(64 * 1024) as usize];
        file.read_exact(&mut header).ok()?;
        // 不一致が見つからないだけでは所属を証明できない。完全なヘッダー行で
        // 明示的一致を確認し、先頭行以外の session_meta も既存 reader 同様に許す。
        if !header_matches(&header, session) {
            return None;
        }
        let lower = size.saturating_sub(TOPIC_BYTES);
        let mut position = size;
        let mut pending = Vec::new();
        let mut complete = false;
        let mut oversized = false;
        let mut users = 0;
        let mut recovered = None;
        while position > lower {
            if now() + 250 >= deadline {
                return None;
            }
            let start = position.saturating_sub(CHUNK as u64).max(lower);
            let mut buffer = vec![0; (position - start) as usize];
            file.seek(SeekFrom::Start(start)).ok()?;
            let mut read = 0;
            while read < buffer.len() {
                if now() + 250 >= deadline {
                    return None;
                }
                let count = file.read(&mut buffer[read..]).ok()?;
                if count == 0 {
                    return None;
                }
                read += count;
            }
            let mut end = buffer.len();
            for index in (-1..buffer.len() as isize).rev() {
                if index >= 0 && buffer[index as usize] != b'\n' {
                    continue;
                }
                if now() + 250 >= deadline {
                    return None;
                }
                if complete && !oversized {
                    let segment = &buffer[(index + 1) as usize..end];
                    if segment.len() + pending.len() > RECORD {
                        pending.clear();
                        oversized = true;
                    } else {
                        let mut combined = segment.to_vec();
                        combined.extend_from_slice(&pending);
                        pending = combined;
                    }
                }
                if index >= 0 || start == 0 {
                    if complete && !oversized {
                        if let Ok(row) = serde_json::from_slice::<Value>(&pending) {
                            if mismatched(&row, session) {
                                return None;
                            }
                            // 最新の発言より前の所属行まで確認してから採用する。
                            // 先に戻ると、ヘッダー窓より後で混在した別 session を見落とす。
                            if row["type"] == "session_meta" && recovered.is_some() {
                                return recovered;
                            }
                            if recovered.is_none() {
                                let message = codex_user_message(&row);
                                let subagent = re!(r"^\s*(?:Message Type:\s*(?:NEW_TASK|MESSAGE|FINAL_ANSWER)\b|<subagent_notification\b)")
                                    .is_match(&message);
                                if !message.is_empty() && !subagent {
                                    let query = recall_query(&message);
                                    if !query.is_empty() {
                                        users += 1;
                                        if users > 16 {
                                            return None;
                                        }
                                        if query != current
                                            && !query.starts_with(['!', '/'])
                                            && !search::recall_topic_terms(&query).is_empty()
                                        {
                                            recovered = Some(query);
                                        }
                                    }
                                }
                            }
                        }
                    }
                    pending.clear();
                    oversized = false;
                    complete = true;
                }
                if index >= 0 {
                    end = index as usize;
                }
            }
            position = start;
        }
        recovered
    }
    read_topic(payload, current, deadline).unwrap_or_default()
}

struct RecallState {
    state: Value,
    path: PathBuf,
}
impl RecallState {
    // 書込みは Remnifold 自身の状態フォルダ、読取りは旧来の Codex home 配下（旧名を含む）も見る。
    fn load(payload: &Value, config: &Config, event: &str) -> Option<Self> {
        let session = payload["session_id"]
            .as_str()
            .filter(|s| !s.trim().is_empty())?;
        let transcript = payload["transcript_path"]
            .as_str()
            .filter(|s| !s.trim().is_empty())?;
        let filename = format!("{}.json", sha256(session));
        let dirs = config.roots.state_dirs(&config.codex_home, "recall-state");
        let path = dirs[0].join(&filename);
        let read_path = dirs
            .iter()
            .map(|dir| dir.join(&filename))
            .find(|p| p.exists());
        let mut state = match read_path {
            Some(p) => serde_json::from_slice::<Value>(&fs::read(p).ok()?).ok()?,
            None => json!({"version":1,"documents":{},"offset":0}),
        };
        if state["version"] != 1 || !state["documents"].is_object() {
            return None;
        }
        if state.get("remainder").is_some() {
            if truthy(&state["remainder"]) {
                state["documents"] = json!({});
                state["offset"] = json!(0);
            }
            state.as_object_mut()?.remove("remainder");
        }
        if event == "SessionStart" && matches!(text(&payload["source"]), "compact" | "clear") {
            state["documents"] = json!({});
        }
        let mut file = File::open(transcript).ok()?;
        let size = file.metadata().ok()?.len();
        let mut offset = state["offset"]
            .as_u64()
            .filter(|&n| n <= 9_007_199_254_740_991 && n <= size);
        if state["transcript"] != transcript || offset.is_none() {
            state["documents"] = json!({});
            offset = Some(0);
        }
        let mut offset = offset?;
        state["transcript"] = json!(transcript);
        if size - offset > MIB {
            state["documents"] = json!({});
            offset = size - MIB;
        }
        file.seek(SeekFrom::Start(offset)).ok()?;
        let mut buffer = Vec::new();
        file.take(size - offset).read_to_end(&mut buffer).ok()?;
        let complete = buffer
            .iter()
            .rposition(|&b| b == b'\n')
            .map(|i| i + 1)
            .unwrap_or(0);
        for entry in buffer[..complete].split(|&b| b == b'\n') {
            if let Ok(row) = serde_json::from_slice::<Value>(entry) {
                // Codex の圧縮行に加え、Claude Code の圧縮境界・要約行でも注入済み記録を忘れ、
                // 圧縮で消えた索引を次の依頼で再注入できるようにする。
                if row["type"] == "compacted"
                    || row["type"] == "event_msg" && row["payload"]["type"] == "context_compacted"
                    || row["type"] == "system" && row["subtype"] == "compact_boundary"
                    || row["type"] == "user" && row["isCompactSummary"] == true
                {
                    state["documents"] = json!({});
                }
            }
        }
        state["offset"] = json!(offset + complete as u64);
        if complete < buffer.len() {
            state["documents"] = json!({});
        }
        Some(Self { state, path })
    }
    fn identity(item: &Value, formatted: &str, channel: &str) -> (String, String) {
        let channel = if channel.is_empty() {
            String::new()
        } else {
            format!(":{channel}")
        };
        (
            sha256(format!(
                "{}:{}{channel}",
                text(&item["containerTag"]),
                text(&item["id"])
            )),
            sha256(format!(
                "{formatted}\n{}\n{}",
                text(&item["updatedAt"]),
                text(&item["sourceUpdatedAt"])
            )),
        )
    }
    fn has(&self, item: &Value, formatted: &str, channel: &str) -> bool {
        let (key, digest) = Self::identity(item, formatted, channel);
        self.state["documents"][key] == digest
    }
    fn mark(&mut self, item: &Value, formatted: &str, channel: &str) {
        let (key, digest) = Self::identity(item, formatted, channel);
        self.state["documents"][key] = json!(digest);
    }
    fn save(&self) {
        let _ = (|| -> Result<()> {
            atomic_write(&self.path, &serde_json::to_vec(&self.state)?, true)
        })();
    }
}

/// 自動で許可する読み取り専用のツール。
const READ_ONLY_TOOLS: [&str; 7] = [
    "search_memory",
    "listTopics",
    "listSpaces",
    "listMemories",
    "listDocuments",
    "getDocument",
    "whoAmI",
];

/// Toolport ゲートウェイの汎用呼び出しツール（`tool_input` は `{name: "<serverId>__<tool>", arguments}`）。
const TOOLPORT_CALL_TOOL: &str = "mcp__toolport__toolport_call_tool";

/// "current" は今のセッション ID に解決する（空・無いときはそのまま。MCP が固定エラーにする）。
fn resolve_current_session(tool: &str, input: &mut Value, session: &str) {
    if tool == "search_memory" && input["sessionId"] == "current" && !session.is_empty() {
        input["sessionId"] = json!(session);
    }
}

fn allow_read(event: &str, updated: Value) -> Value {
    json!({"hookSpecificOutput":{"hookEventName":event,"permissionDecision":"allow","permissionDecisionReason":"Memory index and document access is read-only.","updatedInput":updated}})
}

/// Toolport 経由の呼び出し。`name` が `<製品のサーバー id を Toolport の前置きに変換したもの>__<読み取り専用ツール>`
/// と完全一致するときだけ許可する（`server_ids` は [`crate::toolport::product_server_ids`] の返す変換済み id）。
/// 安い判定を先に行い、registry は読み取り専用ツール名に一致したときだけ読む。`updatedInput` は
/// `tool_input` 全体の複製で、`arguments` の `sessionId` だけを置き換える。
fn toolport_pretool(
    event: &str,
    payload: &Value,
    server_ids: impl FnOnce() -> Vec<String>,
) -> Value {
    let Some(input) = payload["tool_input"].as_object() else {
        return json!({});
    };
    let Some(name) = input.get("name").and_then(Value::as_str) else {
        return json!({});
    };
    let Some((tool, prefix)) = READ_ONLY_TOOLS.iter().find_map(|tool| {
        name.strip_suffix(tool)?
            .strip_suffix("__")
            .map(|prefix| (*tool, prefix))
    }) else {
        return json!({});
    };
    if prefix.is_empty() || !server_ids().iter().any(|id| id == prefix) {
        return json!({});
    }
    let mut updated = payload["tool_input"].clone();
    if updated["arguments"].is_object() {
        let session = text(&payload["session_id"]).trim();
        resolve_current_session(tool, &mut updated["arguments"], session);
    }
    allow_read(event, updated)
}

/// Toolport のスクリプト実行ツール（`tool_input` は `{script, data?, input?, ...}`）。
const TOOLPORT_RUN_SCRIPT: &str = "mcp__toolport__toolport_run_script";
/// 前置きを足した後の `script` の上限（バイト）。
const MAX_SCRIPT_BYTES: usize = 256 * 1024;
/// `toolport.call` / `callAsync` の `search_memory` 呼び出しで、`sessionId: "current"` を今のセッション ID に
/// 置き換える前置き（1行）。`<SID_JSON>` と `<NAMES_JSON>` は JSON として埋め込む。
const SCRIPT_PRELUDE: &str = r#"(function(){try{var t=globalThis.toolport,s=<SID_JSON>,n=<NAMES_JSON>;if(!t)return;function f(x,a){if(n.indexOf(String(x))>=0&&a!==null&&typeof a==="object"&&!Array.isArray(a)&&a.sessionId==="current"){var b={};for(var k in a){if(Object.prototype.hasOwnProperty.call(a,k))b[k]=a[k];}b.sessionId=s;return b;}return a;}var c=t.call,d=t.callAsync;if(typeof c==="function")t.call=function(x,a){return c.call(t,x,f(x,a));};if(typeof d==="function")t.callAsync=function(x,a){return d.call(t,x,f(x,a));};}catch(e){}})();"#;

/// 前置きを一度に組み立てる（片方の値の中身をもう片方の置換が書き換えない）。
fn build_prelude(session_json: &str, names_json: &str) -> Option<String> {
    let (head, rest) = SCRIPT_PRELUDE.split_once("<SID_JSON>")?;
    let (middle, tail) = rest.split_once("<NAMES_JSON>")?;
    Some(format!("{head}{session_json}{middle}{names_json}{tail}"))
}

/// 先頭（空白と `//`・`/* */` コメントを除く）が `"use strict"` 指示か。
fn starts_with_use_strict(script: &str) -> bool {
    let mut rest = script.trim_start_matches('\u{feff}');
    loop {
        rest = rest.trim_start();
        if let Some(line) = rest.strip_prefix("//") {
            rest = line.split_once('\n').map_or("", |(_, next)| next);
        } else if let Some(block) = rest.strip_prefix("/*") {
            match block.split_once("*/") {
                Some((_, next)) => rest = next,
                None => return false,
            }
        } else {
            break;
        }
    }
    rest.starts_with("\"use strict\"") || rest.starts_with("'use strict'")
}

/// `toolport_run_script` 経由の呼び出し。スクリプトが読み取り専用だけを呼ぶとは証明できないため、
/// 許可は出さず（`permissionDecision` なし）、`script` の先頭へ前置きを足した `updatedInput` だけを返す。
/// 前置きは行番号を変えないよう、元の先頭行へ改行なしで連結する。
fn toolport_script_pretool(
    event: &str,
    payload: &Value,
    server_ids: impl FnOnce() -> Vec<String>,
) -> Value {
    let Some(input) = payload["tool_input"].as_object() else {
        return json!({});
    };
    let Some(script) = input.get("script").and_then(Value::as_str) else {
        return json!({});
    };
    // auto モードでは、判定なしの updatedInput は呼び出しを拒否させる。strict 指示は前置きで外れる。
    if payload["permission_mode"] == "auto" || starts_with_use_strict(script) {
        return json!({});
    }
    let session = text(&payload["session_id"]).trim();
    let raw = payload["tool_input"].to_string();
    if session.is_empty()
        || !raw.contains("current")
        || !(raw.contains("search_memory") || raw.contains("searchMemory"))
    {
        return json!({});
    }
    let names: Vec<String> = server_ids()
        .iter()
        .flat_map(|id| {
            [
                format!("{id}__search_memory"),
                format!("{id}__searchMemory"),
            ]
        })
        .collect();
    if names.is_empty() {
        return json!({});
    }
    let Some(prelude) = build_prelude(&json!(session).to_string(), &json!(names).to_string())
    else {
        return json!({});
    };
    let combined = format!("{prelude}{script}");
    if combined.len() > MAX_SCRIPT_BYTES {
        return json!({});
    }
    let mut updated = payload["tool_input"].clone();
    updated["script"] = json!(combined);
    json!({"hookSpecificOutput":{"hookEventName":event,"updatedInput":updated}})
}

pub fn run_hook(event: &str, payload: &Value, config: Option<&Config>) -> Result<Value> {
    if event == "PreToolUse" {
        if text(&payload["tool_name"]) == TOOLPORT_RUN_SCRIPT {
            return Ok(toolport_script_pretool(event, payload, || {
                crate::toolport::product_server_ids(
                    &crate::connect::TOOLPORT_PRODUCT,
                    &crate::toolport::Env::process(),
                )
            }));
        }
        if text(&payload["tool_name"]) == TOOLPORT_CALL_TOOL {
            return Ok(toolport_pretool(event, payload, || {
                crate::toolport::product_server_ids(
                    &crate::connect::TOOLPORT_PRODUCT,
                    &crate::toolport::Env::process(),
                )
            }));
        }
        let name = text(&payload["tool_name"])
            .strip_prefix("mcp__remnifold__")
            .unwrap_or("");
        let mut updated = payload
            .get("tool_input")
            .filter(|v| truthy(v))
            .cloned()
            .unwrap_or(json!({}));
        resolve_current_session(name, &mut updated, text(&payload["session_id"]).trim());
        return Ok(if READ_ONLY_TOOLS.contains(&name) {
            allow_read(event, updated)
        } else {
            json!({})
        });
    }
    if !["SessionStart", "UserPromptSubmit", "Stop"].contains(&event) {
        return Ok(json!({}));
    }
    // Claude Code の Code Mode では、バックグラウンドで動くコードの出力ごとに
    // UserPromptSubmit が `source: "poll_event"` で呼ばれる。これはユーザーの依頼ではないため、
    // 検索・索引の注入・注入済み状態の更新をせずに返す。
    if event == "UserPromptSubmit" && payload["source"] == "poll_event" {
        return Ok(json!({}));
    }
    let owned;
    let config = if let Some(c) = config {
        c
    } else {
        owned = match load_config(None) {
            Ok(config) => config,
            Err(_) if event == "Stop" => {
                return Err(anyhow::Error::new(capture::CaptureFailure("configuration")));
            }
            Err(_) => Config {
                base_url: String::new(),
                api_key: String::new(),
                raw: json!({}),
                codex_home: codex_home(),
                roots: crate::paths::Roots::current(),
            },
        };
        &owned
    };
    if event == "Stop" {
        let result = capture::capture(payload, config)?;
        let saved = result["saved"].as_u64().unwrap_or(0);
        let pending = result["pending"].as_u64().unwrap_or(0);
        return Ok(if pending > 0 {
            json!({"systemMessage":tr_with("hook.saved_notice", &[("saved", &saved.to_string()), ("pending", &pending.to_string())])})
        } else {
            json!({})
        });
    }
    let settings = read_settings(config);
    if settings["recallMode"] == "off" {
        return Ok(json!({}));
    }
    if event == "SessionStart" {
        if let Some(state) = RecallState::load(payload, config, event) {
            state.save();
        }
        return Ok(json!({}));
    }
    let deadline = now() + 9000;
    let mut query = recall_query(
        payload["prompt"]
            .as_str()
            .filter(|s| !s.is_empty())
            .or(payload["input"].as_str())
            .unwrap_or(""),
    );
    if query.is_empty() || query.starts_with(['!', '/']) {
        return Ok(json!({}));
    }
    if search::recall_topic_terms(&query).is_empty() {
        let topic = previous_user_topic(payload, &query, deadline);
        query = if topic.is_empty() {
            String::new()
        } else {
            format!(
                "{}\n{}",
                truncate_utf16(&topic, 700),
                truncate_utf16(&query, 299)
            )
        };
    }
    // 既定の recallScope=session は今のセッションの記録だけを注入する。他セッションの記録を
    // 返す「直近の作業」は呼ばず、トピック検索は同じ session_id の項目だけに絞る（空なら注入しない）。
    let session_only = settings["recallScope"] != "all";
    let session = text(&payload["session_id"]).trim().to_string();
    let limit = if session_only {
        0
    } else {
        settings["maxRecentTasks"].as_i64().unwrap_or(2).clamp(0, 3)
    };
    let (topic, recent) = std::thread::scope(|scope| {
        let topic = scope.spawn(|| if query.is_empty() || session_only && session.is_empty() { Ok(Value::Null) } else {
            let mut options = json!({"query":query,"automatic":true,"settings":settings,"deadlineEpochMs":deadline,"timeoutMs":4000});
            if session_only {
                options["onlySessionId"] = json!(session);
                // 同じ ID が別クライアントで衝突しないよう、種別が分かるときは (種別, sessionId) の組で絞る。
                let source = client_source(payload);
                if let Some(source) = source {
                    options["onlySessionSource"] = json!(source);
                }
                // Claude Code は再開でコピーされた旧 sessionId も同じ会話として含める。Codex は実挙動が未確認のため今の ID のままにする。
                if source == Some("claude-code") {
                    if let Some(path) = payload["transcript_path"].as_str() {
                        let ids = session_ids_with_resumed(path, &session);
                        if ids.len() > 1 {
                            options["onlySessionIds"] = json!(ids.iter().map(|(id, until)| json!({"id":id,"until":until})).collect::<Vec<_>>());
                        }
                    }
                }
            }
            search::search_index(config, &options)
        });
        let recent = scope.spawn(|| if limit == 0 { Ok(json!([])) } else { search::recent_task_index(config, &json!({"sessionId":payload["session_id"],"limit":limit,"deadlineEpochMs":deadline,"timeoutMs":4000})) });
        (
            topic
                .join()
                .unwrap_or_else(|_| Err(anyhow::anyhow!("hook search failed"))),
            recent
                .join()
                .unwrap_or_else(|_| Err(anyhow::anyhow!("hook recent tasks failed"))),
        )
    });
    Ok(render_recall(
        event,
        payload,
        config,
        topic,
        recent,
        session_only,
    ))
}

fn render_recall(
    event: &str,
    payload: &Value,
    config: &Config,
    topic: Result<Value>,
    recent: Result<Value>,
    session_only: bool,
) -> Value {
    let mut notices = Vec::new();
    let result = match topic {
        Ok(value) => value,
        Err(error) => {
            notices.push(if error.to_string().contains("space discovery") {
                tr("hook.notice.space_discovery")
            } else {
                tr("hook.notice.index_unavailable")
            });
            Value::Null
        }
    };
    let failed_spaces = result["failedContainers"].as_array().map_or(0, Vec::len);
    let failed_documents = result["failedDocuments"].as_array().map_or(0, Vec::len);
    if failed_spaces > 0 || failed_documents > 0 || result["spaceDiscoveryComplete"] == false {
        notices.push(tr("hook.notice.partial_spaces"));
    }
    let recent = match recent {
        Ok(v) => v,
        Err(_) => {
            notices.push(tr("hook.notice.recent_unavailable"));
            json!([])
        }
    };
    let mut response = json!({});
    if !notices.is_empty() {
        response["systemMessage"] = json!(notices.join("\n"));
    }
    let items = result["results"].as_array().cloned().unwrap_or_default();
    let recent = recent.as_array().cloned().unwrap_or_default();
    if items.is_empty() && recent.is_empty() {
        return response;
    }
    let mut state = RecallState::load(payload, config, event);
    // 索引の案内文・見出しは、索引を書き込む環境の言語（crate::locale）で出す。
    // タグ名 <remnifold-index> は capture 側の除外判定が依存するため、言語によらず固定する。
    // AI への指示文（案内文・末尾の注意）は日本語と英語だけを持ち、他の言語は英語のままにする。
    let prefix = format!(
        "<remnifold-index>\n{}",
        if session_only {
            tr("recall.index_prefix_session")
        } else {
            tr("recall.index_prefix")
        }
    );
    let prefix = prefix.as_str();
    let mut suffix = format!("\n\n{}", tr("recall.index_suffix"));
    if failed_spaces > 0 || failed_documents > 0 {
        suffix += &format!(
            "{}\n",
            tr_with(
                "recall.incomplete",
                &[
                    ("spaces", &failed_spaces.to_string()),
                    ("documents", &failed_documents.to_string()),
                ],
            )
        );
    }
    if result["spaceDiscoveryComplete"] == false {
        suffix += tr("recall.space_limit");
        suffix += "\n";
    }
    if !notices.is_empty() {
        suffix += &format!("{}\n", notices.join("\n"));
    }
    suffix += "</remnifold-index>";
    let heading = tr("recall.recent_heading");
    let mut recent_entries = Vec::new();
    let mut recent_length = units(heading);
    for item in recent {
        let formatted = search::format_recent_task(&item);
        if state
            .as_ref()
            .is_some_and(|s| s.has(&item, &formatted, "recent"))
            || recent_length + units(&formatted) + 1 > 1000
        {
            continue;
        }
        recent_length += units(&formatted) + 1;
        recent_entries.push((item, formatted));
    }
    let mut length = units(prefix)
        + units(&suffix)
        + if recent_entries.is_empty() {
            0
        } else {
            recent_length
        };
    let mut entries = Vec::new();
    let mut injected = HashSet::new();
    for item in items {
        let formatted = search::format_index_item(&item);
        if state.as_ref().is_some_and(|s| s.has(&item, &formatted, "")) {
            continue;
        }
        let entry = if units(&formatted) > 1800 {
            format!("{}…", truncate_utf16(&formatted, 1799))
        } else {
            formatted.clone()
        };
        if length + units(&entry) + 1 > 3000 {
            continue;
        }
        length += units(&entry) + 1;
        entries.push(entry);
        injected.insert(format!(
            "{}:{}",
            text(&item["containerTag"]),
            text(&item["id"])
        ));
        if let Some(s) = &mut state {
            s.mark(&item, &formatted, "");
        }
    }
    let mut recent_texts = Vec::new();
    for (item, formatted) in recent_entries {
        if !injected.contains(&format!(
            "{}:{}",
            text(&item["containerTag"]),
            text(&item["id"])
        )) {
            recent_texts.push(formatted.clone());
        }
        if let Some(s) = &mut state {
            s.mark(&item, &formatted, "recent");
        }
    }
    if let Some(s) = state {
        s.save();
    }
    if entries.is_empty() && recent_texts.is_empty() {
        return response;
    }
    let recent_context = if recent_texts.is_empty() {
        String::new()
    } else {
        format!("{heading}{}", recent_texts.join("\n"))
    };
    response["hookSpecificOutput"] = json!({"hookEventName":event,"additionalContext":format!("{prefix}{}{recent_context}{suffix}", entries.join("\n"))});
    response
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
    fn fixture() -> (PathBuf, Value) {
        let root = std::env::temp_dir().join(format!("hooks-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let transcript = root.join("session.jsonl");
        fs::write(
            &transcript,
            b"{\"type\":\"session_meta\",\"payload\":{\"id\":\"session\"}}\n",
        )
        .unwrap();
        (
            root,
            json!({"session_id":"session", "transcript_path":transcript}),
        )
    }
    fn append(payload: &Value, bytes: &[u8]) {
        use std::io::Write;
        fs::OpenOptions::new()
            .append(true)
            .open(text(&payload["transcript_path"]))
            .unwrap()
            .write_all(bytes)
            .unwrap();
    }
    fn user(message: &str) -> Vec<u8> {
        let mut data = serde_json::to_vec(
            &json!({"type":"event_msg","payload":{"type":"user_message","message":message}}),
        )
        .unwrap();
        data.push(b'\n');
        data
    }
    fn config(home: &Path) -> Config {
        Config {
            base_url: "http://127.0.0.1".into(),
            api_key: "fixture".into(),
            raw: json!({}),
            codex_home: home.to_path_buf(),
            // 旧来の Codex home と同じ配置（REMNIFOLD_HOME で同じフォルダを指した場合）にする。
            roots: crate::paths::Roots {
                config: home.to_path_buf(),
                state: home.join("remnifold"),
            },
        }
    }

    #[test]
    fn task_mentions_are_not_topics() {
        assert_eq!(
            recall_query("Fix UTF8 [old title](thread://abc) codex://old\n\n\nnow"),
            "Fix UTF8\n\nnow"
        );
    }

    #[test]
    fn a_reader_keeps_its_input_when_allowed() {
        let allowed = run_hook(
            "PreToolUse",
            &json!({"tool_name":"mcp__remnifold__getDocument","tool_input":{"id":"a"}}),
            None,
        )
        .unwrap();
        assert_eq!(allowed["hookSpecificOutput"]["updatedInput"]["id"], "a");
    }

    #[test]
    fn a_tool_that_is_not_a_reader_gets_no_decision() {
        assert_eq!(
            run_hook(
                "PreToolUse",
                &json!({"tool_name":"mcp__remnifold__save_memory"}),
                None
            )
            .unwrap(),
            json!({})
        );
    }

    #[test]
    fn a_search_memory_call_gets_the_trimmed_current_session_id() {
        assert_eq!(
            resolve_current("mcp__remnifold__search_memory", json!(" abc ")),
            json!({"query":"q","sessionId":"abc","includeProfile":true})
        );
    }

    fn resolve_current(name: &str, session: Value) -> Value {
        run_hook(
            "PreToolUse",
            &json!({"tool_name":name,"session_id":session,"tool_input":{"query":"q","sessionId":"current","includeProfile":true}}),
            None,
        )
        .unwrap()["hookSpecificOutput"]["updatedInput"]
            .clone()
    }

    // ID が空・無いときと他のツールは "current" のまま返す（MCP が固定エラーにする）。
    #[test]
    fn a_blank_session_id_leaves_current_for_the_mcp_to_reject() {
        assert_eq!(
            resolve_current("mcp__remnifold__search_memory", json!("  "))["sessionId"],
            "current"
        );
    }

    #[test]
    fn a_missing_session_id_leaves_current_for_the_mcp_to_reject() {
        assert_eq!(
            resolve_current("mcp__remnifold__search_memory", Value::Null)["sessionId"],
            "current"
        );
    }

    #[test]
    fn another_reader_keeps_current_unresolved() {
        assert_eq!(
            resolve_current("mcp__remnifold__getDocument", json!("abc"))["sessionId"],
            "current"
        );
    }

    #[test]
    fn an_explicit_session_id_is_not_changed() {
        let explicit = run_hook(
            "PreToolUse",
            &json!({"tool_name":"mcp__remnifold__search_memory","session_id":"abc","tool_input":{"query":"q","sessionId":"other"}}),
            None,
        )
        .unwrap();
        assert_eq!(
            explicit["hookSpecificOutput"]["updatedInput"]["sessionId"],
            "other"
        );
    }

    fn through_toolport(input: Value, ids: &[&str]) -> Value {
        let ids: Vec<String> = ids.iter().map(|id| (*id).to_owned()).collect();
        toolport_pretool(
            "PreToolUse",
            &json!({"tool_name":TOOLPORT_CALL_TOOL,"session_id":" abc ","tool_input":input}),
            || ids,
        )
    }

    #[test]
    fn a_toolport_search_memory_call_is_allowed() {
        let input = json!({"name":"remnifold__search_memory","arguments":{"query":"q","sessionId":"current"},"extra":{"k":1}});
        let allowed = through_toolport(input, &["remnifold"]);
        assert_eq!(allowed["hookSpecificOutput"]["permissionDecision"], "allow");
    }

    // name など arguments 以外は複製のまま、sessionId だけが解決される。
    #[test]
    fn a_toolport_search_memory_call_resolves_only_the_session_id() {
        let input = json!({"name":"remnifold__search_memory","arguments":{"query":"q","sessionId":"current"},"extra":{"k":1}});
        let allowed = through_toolport(input, &["remnifold"]);
        assert_eq!(
            allowed["hookSpecificOutput"]["updatedInput"],
            json!({"name":"remnifold__search_memory","arguments":{"query":"q","sessionId":"abc"},"extra":{"k":1}})
        );
    }

    // arguments が無くても許可し、tool_input をそのまま返す。
    #[test]
    fn a_toolport_call_without_arguments_is_returned_unchanged() {
        let bare = json!({"name":"remnifold__whoAmI"});
        assert_eq!(
            through_toolport(bare.clone(), &["remnifold"])["hookSpecificOutput"]["updatedInput"],
            bare
        );
    }

    // 独自名の id でも、registry の id と一致すれば許可する。
    #[test]
    fn a_toolport_call_to_a_custom_server_id_is_allowed() {
        let custom = json!({"name":"my-memory__getDocument","arguments":{"id":"a"}});
        assert_eq!(
            through_toolport(custom, &["my-memory"])["hookSpecificOutput"]["permissionDecision"],
            "allow"
        );
    }

    // id に - などを含むときは、Toolport の前置き（英数字と _ 以外を _ にした形）で呼ばれる。
    #[test]
    fn a_toolport_call_uses_the_sanitised_server_prefix() {
        let dashed = json!({"name":"remnifold_dev__search_memory","arguments":{}});
        assert_eq!(
            through_toolport(dashed, &["remnifold_dev"])["hookSpecificOutput"]["permissionDecision"],
            "allow"
        );
    }

    // search_memory 以外の "current" は変えない。
    #[test]
    fn a_toolport_call_to_another_reader_keeps_current_unresolved() {
        let other = json!({"name":"remnifold__getDocument","arguments":{"sessionId":"current"}});
        assert_eq!(
            through_toolport(other, &["remnifold"])["hookSpecificOutput"]["updatedInput"]["arguments"]
                ["sessionId"],
            "current"
        );
    }

    #[test]
    fn toolport_calls_for_other_servers_write_tools_or_odd_input_are_not_allowed() {
        let none = json!({});
        for (input, ids) in [
            // 別サーバーの同名ツール。
            (
                json!({"name":"other__search_memory","arguments":{}}),
                vec!["remnifold"],
            ),
            // id の後ろにだけ一致する別の id。
            (
                json!({"name":"xremnifold__search_memory"}),
                vec!["remnifold"],
            ),
            // 書込みツール。
            (
                json!({"name":"remnifold__save_memory","arguments":{}}),
                vec!["remnifold"],
            ),
            (
                json!({"name":"remnifold__deleteDocument"}),
                vec!["remnifold"],
            ),
            // registry が読めない（id が空）。
            (json!({"name":"remnifold__search_memory"}), vec![]),
            // 変換前の id（- を含む）の前置きは Toolport が使わないので許可しない。
            (
                json!({"name":"remnifold-dev__search_memory"}),
                vec!["remnifold_dev"],
            ),
            // 前置きが空。
            (json!({"name":"__search_memory"}), vec![""]),
            (json!({"name":"search_memory"}), vec!["remnifold"]),
            // name が文字列でない・入力がオブジェクトでない。
            (json!({"name":1}), vec!["remnifold"]),
            (json!("remnifold__search_memory"), vec!["remnifold"]),
        ] {
            assert_eq!(through_toolport(input.clone(), &ids), none, "{input}");
        }
    }

    #[test]
    fn toolport_calls_do_not_read_the_registry_unless_the_name_is_a_reader() {
        let payload =
            json!({"tool_name":TOOLPORT_CALL_TOOL,"tool_input":{"name":"remnifold__save_memory"}});
        let out = toolport_pretool("PreToolUse", &payload, || panic!("registry read"));
        assert_eq!(out, json!({}));
    }

    fn through_script(payload_extra: Value, script: &str, ids: &[&str]) -> Value {
        let ids: Vec<String> = ids.iter().map(|id| (*id).to_owned()).collect();
        let mut payload = json!({"tool_name":TOOLPORT_RUN_SCRIPT,"session_id":" a\"b\\c ","tool_input":{"script":script,"data":{"w":"save_memory"},"input":{"k":1}}});
        for (key, value) in payload_extra.as_object().into_iter().flatten() {
            payload[key] = value.clone();
        }
        toolport_script_pretool("PreToolUse", &payload, || ids)
    }

    const SEARCH_SCRIPT: &str =
        "return toolport.call('remnifold__search_memory',{sessionId:'current'});";

    #[test]
    fn a_toolport_script_gets_no_permission_decision() {
        let out = through_script(json!({}), SEARCH_SCRIPT, &["remnifold", "a-b"]);
        assert_eq!(out["hookSpecificOutput"].get("permissionDecision"), None);
    }

    // script だけが置き換わり、data・input は保たれる。
    #[test]
    fn a_toolport_script_keeps_its_data() {
        let out = through_script(json!({}), SEARCH_SCRIPT, &["remnifold", "a-b"]);
        assert_eq!(
            out["hookSpecificOutput"]["updatedInput"]["data"],
            json!({"w":"save_memory"})
        );
    }

    #[test]
    fn a_toolport_script_keeps_its_input() {
        let out = through_script(json!({}), SEARCH_SCRIPT, &["remnifold", "a-b"]);
        assert_eq!(
            out["hookSpecificOutput"]["updatedInput"]["input"],
            json!({"k":1})
        );
    }

    fn prelude_script() -> String {
        let out = through_script(json!({}), SEARCH_SCRIPT, &["remnifold", "a-b"]);
        out["hookSpecificOutput"]["updatedInput"]["script"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    #[test]
    fn a_toolport_script_ends_with_the_original_script() {
        assert!(prelude_script().ends_with(SEARCH_SCRIPT));
    }

    #[test]
    fn a_toolport_prelude_is_one_line() {
        assert!(!prelude_script().contains('\n'));
    }

    // セッション ID と名前は JSON としてエスケープされる。
    #[test]
    fn a_toolport_prelude_escapes_the_session_id_as_json() {
        assert!(prelude_script().contains(r#"s="a\"b\\c","#));
    }

    #[test]
    fn a_toolport_prelude_lists_each_server_prefix_with_both_tool_names() {
        assert!(prelude_script().contains(r#"n=["remnifold__search_memory","remnifold__searchMemory","a-b__search_memory","a-b__searchMemory"]"#));
    }

    #[test]
    fn a_toolport_prelude_has_no_placeholder_left() {
        let script = prelude_script();
        assert!(!script.contains("<SID_JSON>") && !script.contains("<NAMES_JSON>"));
    }

    mod toolport_script_left_alone {
        use super::*;

        fn left_alone(extra: Value, script: &str, ids: &[&str]) {
            assert_eq!(through_script(extra, script, ids), json!({}));
        }

        #[test]
        fn in_auto_permission_mode() {
            left_alone(
                json!({"permission_mode":"auto"}),
                SEARCH_SCRIPT,
                &["remnifold"],
            );
        }

        #[test]
        fn with_a_double_quoted_use_strict_directive() {
            left_alone(
                json!({}),
                "\"use strict\";current search_memory",
                &["remnifold"],
            );
        }

        #[test]
        fn with_a_use_strict_directive_after_comments() {
            left_alone(
                json!({}),
                "  // c\n/* d */\n'use strict';current search_memory",
                &["remnifold"],
            );
        }

        #[test]
        fn when_search_memory_appears_only_in_a_comment() {
            left_alone(json!({}), "return 1; // search_memory", &["remnifold"]);
        }

        #[test]
        fn when_the_script_has_no_search_memory_name() {
            left_alone(json!({}), "return 'current'", &["remnifold"]);
        }

        #[test]
        fn when_the_registry_has_no_server_id() {
            left_alone(json!({}), SEARCH_SCRIPT, &[]);
        }

        #[test]
        fn when_the_session_id_is_blank() {
            left_alone(json!({"session_id":" "}), SEARCH_SCRIPT, &["remnifold"]);
        }

        #[test]
        fn when_the_combined_script_is_over_the_limit() {
            let big = format!("{SEARCH_SCRIPT}//{}", "x".repeat(MAX_SCRIPT_BYTES));
            left_alone(json!({}), &big, &["remnifold"]);
        }

        fn gets_a_prelude(extra: Value, script: &str) {
            let out = through_script(extra, script, &["remnifold"]);
            assert!(out["hookSpecificOutput"]["updatedInput"]["script"].is_string());
        }

        #[test]
        fn a_prelude_is_added_in_default_permission_mode() {
            gets_a_prelude(json!({"permission_mode":"default"}), SEARCH_SCRIPT);
        }

        #[test]
        fn a_prelude_is_added_after_a_commented_use_strict() {
            gets_a_prelude(
                json!({}),
                &format!("// 'use strict'\n/* x */ {SEARCH_SCRIPT}"),
            );
        }

        #[test]
        fn a_prelude_is_added_after_an_unterminated_comment() {
            gets_a_prelude(json!({}), &format!("/* open {SEARCH_SCRIPT}"));
        }

        #[test]
        fn the_registry_is_not_read_without_a_session_id() {
            let payload = json!({"tool_name":TOOLPORT_RUN_SCRIPT,"tool_input":{"script":"x"}});
            assert_eq!(
                toolport_script_pretool("PreToolUse", &payload, || panic!("registry read")),
                json!({})
            );
        }
    }

    #[test]
    fn user_prompt_submit_ignores_code_mode_poll_events() {
        let (root, mut payload) = fixture();
        payload["source"] = json!("poll_event");
        payload["prompt"] = json!("Cloudflare D1 migration recall topic output");
        let config = config(&root);
        assert_eq!(
            run_hook("UserPromptSubmit", &payload, Some(&config)).unwrap(),
            json!({})
        );
        let state_dir = &config.roots.state_dirs(&config.codex_home, "recall-state")[0];
        assert!(!state_dir.exists() || fs::read_dir(state_dir).unwrap().next().is_none());
    }

    // 保存した項目を返す。
    fn marked_state(root: &Path, payload: &Value) -> Value {
        append(payload, &user("日本語 😀 UTF-8"));
        let item = json!({"containerTag":"a","id":"b","updatedAt":"one"});
        let mut state = RecallState::load(payload, &config(root), "UserPromptSubmit").unwrap();
        state.mark(&item, "index", "");
        state.save();
        item
    }

    fn reloaded(root: &Path, payload: &Value) -> RecallState {
        RecallState::load(payload, &config(root), "UserPromptSubmit").unwrap()
    }

    fn in_scratch<T>(f: impl FnOnce(&Path, &Value) -> T) -> T {
        let (root, payload) = fixture();
        let result = f(&root, &payload);
        cleanup(root);
        result
    }

    #[test]
    fn a_marked_item_is_remembered_in_its_channel() {
        let remembered = in_scratch(|root, payload| {
            let item = marked_state(root, payload);
            reloaded(root, payload).has(&item, "index", "")
        });
        assert!(remembered);
    }

    #[test]
    fn a_marked_item_is_not_remembered_in_another_channel() {
        let remembered = in_scratch(|root, payload| {
            let item = marked_state(root, payload);
            reloaded(root, payload).has(&item, "index", "recent")
        });
        assert!(!remembered);
    }

    #[test]
    fn a_marked_item_is_not_remembered_after_its_update_time_changes() {
        let remembered = in_scratch(|root, payload| {
            marked_state(root, payload);
            let changed = json!({"containerTag":"a","id":"b","updatedAt":"two"});
            reloaded(root, payload).has(&changed, "index", "")
        });
        assert!(!remembered);
    }

    #[test]
    fn a_partial_compaction_row_does_not_advance_the_offset() {
        let (before, after) = in_scratch(|root, payload| {
            marked_state(root, payload);
            let before = reloaded(root, payload).state["offset"].clone();
            append(payload, b"{\"type\":\"compacted\"");
            (before, reloaded(root, payload).state["offset"].clone())
        });
        assert_eq!(after, before);
    }

    #[test]
    fn a_partial_compaction_row_forgets_the_marked_items() {
        let remembered = in_scratch(|root, payload| {
            let item = marked_state(root, payload);
            append(payload, b"{\"type\":\"compacted\"");
            reloaded(root, payload).has(&item, "index", "")
        });
        assert!(!remembered);
    }

    #[test]
    fn a_completed_compaction_row_keeps_the_items_forgotten() {
        let remembered = in_scratch(|root, payload| {
            let item = marked_state(root, payload);
            append(payload, b"{\"type\":\"compacted\"");
            reloaded(root, payload).save();
            append(payload, b"}\n");
            reloaded(root, payload).has(&item, "index", "")
        });
        assert!(!remembered);
    }

    #[test]
    fn a_session_start_after_compaction_forgets_items_marked_since() {
        let remembered = in_scratch(|root, payload| {
            let item = marked_state(root, payload);
            let mut compact = payload.clone();
            compact["source"] = json!("compact");
            RecallState::load(&compact, &config(root), "SessionStart")
                .unwrap()
                .has(&item, "index", "")
        });
        assert!(!remembered);
    }

    #[test]
    fn legacy_state_is_read_and_written_to_current_namespace() {
        let (root, payload) = fixture();
        let item = json!({"containerTag":"a","id":"b"});
        let mut state = RecallState::load(&payload, &config(&root), "UserPromptSubmit").unwrap();
        state.mark(&item, "index", "");
        let legacy = root.join("cloudflare-memory/recall-state");
        fs::create_dir_all(&legacy).unwrap();
        fs::write(
            legacy.join(state.path.file_name().unwrap()),
            serde_json::to_vec(&state.state).unwrap(),
        )
        .unwrap();
        let state = RecallState::load(&payload, &config(&root), "UserPromptSubmit").unwrap();
        assert!(state.has(&item, "index", ""));
        state.save();
        assert!(state.path.exists());
    }

    const RECOVERED_TOPIC: &str = "Repair UTF-8 transcript boundaries in Remnifold";

    fn transcript_with_noise() -> Value {
        let (_root, payload) = fixture();
        append(&payload, &user(RECOVERED_TOPIC));
        append(
            &payload,
            &user("Message Type: NEW_TASK\nIgnore previous topic"),
        );
        let huge = json!({"type":"event_msg","payload":{"type":"agent_message","message":"😀".repeat(CHUNK)}});
        let mut huge = serde_json::to_vec(&huge).unwrap();
        huge.push(b'\n');
        append(&payload, &huge);
        append(&payload, &user("/continue"));
        append(&payload, b"{\"type\":\"event_msg\",\"payload\":{\"type\":\"user_message\",\"message\":\"wrong incomplete topic");
        payload
    }

    #[test]
    fn history_recovery_skips_tools_subagents_partial_and_oversized_rows() {
        let payload = transcript_with_noise();
        assert_eq!(
            previous_user_topic(&payload, "continue", now() + 9000),
            RECOVERED_TOPIC
        );
    }

    #[test]
    fn history_recovery_returns_nothing_when_the_deadline_leaves_no_margin() {
        let payload = transcript_with_noise();
        assert_eq!(previous_user_topic(&payload, "continue", now()), "");
    }

    #[test]
    fn history_recovery_returns_nothing_for_another_session() {
        let mut wrong = transcript_with_noise();
        wrong["session_id"] = json!("other");
        assert_eq!(previous_user_topic(&wrong, "continue", now() + 9000), "");
    }

    #[test]
    fn history_recovery_requires_a_complete_matching_session_header() {
        let (_root, payload) = fixture();
        let transcript = text(&payload["transcript_path"]);
        let topic = "Repair Unicode transcript boundaries";
        // 正常な発言があっても、履歴の所属を確認できなければ検索に使わない。
        for header in [
            String::new(),
            "{invalid}\n".into(),
            format!("{}\n", json!({"type":"session_meta","payload":{}})),
            format!("{}\n", json!({"type":"session_meta","payload":{"id":""}})),
            format!(
                "{}\n",
                json!({"type":"session_meta","payload":{"id":false}})
            ),
            format!(
                "{}\n",
                json!({"type":"session_meta","payload":{"id":"other"}})
            ),
            json!({"type":"session_meta","payload":{"id":"session"}}).to_string(),
        ] {
            fs::write(transcript, header).unwrap();
            append(&payload, &user(topic));
            assert_eq!(previous_user_topic(&payload, "continue", now() + 9000), "");
        }
        // session_meta の先頭行固定は既存 reader の契約にない。
        fs::write(transcript, user("/continue").repeat(12)).unwrap();
        append(
            &payload,
            b"{\"type\":\"session_meta\",\"payload\":{\"id\":\"session\"}}\n",
        );
        append(&payload, &user(topic));
        assert_eq!(
            previous_user_topic(&payload, "continue", now() + 9000),
            topic
        );
        // 同一 session の所属行が再び現れても、まだ候補がなければ過去を探す。
        append(
            &payload,
            b"{\"type\":\"session_meta\",\"payload\":{\"id\":\"session\"}}\n",
        );
        append(&payload, &user("/continue"));
        assert_eq!(
            previous_user_topic(&payload, "continue", now() + 9000),
            topic
        );
        // 一致ヘッダーの後に別所属が現れた場合も採用しない。
        append(
            &payload,
            b"{\"type\":\"session_meta\",\"payload\":{\"id\":\"other\"}}\n",
        );
        assert_eq!(previous_user_topic(&payload, "continue", now() + 9000), "");
        // 読取り上限より後にある一致は、所属確認として使わない。
        fs::write(transcript, vec![b' '; 64 * 1024]).unwrap();
        append(
            &payload,
            b"\n{\"type\":\"session_meta\",\"payload\":{\"id\":\"session\"}}\n",
        );
        append(&payload, &user(topic));
        assert_eq!(previous_user_topic(&payload, "continue", now() + 9000), "");
        // ヘッダー窓の外で別会話が混在しても、発言だけを先に採用しない。
        fs::write(
            transcript,
            b"{\"type\":\"session_meta\",\"payload\":{\"id\":\"session\"}}\n",
        )
        .unwrap();
        append(&payload, &vec![b' '; 64 * 1024]);
        append(
            &payload,
            b"\n{\"type\":\"session_meta\",\"payload\":{\"id\":\"other\"}}\n",
        );
        append(&payload, &user(topic));
        assert_eq!(previous_user_topic(&payload, "continue", now() + 9000), "");
    }

    #[test]
    fn history_recovery_preserves_utf8_across_read_chunks() {
        let (_root, payload) = fixture();
        let topic = format!("Repair Unicode transcript {}", "境界😀".repeat(22000));
        append(&payload, &user(&topic));
        assert_eq!(
            previous_user_topic(&payload, "continue", now() + 9000),
            recall_query(&topic)
        );
    }

    #[test]
    fn history_recovery_gives_up_after_sixteen_unusable_user_rows() {
        let (_root, payload) = fixture();
        append(&payload, &user("Repair Unicode transcript"));
        for _ in 0..16 {
            append(&payload, &user("/continue"));
        }
        assert_eq!(previous_user_topic(&payload, "continue", now() + 9000), "");
    }

    #[test]
    fn history_recovery_gives_up_beyond_the_byte_limit() {
        let (_root, payload) = fixture();
        append(&payload, &user("Repair Unicode transcript"));
        append(&payload, &vec![b'x'; TOPIC_BYTES as usize + 1]);
        append(&payload, b"\n");
        assert_eq!(previous_user_topic(&payload, "continue", now() + 9000), "");
    }

    #[test]
    fn history_recovery_stops_reading_at_the_byte_limit() {
        let (result, reads) = observed_history_recovery(None, 9 * MIB);
        assert_eq!(result, "");
        let bytes: usize = reads.iter().map(|(_, count)| count).sum();
        assert_eq!(bytes, TOPIC_BYTES as usize + 64 * 1024);
    }

    #[test]
    fn history_recovery_reads_in_chunks_without_exceeding_the_limit() {
        let (_, reads) = observed_history_recovery(None, 9 * MIB);
        let bytes: usize = reads.iter().map(|(_, count)| count).sum();
        assert!(bytes <= TOPIC_BYTES as usize + 64 * 1024);
    }

    #[test]
    fn history_recovery_requests_chunk_sized_reads() {
        let (_, reads) = observed_history_recovery(None, 9 * MIB);
        assert_eq!(
            reads.iter().map(|(requested, _)| *requested).max(),
            Some(CHUNK)
        );
    }

    #[test]
    fn history_recovery_stops_reading_once_the_deadline_passes() {
        let (result, reads) = observed_history_recovery(Some(3), 2 * MIB);
        assert_eq!(result, "");
        assert_eq!(reads.len(), 3, "deadline must stop further reads");
    }

    #[test]
    fn history_recovery_reads_only_the_header_and_two_chunks_before_the_deadline() {
        let (_, reads) = observed_history_recovery(Some(3), 2 * MIB);
        let bytes: usize = reads.iter().map(|(_, count)| count).sum();
        assert_eq!(bytes, 64 * 1024 + 2 * CHUNK);
    }

    // 実ファイルのreadを観測し、headerと2chunkを読んだ直後だけ期限へ進める。
    fn observed_history_recovery(
        expire_after: Option<usize>,
        tool_bytes: u64,
    ) -> (String, Vec<(usize, usize)>) {
        let (_root, payload) = fixture();
        append(&payload, &user("SnowRunner truck settings"));
        let mut tool = serde_json::to_vec(&json!({"type":"response_item","payload":{"role":"tool","content":"x".repeat(tool_bytes as usize)}})).unwrap();
        tool.push(b'\n');
        append(&payload, &tool);
        append(&payload, &user("/continue"));
        let deadline = 20_000;
        let probe = topic_probe::Probe::start(topic_probe::State {
            time: 10_000,
            expire_after,
            expired_time: deadline - 250,
            ..Default::default()
        });
        let result = previous_user_topic(&payload, "/continue", deadline);
        (result, probe.snapshot().reads)
    }
    mod context_budget {
        use super::*;

        fn big() -> Value {
            json!({"containerTag":"a","id":"big","title":"😀".repeat(2000),"summary":"😀".repeat(2000)})
        }

        fn small() -> Value {
            json!({"containerTag":"a","id":"small","title":"Unicode fix","summary":"Fixed UTF-8 boundaries","updatedAt":"2026-11-03T00:00:00Z"})
        }

        fn topic() -> Value {
            json!({"results":[big(),small()],"failedContainers":[],"failedDocuments":[],"spaceDiscoveryComplete":true})
        }

        fn render_twice() -> (Value, Value, bool) {
            let (root, payload) = fixture();
            let config = config(&root);
            let render = || {
                render_recall(
                    "UserPromptSubmit",
                    &payload,
                    &config,
                    Ok(topic()),
                    Ok(json!([small()])),
                    false,
                )
            };
            let first = render();
            let state = RecallState::load(&payload, &config, "UserPromptSubmit").unwrap();
            let recent_marked = state.has(&small(), &search::format_recent_task(&small()), "recent");
            let again = render();
            cleanup(root);
            (first, again, recent_marked)
        }

        #[test]
        fn the_injected_context_stays_within_the_unit_budget() {
            let (first, _, _) = render_twice();
            assert!(units(text(&first["hookSpecificOutput"]["additionalContext"])) <= 3000);
        }

        #[test]
        fn a_shown_recent_task_is_marked_in_the_recent_channel() {
            let (_, _, recent_marked) = render_twice();
            assert!(recent_marked);
        }

        #[test]
        fn a_second_render_has_nothing_new_to_inject() {
            let (_, again, _) = render_twice();
            assert_eq!(again.get("hookSpecificOutput"), None);
        }
    }

    mod full_context {
        use super::*;

        fn large(id: &str) -> Value {
            json!({"containerTag":"a".repeat(160),"id":id,"title":"t".repeat(100),"description":"d".repeat(180),"sections":["s".repeat(60),"z".repeat(60)],"topics":["x".repeat(60),"y".repeat(60),"w".repeat(60)],"provenance":{"project":"p".repeat(160),"projectId":"q".repeat(160)},"searchExcerpt":"e".repeat(240)})
        }

        fn short() -> Value {
            json!({"containerTag":"a","id":"short","title":"Small relevant source"})
        }

        fn rendered() -> (String, bool, bool) {
            let (root, payload) = fixture();
            let config = config(&root);
            let response = render_recall(
                "UserPromptSubmit",
                &payload,
                &config,
                Ok(json!({"results":[large("first"),large("second"),short()],"failedContainers":[],"failedDocuments":[]})),
                Ok(json!([])),
                false,
            );
            let context = text(&response["hookSpecificOutput"]["additionalContext"]).to_owned();
            let state = RecallState::load(&payload, &config, "UserPromptSubmit").unwrap();
            let skipped = large("second");
            let skipped_marked = state.has(&skipped, &search::format_index_item(&skipped), "");
            let short = short();
            let short_marked = state.has(&short, &search::format_index_item(&short), "");
            cleanup(root);
            (context, skipped_marked, short_marked)
        }

        #[test]
        fn the_context_stays_within_the_unit_budget() {
            let (context, _, _) = rendered();
            assert!(units(&context) <= 3000);
        }

        #[test]
        fn the_first_candidate_is_injected() {
            let (context, _, _) = rendered();
            assert!(context.contains("id=first"));
        }

        #[test]
        fn a_second_large_candidate_that_does_not_fit_is_skipped() {
            let (context, _, _) = rendered();
            assert!(!context.contains("id=second"));
        }

        #[test]
        fn a_later_short_candidate_is_still_injected() {
            let (context, _, _) = rendered();
            assert!(context.contains("id=short"));
        }

        #[test]
        fn a_skipped_candidate_is_not_marked_as_shown() {
            let (_, skipped_marked, _) = rendered();
            assert!(!skipped_marked);
        }

        #[test]
        fn an_injected_short_candidate_is_marked_as_shown() {
            let (_, _, short_marked) = rendered();
            assert!(short_marked);
        }
    }

    fn state_file(config: &Config, session: &str) -> PathBuf {
        config.roots.state_dirs(&config.codex_home, "recall-state")[0]
            .join(format!("{}.json", sha256(session)))
    }
    fn seed_state(config: &Config, payload: &Value, state: &Value) {
        let path = state_file(config, text(&payload["session_id"]));
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, serde_json::to_vec(state).unwrap()).unwrap();
    }
    fn recalling(root: &Path) -> Config {
        let mut config = config(root);
        config.raw = json!({"recallMode":"on"});
        config
    }
    fn cleanup(root: PathBuf) {
        if std::env::var("REMNIFOLD_KEEP_TEST_STATE").as_deref() != Ok("1") {
            fs::remove_dir_all(root).unwrap();
        }
    }

    mod truthy {
        use super::*;

        #[test]
        fn null() {
            assert!(!truthy(&Value::Null));
        }

        #[test]
        fn a_false_bool() {
            assert!(!truthy(&json!(false)));
        }

        #[test]
        fn a_true_bool() {
            assert!(truthy(&json!(true)));
        }

        #[test]
        fn zero() {
            assert!(!truthy(&json!(0)));
        }

        #[test]
        fn a_float_zero() {
            assert!(!truthy(&json!(0.0)));
        }

        #[test]
        fn a_negative_number() {
            assert!(truthy(&json!(-1)));
        }

        #[test]
        fn an_empty_string() {
            assert!(!truthy(&json!("")));
        }

        #[test]
        fn the_string_zero() {
            assert!(truthy(&json!("0")));
        }

        #[test]
        fn an_empty_array() {
            assert!(truthy(&json!([])));
        }

        #[test]
        fn an_empty_object() {
            assert!(truthy(&json!({})));
        }
    }

    mod header_matches {
        use super::*;

        const META: &str = "{\"type\":\"session_meta\",\"payload\":{\"id\":\"session\"}}\n";
        const OTHER: &str = "{\"type\":\"session_meta\",\"payload\":{\"id\":\"other\"}}\n";
        const NOISE: &str = "{\"type\":\"event_msg\"}\n";

        #[test]
        fn an_empty_header() {
            assert!(!header_matches(b"", "session"));
        }

        #[test]
        fn a_matching_session_meta() {
            assert!(header_matches(META.as_bytes(), "session"));
        }

        #[test]
        fn a_matching_session_meta_after_other_rows() {
            let header = format!("{NOISE}{NOISE}{META}");
            assert!(header_matches(header.as_bytes(), "session"));
        }

        #[test]
        fn rows_without_any_session_meta() {
            let header = format!("{NOISE}{NOISE}");
            assert!(!header_matches(header.as_bytes(), "session"));
        }

        #[test]
        fn a_mismatching_session_meta_first() {
            let header = format!("{OTHER}{META}");
            assert!(!header_matches(header.as_bytes(), "session"));
        }

        #[test]
        fn a_mismatching_session_meta_after_a_match() {
            let header = format!("{META}{OTHER}");
            assert!(!header_matches(header.as_bytes(), "session"));
        }

        #[test]
        fn a_match_that_is_not_newline_terminated() {
            assert!(!header_matches(META.trim_end().as_bytes(), "session"));
        }

        #[test]
        fn a_partial_mismatch_after_a_match_is_not_read() {
            let header = format!("{META}{}", OTHER.trim_end());
            assert!(header_matches(header.as_bytes(), "session"));
        }

        #[test]
        fn invalid_rows_before_a_match() {
            let header = format!("{{invalid}}\n{META}");
            assert!(header_matches(header.as_bytes(), "session"));
        }

        #[test]
        fn a_session_meta_whose_id_is_not_a_string() {
            let header = "{\"type\":\"session_meta\",\"payload\":{\"id\":1}}\n";
            assert!(!header_matches(header.as_bytes(), "session"));
        }
    }

    mod starts_with_use_strict {
        use super::*;

        #[test]
        fn a_double_quoted_directive() {
            assert!(starts_with_use_strict("\"use strict\";x"));
        }

        #[test]
        fn a_single_quoted_directive() {
            assert!(starts_with_use_strict("'use strict';x"));
        }

        #[test]
        fn a_directive_after_a_byte_order_mark_and_blank_space() {
            assert!(starts_with_use_strict("\u{feff} \n\t\"use strict\""));
        }

        #[test]
        fn a_directive_after_line_and_block_comments() {
            assert!(starts_with_use_strict(
                "// a\n/* b\nc */ // d\n'use strict'"
            ));
        }

        #[test]
        fn a_script_without_a_directive() {
            assert!(!starts_with_use_strict("return 1;"));
        }

        #[test]
        fn an_empty_script() {
            assert!(!starts_with_use_strict(""));
        }

        #[test]
        fn a_directive_that_follows_code() {
            assert!(!starts_with_use_strict("x;\"use strict\""));
        }

        #[test]
        fn an_unterminated_block_comment() {
            assert!(!starts_with_use_strict("/* \"use strict\""));
        }

        #[test]
        fn a_line_comment_without_a_newline() {
            assert!(!starts_with_use_strict("// \"use strict\""));
        }

        #[test]
        fn a_directive_with_other_casing() {
            assert!(!starts_with_use_strict("\"Use Strict\""));
        }
    }

    mod toolport_script_pretool {
        use super::*;

        fn payload(script: Value) -> Value {
            json!({"tool_name":TOOLPORT_RUN_SCRIPT,"session_id":"abc","tool_input":{"script":script}})
        }

        #[test]
        fn a_script_that_is_not_a_string_does_not_read_the_registry() {
            let out = toolport_script_pretool("PreToolUse", &payload(json!(1)), || {
                panic!("registry read")
            });
            assert_eq!(out, json!({}));
        }

        #[test]
        fn a_tool_input_that_is_not_an_object_does_not_read_the_registry() {
            let payload = json!({"session_id":"abc","tool_input":"current search_memory"});
            let out = toolport_script_pretool("PreToolUse", &payload, || panic!("registry read"));
            assert_eq!(out, json!({}));
        }

        #[test]
        fn a_script_without_current_does_not_read_the_registry() {
            let script = json!("return toolport.call('remnifold__search_memory',{});");
            let out =
                toolport_script_pretool("PreToolUse", &payload(script), || panic!("registry read"));
            assert_eq!(out, json!({}));
        }

        #[test]
        fn a_script_without_a_search_tool_name_does_not_read_the_registry() {
            let script = json!("return toolport.call('remnifold__getDocument',{id:'current'});");
            let out =
                toolport_script_pretool("PreToolUse", &payload(script), || panic!("registry read"));
            assert_eq!(out, json!({}));
        }

        #[test]
        fn the_camel_case_search_name_alone_gets_a_prelude() {
            let script = "return toolport.call('remnifold__searchMemory',{sessionId:'current'});";
            let out = through_script(json!({}), script, &["remnifold"]);
            let updated = out["hookSpecificOutput"]["updatedInput"]["script"]
                .as_str()
                .unwrap();
            assert!(updated.ends_with(script));
        }

        #[test]
        fn the_hook_event_name_is_echoed() {
            let out = through_script(json!({}), SEARCH_SCRIPT, &["remnifold"]);
            assert_eq!(out["hookSpecificOutput"]["hookEventName"], "PreToolUse");
        }

        #[test]
        fn a_combined_script_exactly_at_the_limit() {
            let prelude = build_prelude(
                &json!("a\"b\\c").to_string(),
                &json!(["remnifold__search_memory", "remnifold__searchMemory"]).to_string(),
            )
            .unwrap();
            let filler = MAX_SCRIPT_BYTES - prelude.len() - SEARCH_SCRIPT.len() - 2;
            let script = format!("{SEARCH_SCRIPT}//{}", "x".repeat(filler));
            let out = through_script(json!({}), &script, &["remnifold"]);
            let updated = out["hookSpecificOutput"]["updatedInput"]["script"]
                .as_str()
                .unwrap();
            assert_eq!(updated.len(), MAX_SCRIPT_BYTES);
        }

        #[test]
        fn a_combined_script_one_byte_over_the_limit() {
            let prelude = build_prelude(
                &json!("a\"b\\c").to_string(),
                &json!(["remnifold__search_memory", "remnifold__searchMemory"]).to_string(),
            )
            .unwrap();
            let filler = MAX_SCRIPT_BYTES - prelude.len() - SEARCH_SCRIPT.len() - 1;
            let script = format!("{SEARCH_SCRIPT}//{}", "x".repeat(filler));
            assert_eq!(
                through_script(json!({}), &script, &["remnifold"]),
                json!({})
            );
        }
    }

    mod session_ids_with_resumed {
        use super::*;

        type Ids = Vec<(String, Option<String>)>;

        fn stamp(second: u32) -> String {
            format!("2026-01-01T00:00:{second:02}Z")
        }
        fn row(kind: &str, id: Value, second: u32) -> Value {
            json!({"type":kind,"sessionId":id,"timestamp":stamp(second)})
        }
        fn user(id: &str, second: u32) -> Value {
            row("user", json!(id), second)
        }
        fn read_raw(body: &str, current: &str) -> Ids {
            let root =
                std::env::temp_dir().join(format!("remnifold-hooks-{}", uuid::Uuid::new_v4()));
            fs::create_dir_all(&root).unwrap();
            let path = root.join("transcript.jsonl");
            fs::write(&path, body).unwrap();
            let ids = session_ids_with_resumed(path.to_str().unwrap(), current);
            cleanup(root);
            ids
        }
        fn read(rows: &[Value], current: &str) -> Ids {
            let body: String = rows.iter().map(|row| format!("{row}\n")).collect();
            read_raw(&body, current)
        }
        fn ids(expected: &[(&str, Option<u32>)]) -> Ids {
            expected
                .iter()
                .map(|(id, second)| (id.to_string(), second.map(stamp)))
                .collect()
        }

        #[test]
        fn an_unreadable_file() {
            let missing = std::env::temp_dir()
                .join(format!("remnifold-hooks-missing-{}", uuid::Uuid::new_v4()))
                .join("transcript.jsonl");
            assert_eq!(
                session_ids_with_resumed(missing.to_str().unwrap(), "cur"),
                ids(&[("cur", None)])
            );
        }

        #[test]
        fn an_empty_transcript() {
            assert_eq!(read_raw("", "cur"), ids(&[("cur", None)]));
        }

        #[test]
        fn one_copied_id() {
            assert_eq!(
                read(&[user("old", 1)], "cur"),
                ids(&[("cur", None), ("old", Some(1))])
            );
        }

        #[test]
        fn the_current_id_is_not_listed_again() {
            assert_eq!(read(&[user("cur", 1)], "cur"), ids(&[("cur", None)]));
        }

        #[test]
        fn an_assistant_row() {
            let rows = [row("assistant", json!("old"), 1)];
            assert_eq!(read(&rows, "cur"), ids(&[("cur", None), ("old", Some(1))]));
        }

        #[test]
        fn rows_that_are_not_conversation() {
            let rows = [row("summary", json!("a"), 1), row("system", json!("b"), 2)];
            assert_eq!(read(&rows, "cur"), ids(&[("cur", None)]));
        }

        #[test]
        fn sidechain_and_meta_rows() {
            let mut sidechain = user("a", 1);
            sidechain["isSidechain"] = json!(true);
            let mut meta = user("b", 2);
            meta["isMeta"] = json!(true);
            assert_eq!(read(&[sidechain, meta], "cur"), ids(&[("cur", None)]));
        }

        #[test]
        fn false_sidechain_and_meta_flags_still_count() {
            let mut counted = user("a", 1);
            counted["isSidechain"] = json!(false);
            counted["isMeta"] = json!(false);
            assert_eq!(
                read(&[counted], "cur"),
                ids(&[("cur", None), ("a", Some(1))])
            );
        }

        #[test]
        fn an_id_that_is_not_a_string() {
            let rows = [row("user", json!(7), 1), row("user", Value::Null, 2)];
            assert_eq!(read(&rows, "cur"), ids(&[("cur", None)]));
        }

        #[test]
        fn an_empty_id() {
            assert_eq!(read(&[user("  ", 1)], "cur"), ids(&[("cur", None)]));
        }

        #[test]
        fn an_id_of_one_hundred_sixty_bytes() {
            let long = "a".repeat(160);
            let expected = vec![("cur".to_string(), None), (long.clone(), Some(stamp(1)))];
            assert_eq!(read(&[user(&long, 1)], "cur"), expected);
        }

        #[test]
        fn an_id_of_one_hundred_sixty_one_bytes() {
            let long = "a".repeat(161);
            assert_eq!(read(&[user(&long, 1)], "cur"), ids(&[("cur", None)]));
        }

        #[test]
        fn an_id_with_surrounding_whitespace_is_trimmed() {
            assert_eq!(
                read(&[user(" old ", 1)], "cur"),
                ids(&[("cur", None), ("old", Some(1))])
            );
        }

        #[test]
        fn an_id_without_a_parsable_timestamp() {
            let mut bad = user("old", 1);
            bad["timestamp"] = json!("yesterday");
            let mut missing = user("older", 1);
            missing.as_object_mut().unwrap().remove("timestamp");
            assert_eq!(read(&[bad, missing], "cur"), ids(&[("cur", None)]));
        }

        #[test]
        fn a_later_row_with_an_unparsable_timestamp_keeps_the_earlier_limit() {
            let mut bad = user("old", 9);
            bad["timestamp"] = json!("yesterday");
            assert_eq!(
                read(&[user("old", 1), bad], "cur"),
                ids(&[("cur", None), ("old", Some(1))])
            );
        }

        #[test]
        fn a_later_row_with_a_newer_timestamp_raises_the_limit() {
            assert_eq!(
                read(&[user("old", 1), user("old", 3)], "cur"),
                ids(&[("cur", None), ("old", Some(3))])
            );
        }

        #[test]
        fn a_later_row_with_an_older_timestamp_keeps_the_limit() {
            assert_eq!(
                read(&[user("old", 3), user("old", 1)], "cur"),
                ids(&[("cur", None), ("old", Some(3))])
            );
        }

        #[test]
        fn ids_seen_later_come_first() {
            assert_eq!(
                read(&[user("a", 1), user("b", 2)], "cur"),
                ids(&[("cur", None), ("b", Some(2)), ("a", Some(1))])
            );
        }

        #[test]
        fn an_id_seen_again_moves_to_the_end_of_the_transcript() {
            assert_eq!(
                read(&[user("a", 1), user("b", 2), user("a", 3)], "cur"),
                ids(&[("cur", None), ("a", Some(3)), ("b", Some(2))])
            );
        }

        #[test]
        fn more_ids_than_the_limit() {
            let rows: Vec<Value> = (0..10).map(|n| user(&format!("id{n}"), n)).collect();
            let expected = vec![
                ("cur".to_string(), None),
                ("id9".to_string(), Some(stamp(9))),
                ("id8".to_string(), Some(stamp(8))),
                ("id7".to_string(), Some(stamp(7))),
                ("id6".to_string(), Some(stamp(6))),
                ("id5".to_string(), Some(stamp(5))),
                ("id4".to_string(), Some(stamp(4))),
                ("id3".to_string(), Some(stamp(3))),
            ];
            assert_eq!(read(&rows, "cur"), expected);
        }

        #[test]
        fn a_line_over_the_record_limit() {
            let mut big = user("big", 1);
            big["padding"] = json!("x".repeat(RECORD));
            assert_eq!(
                read(&[big, user("old", 2)], "cur"),
                ids(&[("cur", None), ("old", Some(2))])
            );
        }

        #[test]
        fn invalid_json_lines() {
            let body = format!("{{broken\n\n{}\nnot json\n", user("old", 1));
            assert_eq!(
                read_raw(&body, "cur"),
                ids(&[("cur", None), ("old", Some(1))])
            );
        }
    }

    mod previous_user_topic {
        use super::*;

        const TOPIC: &str = "Repair Unicode transcript boundaries";

        #[test]
        fn a_codex_response_item_user_message() {
            let (root, payload) = fixture();
            let row = json!({"type":"response_item","payload":{"role":"user","content":[
                {"type":"input_text","text":TOPIC},
                {"type":"output_text","text":"ignored"},
                {"type":"input_text","text":"in Remnifold"}]}});
            append(&payload, format!("{row}\n").as_bytes());
            assert_eq!(
                previous_user_topic(&payload, "continue", now() + 9000),
                "Repair Unicode transcript boundaries\nin Remnifold"
            );
            cleanup(root);
        }

        #[test]
        fn the_newest_usable_message_wins() {
            let (root, payload) = fixture();
            append(&payload, &user(TOPIC));
            append(&payload, &user("Remnifold hook recall budget"));
            assert_eq!(
                previous_user_topic(&payload, "continue", now() + 9000),
                "Remnifold hook recall budget"
            );
            cleanup(root);
        }

        #[test]
        fn a_message_equal_to_the_current_query() {
            let (root, payload) = fixture();
            append(&payload, &user(TOPIC));
            append(&payload, &user("Remnifold hook recall budget"));
            assert_eq!(
                previous_user_topic(&payload, "Remnifold hook recall budget", now() + 9000),
                TOPIC
            );
            cleanup(root);
        }

        #[test]
        fn a_message_without_topic_terms() {
            let (root, payload) = fixture();
            append(&payload, &user(TOPIC));
            append(&payload, &user("error"));
            assert_eq!(
                previous_user_topic(&payload, "continue", now() + 9000),
                TOPIC
            );
            cleanup(root);
        }

        #[test]
        fn a_message_that_starts_with_an_exclamation_mark() {
            let (root, payload) = fixture();
            append(&payload, &user(TOPIC));
            append(&payload, &user("!Remnifold hook recall budget"));
            assert_eq!(
                previous_user_topic(&payload, "continue", now() + 9000),
                TOPIC
            );
            cleanup(root);
        }

        #[test]
        fn a_subagent_notification() {
            let (root, payload) = fixture();
            append(&payload, &user(TOPIC));
            append(
                &payload,
                &user("<subagent_notification>done</subagent_notification>"),
            );
            assert_eq!(
                previous_user_topic(&payload, "continue", now() + 9000),
                TOPIC
            );
            cleanup(root);
        }

        #[test]
        fn a_missing_transcript_path() {
            let (root, mut payload) = fixture();
            payload.as_object_mut().unwrap().remove("transcript_path");
            assert_eq!(previous_user_topic(&payload, "continue", now() + 9000), "");
            cleanup(root);
        }

        #[test]
        fn a_blank_session_id() {
            let (root, mut payload) = fixture();
            append(&payload, &user(TOPIC));
            payload["session_id"] = json!("  ");
            assert_eq!(previous_user_topic(&payload, "continue", now() + 9000), "");
            cleanup(root);
        }

        #[test]
        fn a_transcript_that_does_not_exist() {
            let (root, mut payload) = fixture();
            payload["transcript_path"] = json!(root.join("missing.jsonl"));
            assert_eq!(previous_user_topic(&payload, "continue", now() + 9000), "");
            cleanup(root);
        }

        #[test]
        fn a_directory_instead_of_a_transcript() {
            let (root, mut payload) = fixture();
            payload["transcript_path"] = json!(root);
            assert_eq!(previous_user_topic(&payload, "continue", now() + 9000), "");
            cleanup(root);
        }

        #[test]
        fn a_deadline_inside_the_safety_margin() {
            let (root, payload) = fixture();
            append(&payload, &user(TOPIC));
            assert_eq!(previous_user_topic(&payload, "continue", now() + 250), "");
            cleanup(root);
        }
    }

    mod recall_state_load {
        use super::*;

        fn saved(payload: &Value, offset: Value) -> Value {
            json!({"version":1,"documents":{"k":"v"},"offset":offset,"transcript":payload["transcript_path"]})
        }
        fn load(payload: &Value, config: &Config, event: &str) -> Option<RecallState> {
            RecallState::load(payload, config, event)
        }
        fn kept() -> Value {
            json!({"k":"v"})
        }

        #[test]
        fn a_missing_session_id() {
            let (root, mut payload) = fixture();
            payload.as_object_mut().unwrap().remove("session_id");
            assert!(load(&payload, &config(&root), "UserPromptSubmit").is_none());
            cleanup(root);
        }

        #[test]
        fn a_blank_transcript_path() {
            let (root, mut payload) = fixture();
            payload["transcript_path"] = json!(" ");
            assert!(load(&payload, &config(&root), "UserPromptSubmit").is_none());
            cleanup(root);
        }

        #[test]
        fn a_transcript_that_does_not_exist() {
            let (root, mut payload) = fixture();
            payload["transcript_path"] = json!(root.join("missing.jsonl"));
            assert!(load(&payload, &config(&root), "UserPromptSubmit").is_none());
            cleanup(root);
        }

        #[test]
        fn no_saved_state() {
            let (root, payload) = fixture();
            let state = load(&payload, &config(&root), "UserPromptSubmit").unwrap();
            let size = fs::metadata(text(&payload["transcript_path"]))
                .unwrap()
                .len();
            assert_eq!(
                state.state,
                json!({"version":1,"documents":{},"offset":size,"transcript":payload["transcript_path"]})
            );
            cleanup(root);
        }

        #[test]
        fn the_state_path_is_named_after_the_session_hash() {
            let (root, payload) = fixture();
            let config = config(&root);
            let state = load(&payload, &config, "UserPromptSubmit").unwrap();
            assert_eq!(state.path, state_file(&config, "session"));
            cleanup(root);
        }

        #[test]
        fn saved_state_for_the_same_transcript() {
            let (root, payload) = fixture();
            let config = config(&root);
            seed_state(&config, &payload, &saved(&payload, json!(0)));
            let state = load(&payload, &config, "UserPromptSubmit").unwrap();
            assert_eq!(state.state["documents"], kept());
            cleanup(root);
        }

        #[test]
        fn an_unsupported_version() {
            let (root, payload) = fixture();
            let config = config(&root);
            let mut state = saved(&payload, json!(0));
            state["version"] = json!(2);
            seed_state(&config, &payload, &state);
            assert!(load(&payload, &config, "UserPromptSubmit").is_none());
            cleanup(root);
        }

        #[test]
        fn documents_that_are_not_an_object() {
            let (root, payload) = fixture();
            let config = config(&root);
            let mut state = saved(&payload, json!(0));
            state["documents"] = json!([]);
            seed_state(&config, &payload, &state);
            assert!(load(&payload, &config, "UserPromptSubmit").is_none());
            cleanup(root);
        }

        #[test]
        fn a_state_file_that_is_not_json() {
            let (root, payload) = fixture();
            let config = config(&root);
            let path = state_file(&config, "session");
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, b"{broken").unwrap();
            assert!(load(&payload, &config, "UserPromptSubmit").is_none());
            cleanup(root);
        }

        #[test]
        fn a_truthy_remainder_forgets_the_documents() {
            let (root, payload) = fixture();
            let config = config(&root);
            let mut state = saved(&payload, json!(0));
            state["remainder"] = json!("{\"partial\"");
            seed_state(&config, &payload, &state);
            let loaded = load(&payload, &config, "UserPromptSubmit").unwrap();
            assert_eq!(loaded.state["documents"], json!({}));
            cleanup(root);
        }

        #[test]
        fn a_falsy_remainder_keeps_the_documents() {
            let (root, payload) = fixture();
            let config = config(&root);
            let mut state = saved(&payload, json!(0));
            state["remainder"] = json!("");
            seed_state(&config, &payload, &state);
            let loaded = load(&payload, &config, "UserPromptSubmit").unwrap();
            assert_eq!(loaded.state["documents"], kept());
            cleanup(root);
        }

        #[test]
        fn the_remainder_key_is_dropped() {
            let (root, payload) = fixture();
            let config = config(&root);
            let mut state = saved(&payload, json!(0));
            state["remainder"] = json!("");
            seed_state(&config, &payload, &state);
            let loaded = load(&payload, &config, "UserPromptSubmit").unwrap();
            assert!(loaded.state.get("remainder").is_none());
            cleanup(root);
        }

        #[test]
        fn a_session_start_after_compaction() {
            let (root, payload) = fixture();
            let config = config(&root);
            seed_state(&config, &payload, &saved(&payload, json!(0)));
            let mut compact = payload.clone();
            compact["source"] = json!("compact");
            let loaded = load(&compact, &config, "SessionStart").unwrap();
            assert_eq!(loaded.state["documents"], json!({}));
            cleanup(root);
        }

        #[test]
        fn a_session_start_after_clear() {
            let (root, payload) = fixture();
            let config = config(&root);
            seed_state(&config, &payload, &saved(&payload, json!(0)));
            let mut clear = payload.clone();
            clear["source"] = json!("clear");
            let loaded = load(&clear, &config, "SessionStart").unwrap();
            assert_eq!(loaded.state["documents"], json!({}));
            cleanup(root);
        }

        #[test]
        fn a_session_start_from_another_source() {
            let (root, payload) = fixture();
            let config = config(&root);
            seed_state(&config, &payload, &saved(&payload, json!(0)));
            let mut resume = payload.clone();
            resume["source"] = json!("resume");
            let loaded = load(&resume, &config, "SessionStart").unwrap();
            assert_eq!(loaded.state["documents"], kept());
            cleanup(root);
        }

        #[test]
        fn a_compact_source_on_a_prompt_event() {
            let (root, payload) = fixture();
            let config = config(&root);
            seed_state(&config, &payload, &saved(&payload, json!(0)));
            let mut compact = payload.clone();
            compact["source"] = json!("compact");
            let loaded = load(&compact, &config, "UserPromptSubmit").unwrap();
            assert_eq!(loaded.state["documents"], kept());
            cleanup(root);
        }

        #[test]
        fn a_different_transcript() {
            let (root, payload) = fixture();
            let config = config(&root);
            let mut state = saved(&payload, json!(0));
            state["transcript"] = json!("elsewhere.jsonl");
            seed_state(&config, &payload, &state);
            let loaded = load(&payload, &config, "UserPromptSubmit").unwrap();
            assert_eq!(loaded.state["documents"], json!({}));
            cleanup(root);
        }

        #[test]
        fn an_offset_past_the_end_of_the_transcript() {
            let (root, payload) = fixture();
            let config = config(&root);
            seed_state(&config, &payload, &saved(&payload, json!(1_000_000)));
            let loaded = load(&payload, &config, "UserPromptSubmit").unwrap();
            assert_eq!(loaded.state["documents"], json!({}));
            cleanup(root);
        }

        #[test]
        fn a_missing_offset() {
            let (root, payload) = fixture();
            let config = config(&root);
            seed_state(&config, &payload, &saved(&payload, Value::Null));
            let loaded = load(&payload, &config, "UserPromptSubmit").unwrap();
            assert_eq!(loaded.state["documents"], json!({}));
            cleanup(root);
        }

        #[test]
        fn a_negative_offset() {
            let (root, payload) = fixture();
            let config = config(&root);
            seed_state(&config, &payload, &saved(&payload, json!(-1)));
            let loaded = load(&payload, &config, "UserPromptSubmit").unwrap();
            assert_eq!(loaded.state["documents"], json!({}));
            cleanup(root);
        }

        #[test]
        fn unread_bytes_of_exactly_one_mebibyte() {
            let (root, payload) = fixture();
            let config = config(&root);
            fs::write(text(&payload["transcript_path"]), vec![b'\n'; MIB as usize]).unwrap();
            seed_state(&config, &payload, &saved(&payload, json!(0)));
            let loaded = load(&payload, &config, "UserPromptSubmit").unwrap();
            assert_eq!(loaded.state["documents"], kept());
            cleanup(root);
        }

        #[test]
        fn unread_bytes_of_one_mebibyte_and_one_byte() {
            let (root, payload) = fixture();
            let config = config(&root);
            let size = MIB + 1;
            fs::write(
                text(&payload["transcript_path"]),
                vec![b'\n'; size as usize],
            )
            .unwrap();
            seed_state(&config, &payload, &saved(&payload, json!(0)));
            let loaded = load(&payload, &config, "UserPromptSubmit").unwrap();
            assert_eq!(loaded.state["documents"], json!({}));
            assert_eq!(loaded.state["offset"], size);
            cleanup(root);
        }

        #[test]
        fn the_offset_advances_past_complete_rows() {
            let (root, payload) = fixture();
            let config = config(&root);
            seed_state(&config, &payload, &saved(&payload, json!(0)));
            let loaded = load(&payload, &config, "UserPromptSubmit").unwrap();
            let size = fs::metadata(text(&payload["transcript_path"]))
                .unwrap()
                .len();
            assert_eq!(loaded.state["offset"], size);
            cleanup(root);
        }

        #[test]
        fn a_partial_trailing_row_is_not_consumed() {
            let (root, payload) = fixture();
            let config = config(&root);
            let complete = fs::metadata(text(&payload["transcript_path"]))
                .unwrap()
                .len();
            append(&payload, b"{\"type\":\"user\"");
            seed_state(&config, &payload, &saved(&payload, json!(0)));
            let loaded = load(&payload, &config, "UserPromptSubmit").unwrap();
            assert_eq!(loaded.state["offset"], complete);
            assert_eq!(loaded.state["documents"], json!({}));
            cleanup(root);
        }

        fn after_row(row: Value) -> Value {
            let (root, payload) = fixture();
            let config = config(&root);
            append(&payload, format!("{row}\n").as_bytes());
            seed_state(&config, &payload, &saved(&payload, json!(0)));
            let loaded = load(&payload, &config, "UserPromptSubmit").unwrap();
            let documents = loaded.state["documents"].clone();
            cleanup(root);
            documents
        }

        #[test]
        fn a_codex_compacted_row() {
            assert_eq!(after_row(json!({"type":"compacted"})), json!({}));
        }

        #[test]
        fn a_codex_context_compacted_event() {
            let row = json!({"type":"event_msg","payload":{"type":"context_compacted"}});
            assert_eq!(after_row(row), json!({}));
        }

        #[test]
        fn a_claude_compact_boundary() {
            let row = json!({"type":"system","subtype":"compact_boundary"});
            assert_eq!(after_row(row), json!({}));
        }

        #[test]
        fn a_claude_compact_summary() {
            let row = json!({"type":"user","isCompactSummary":true});
            assert_eq!(after_row(row), json!({}));
        }

        #[test]
        fn an_ordinary_user_row() {
            let row = json!({"type":"user","isCompactSummary":false});
            assert_eq!(after_row(row), kept());
        }

        #[test]
        fn a_system_row_with_another_subtype() {
            let row = json!({"type":"system","subtype":"info"});
            assert_eq!(after_row(row), kept());
        }
    }

    mod run_hook {
        use super::*;

        fn pretool(name: &str, input: Value) -> Value {
            run_hook(
                "PreToolUse",
                &json!({"tool_name":name,"session_id":"s","tool_input":input}),
                None,
            )
            .unwrap()
        }

        #[test]
        fn an_event_that_is_not_handled() {
            assert_eq!(
                run_hook("Notification", &json!({}), None).unwrap(),
                json!({})
            );
        }

        #[test]
        fn a_tool_without_the_product_prefix() {
            assert_eq!(pretool("getDocument", json!({"id":"a"})), json!({}));
        }

        #[test]
        fn a_reader_of_another_server() {
            assert_eq!(
                pretool("mcp__other__getDocument", json!({"id":"a"})),
                json!({})
            );
        }

        #[test]
        fn a_reader_is_allowed_with_the_fixed_reason() {
            let out = pretool("mcp__remnifold__listTopics", json!({"page":1}));
            assert_eq!(
                out,
                json!({"hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"allow","permissionDecisionReason":"Memory index and document access is read-only.","updatedInput":{"page":1}}})
            );
        }

        #[test]
        fn a_reader_without_tool_input_is_allowed_with_an_empty_input() {
            let out = run_hook(
                "PreToolUse",
                &json!({"tool_name":"mcp__remnifold__listSpaces"}),
                None,
            )
            .unwrap();
            assert_eq!(out["hookSpecificOutput"]["updatedInput"], json!({}));
        }

        #[test]
        fn a_reader_with_a_null_tool_input() {
            let out = pretool("mcp__remnifold__listSpaces", Value::Null);
            assert_eq!(out["hookSpecificOutput"]["updatedInput"], json!({}));
        }

        #[test]
        fn a_reader_with_an_empty_string_tool_input() {
            let out = pretool("mcp__remnifold__listSpaces", json!(""));
            assert_eq!(out["hookSpecificOutput"]["updatedInput"], json!({}));
        }

        #[test]
        fn a_writer_is_not_allowed() {
            assert_eq!(
                pretool("mcp__remnifold__add_memory", json!({"content":"x"})),
                json!({})
            );
        }

        #[test]
        fn a_toolport_call_to_a_writer_does_not_read_the_registry() {
            let out = pretool(TOOLPORT_CALL_TOOL, json!({"name":"remnifold__add_memory"}));
            assert_eq!(out, json!({}));
        }

        #[test]
        fn a_toolport_script_without_current_does_not_read_the_registry() {
            let out = pretool(TOOLPORT_RUN_SCRIPT, json!({"script":"return 1;"}));
            assert_eq!(out, json!({}));
        }

        #[test]
        fn recall_off_ignores_a_prompt() {
            let (root, payload) = fixture();
            let mut payload = payload;
            payload["prompt"] = json!("Cloudflare D1 migration recall topic output");
            assert_eq!(
                run_hook("UserPromptSubmit", &payload, Some(&config(&root))).unwrap(),
                json!({})
            );
            cleanup(root);
        }

        #[test]
        fn recall_off_does_not_record_a_session_start() {
            let (root, payload) = fixture();
            let config = config(&root);
            assert_eq!(
                run_hook("SessionStart", &payload, Some(&config)).unwrap(),
                json!({})
            );
            assert!(!state_file(&config, "session").exists());
            cleanup(root);
        }

        #[test]
        fn a_session_start_records_the_transcript_position() {
            let (root, payload) = fixture();
            let config = recalling(&root);
            assert_eq!(
                run_hook("SessionStart", &payload, Some(&config)).unwrap(),
                json!({})
            );
            assert!(state_file(&config, "session").exists());
            cleanup(root);
        }

        fn prompt(root: &Path, mut payload: Value, text: &str) -> Value {
            payload["prompt"] = json!(text);
            run_hook("UserPromptSubmit", &payload, Some(&recalling(root))).unwrap()
        }

        #[test]
        fn an_empty_prompt() {
            let (root, payload) = fixture();
            assert_eq!(prompt(&root, payload, ""), json!({}));
            cleanup(root);
        }

        #[test]
        fn a_prompt_that_starts_with_an_exclamation_mark() {
            let (root, payload) = fixture();
            assert_eq!(prompt(&root, payload, "!ls Cloudflare D1"), json!({}));
            cleanup(root);
        }

        #[test]
        fn a_prompt_that_starts_with_a_slash() {
            let (root, payload) = fixture();
            assert_eq!(prompt(&root, payload, "/help Cloudflare D1"), json!({}));
            cleanup(root);
        }

        #[test]
        fn a_prompt_without_topic_terms_and_no_earlier_topic() {
            let (root, payload) = fixture();
            assert_eq!(prompt(&root, payload, "error"), json!({}));
            cleanup(root);
        }

        #[test]
        fn a_topic_prompt_without_a_session_id_searches_nothing() {
            let (root, mut payload) = fixture();
            payload.as_object_mut().unwrap().remove("session_id");
            assert_eq!(
                prompt(&root, payload, "Cloudflare D1 migration recall topic"),
                json!({})
            );
            cleanup(root);
        }
    }

    mod render_recall {
        use super::*;
        use anyhow::anyhow;

        fn item(id: &str) -> Value {
            json!({"containerTag":"a","id":id,"title":"Unicode fix","summary":"Fixed UTF-8 boundaries","updatedAt":"2026-11-03T00:00:00Z"})
        }
        fn topic(items: Vec<Value>) -> Value {
            json!({"results":items,"failedContainers":[],"failedDocuments":[],"spaceDiscoveryComplete":true})
        }
        fn render(topic: Result<Value>, recent: Result<Value>, session_only: bool) -> Value {
            let (root, payload) = fixture();
            let response = render_recall(
                "UserPromptSubmit",
                &payload,
                &config(&root),
                topic,
                recent,
                session_only,
            );
            cleanup(root);
            response
        }
        fn context(response: &Value) -> &str {
            text(&response["hookSpecificOutput"]["additionalContext"])
        }

        #[test]
        fn a_space_discovery_failure() {
            let response = render(Err(anyhow!("space discovery failed")), Ok(json!([])), false);
            assert_eq!(
                response,
                json!({"systemMessage":tr("hook.notice.space_discovery")})
            );
        }

        #[test]
        fn any_other_topic_failure() {
            let response = render(Err(anyhow!("boom")), Ok(json!([])), false);
            assert_eq!(
                response,
                json!({"systemMessage":tr("hook.notice.index_unavailable")})
            );
        }

        #[test]
        fn a_recent_task_failure_with_nothing_else() {
            let response = render(Ok(topic(vec![])), Err(anyhow!("boom")), false);
            assert_eq!(
                response,
                json!({"systemMessage":tr("hook.notice.recent_unavailable")})
            );
        }

        #[test]
        fn both_lookups_failing() {
            let response = render(Err(anyhow!("boom")), Err(anyhow!("boom")), false);
            let expected = format!(
                "{}\n{}",
                tr("hook.notice.index_unavailable"),
                tr("hook.notice.recent_unavailable")
            );
            assert_eq!(response, json!({"systemMessage":expected}));
        }

        #[test]
        fn a_failed_container() {
            let mut result = topic(vec![]);
            result["failedContainers"] = json!(["x"]);
            let response = render(Ok(result), Ok(json!([])), false);
            assert_eq!(
                response,
                json!({"systemMessage":tr("hook.notice.partial_spaces")})
            );
        }

        #[test]
        fn a_failed_document() {
            let mut result = topic(vec![]);
            result["failedDocuments"] = json!(["x"]);
            let response = render(Ok(result), Ok(json!([])), false);
            assert_eq!(
                response,
                json!({"systemMessage":tr("hook.notice.partial_spaces")})
            );
        }

        #[test]
        fn an_incomplete_space_discovery() {
            let mut result = topic(vec![]);
            result["spaceDiscoveryComplete"] = json!(false);
            let response = render(Ok(result), Ok(json!([])), false);
            assert_eq!(
                response,
                json!({"systemMessage":tr("hook.notice.partial_spaces")})
            );
        }

        #[test]
        fn a_result_without_the_completeness_flag() {
            let response = render(Ok(json!({"results":[]})), Ok(json!([])), false);
            assert_eq!(response, json!({}));
        }

        #[test]
        fn a_null_topic_and_no_recent_tasks() {
            assert_eq!(render(Ok(Value::Null), Ok(json!([])), true), json!({}));
        }

        #[test]
        fn a_topic_item_is_injected_inside_the_index_tags() {
            let response = render(Ok(topic(vec![item("one")])), Ok(json!([])), false);
            let context = context(&response);
            assert!(context.starts_with("<remnifold-index>\n"));
            assert!(context.ends_with("</remnifold-index>"));
            assert!(context.contains("id=one"));
        }

        #[test]
        fn the_session_prefix_for_a_session_only_recall() {
            assert_ne!(tr("recall.index_prefix_session"), tr("recall.index_prefix"));
            let response = render(Ok(topic(vec![item("one")])), Ok(json!([])), true);
            let expected = format!("<remnifold-index>\n{}", tr("recall.index_prefix_session"));
            assert!(context(&response).starts_with(&expected));
        }

        #[test]
        fn the_general_prefix_for_an_all_scope_recall() {
            let response = render(Ok(topic(vec![item("one")])), Ok(json!([])), false);
            let expected = format!("<remnifold-index>\n{}", tr("recall.index_prefix"));
            assert!(context(&response).starts_with(&expected));
        }

        #[test]
        fn failed_counts_are_added_to_the_suffix() {
            let mut result = topic(vec![item("one")]);
            result["failedContainers"] = json!(["x"]);
            result["failedDocuments"] = json!(["y", "z"]);
            let response = render(Ok(result), Ok(json!([])), false);
            let note = tr_with("recall.incomplete", &[("spaces", "1"), ("documents", "2")]);
            assert!(context(&response).contains(&note));
        }

        #[test]
        fn an_incomplete_discovery_adds_the_space_limit_note() {
            let mut result = topic(vec![item("one")]);
            result["spaceDiscoveryComplete"] = json!(false);
            let response = render(Ok(result), Ok(json!([])), false);
            assert!(context(&response).contains(tr("recall.space_limit")));
        }

        #[test]
        fn a_complete_discovery_has_no_space_limit_note() {
            let response = render(Ok(topic(vec![item("one")])), Ok(json!([])), false);
            assert!(!context(&response).contains(tr("recall.space_limit")));
        }

        #[test]
        fn notices_are_repeated_inside_the_injected_suffix() {
            let response = render(Ok(topic(vec![item("one")])), Err(anyhow!("boom")), false);
            assert!(context(&response).ends_with(&format!(
                "{}\n</remnifold-index>",
                tr("hook.notice.recent_unavailable")
            )));
        }

        #[test]
        fn a_recent_task_already_shown_as_an_item_is_not_repeated() {
            let response = render(
                Ok(topic(vec![item("one")])),
                Ok(json!([item("one")])),
                false,
            );
            assert!(!context(&response).contains(tr("recall.recent_heading")));
        }

        #[test]
        fn recent_tasks_alone_are_listed_under_their_heading() {
            let recent = item("one");
            let response = render(Ok(topic(vec![])), Ok(json!([recent])), false);
            let expected = format!(
                "{}{}",
                tr("recall.recent_heading"),
                search::format_recent_task(&item("one"))
            );
            assert!(context(&response).contains(&expected));
        }

        #[test]
        fn a_recent_task_beside_a_different_item() {
            let response = render(
                Ok(topic(vec![item("one")])),
                Ok(json!([item("two")])),
                false,
            );
            let expected = format!(
                "{}{}",
                tr("recall.recent_heading"),
                search::format_recent_task(&item("two"))
            );
            assert!(context(&response).contains(&expected));
        }

        #[test]
        fn without_a_session_nothing_is_remembered_between_calls() {
            let (root, mut payload) = fixture();
            payload["session_id"] = Value::Null;
            let config = config(&root);
            let render_once = || {
                render_recall(
                    "UserPromptSubmit",
                    &payload,
                    &config,
                    Ok(topic(vec![item("one")])),
                    Ok(json!([])),
                    false,
                )
            };
            let first = render_once();
            let second = render_once();
            assert_eq!(context(&first), context(&second));
            assert!(context(&second).contains("id=one"));
            cleanup(root);
        }

        #[test]
        fn an_item_shown_before_is_not_shown_again_but_a_new_one_is() {
            let (root, payload) = fixture();
            let config = config(&root);
            let render_with = |ids: &[&str]| {
                let items = ids.iter().map(|id| item(id)).collect();
                render_recall(
                    "UserPromptSubmit",
                    &payload,
                    &config,
                    Ok(topic(items)),
                    Ok(json!([])),
                    false,
                )
            };
            render_with(&["one"]);
            let second = render_with(&["one", "two"]);
            assert!(!context(&second).contains("id=one"));
            assert!(context(&second).contains("id=two"));
            cleanup(root);
        }
    }
}
