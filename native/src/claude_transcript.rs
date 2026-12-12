//! Claude Code の会話記録(JSONL)から、Codex と同じ「依頼と最終回答」のターンを取り出す。
//!
//! Claude Code の記録は Codex の rollout と形式が異なる。
//! - 行の種類は `type`（user / assistant / system / custom-title / attachment など）で判断する。
//!   `message.role` だけで判断すると、API要求の写し(`api-request-blob`)や
//!   キュー操作(`queue-operation`)の重複行まで拾ってしまうため使わない。
//! - 1つのアシスタント応答はブロックごとに別行へ分かれる。同じ `message.id` の text
//!   ブロックは連結し、新しい応答が来たら上書きして「最後の応答＝最終回答」を残す。
//! - 人の依頼以外の user 行（ツール結果、バックグラウンド通知、メタ、要約）は依頼にしない。
//!   バックグラウンド通知の後に続く回答は、保存済みターンの本文を変えないよう
//!   固定ラベルの「続き」ターンとして分ける（同じターンの本文が変わると捕捉IDが分裂する）。
//! - 再開・分岐で写された別セッションの履歴は、`sessionId` が一致しない行として除外する。
use crate::capture::{Transcript, Turn, clean_user_request, sanitize_text};
use crate::common::text;
use crate::session_events::{EventKind, QaPair, SessionEvent};
use anyhow::Result;
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    fs,
    io::{BufRead, BufReader},
    path::Path,
};

/// バックグラウンド通知の後に続いた回答を収めるターンの依頼欄。通知本文は保存しない。
pub const CONTINUATION_LABEL: &str = "(Continuation after a background notification)";

/// Claude Code の記録として読めるときだけ、Codex の session_meta 相当のメタ情報を返す。
/// 指定セッションの user / assistant 行が1つも無ければ None。
pub fn read_meta(path: &Path, session: &str) -> Result<Option<Value>> {
    if session.trim().is_empty() {
        return Ok(None);
    }
    for line in BufReader::new(fs::File::open(path)?).lines() {
        let line = line?;
        if !line.contains("\"sessionId\"") {
            continue;
        }
        let Ok(row) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if !matches!(text(&row["type"]), "user" | "assistant")
            || text(&row["sessionId"]) != session
            || row["isSidechain"] == true
        {
            continue;
        }
        return Ok(Some(json!({
            "id": session,
            "rootSessionId": session,
            "parentThreadId": "",
            "agentRole": "",
            "timestamp": text(&row["timestamp"]),
            "isSubagent": false,
            "cwd": text(&row["cwd"]),
            "format": "claude",
        })));
    }
    Ok(None)
}

/// 人が入力した依頼か、通知などの自動入力か、無視すべき行かの分類。
enum UserRow {
    Human(String),
    Notification,
    Ignore,
}

/// スラッシュコマンドとローカルコマンド出力の包み。依頼本文として残さない。
fn is_command_wrapper(trimmed: &str) -> bool {
    trimmed.starts_with("<command-name>")
        || trimmed.starts_with("<command-message>")
        || trimmed.starts_with("<local-command-")
        || trimmed.starts_with("Caveat: The messages below were generated")
}

fn text_of_content(content: &Value, separator: &str) -> String {
    match (content.as_str(), content.as_array()) {
        (Some(s), _) => s.to_string(),
        (_, Some(blocks)) => blocks
            .iter()
            .filter(|b| b["type"] == "text")
            .map(|b| text(&b["text"]))
            .collect::<Vec<_>>()
            .join(separator),
        _ => String::new(),
    }
}

/// ターンの構築とは独立に、圧縮要約・途中の発言・質問回答を同じ走査で集める。
#[derive(Default)]
struct EventCollector {
    events: Vec<SessionEvent>,
    seen: HashSet<(EventKind, String)>,
    question_tool_ids: HashSet<String>,
    /// 人の依頼文 → その発言の時刻（秒）。時刻が読めない発言は入れない。
    human_requests: HashMap<String, Vec<i64>>,
}

/// 同じ依頼文が、途中発言の前後この秒数以内にある人の行なら、同一発言の写しとみなす。
const DUPLICATE_WINDOW_SECS: i64 = 60;

/// `YYYY-MM-DDTHH:MM:SS[.fff](Z|±HH:MM|±HHMM)` を UNIX 秒にする。読めなければ None。
fn epoch_secs(ts: &str) -> Option<i64> {
    let b = ts.as_bytes();
    if !ts.is_ascii() || b.len() < 19 || !matches!(b[10], b'T' | b' ') {
        return None;
    }
    if [(4, b'-'), (7, b'-'), (13, b':'), (16, b':')]
        .iter()
        .any(|&(i, c)| b[i] != c)
    {
        return None;
    }
    let n = |r: std::ops::Range<usize>| ts[r].parse::<i64>().ok();
    let (y, mo, d) = (n(0..4)?, n(5..7)?, n(8..10)?);
    let (h, mi, s) = (n(11..13)?, n(14..16)?, n(17..19)?);
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) || h > 23 || mi > 59 || s > 60 {
        return None;
    }
    let rest = ts[19..]
        .trim_start_matches('.')
        .trim_start_matches(|c: char| c.is_ascii_digit());
    let offset = match rest.as_bytes().first() {
        None | Some(b'Z') if rest.len() <= 1 => 0,
        Some(sign @ (b'+' | b'-')) => {
            let digits: String = rest[1..].chars().filter(|c| *c != ':').collect();
            if digits.len() != 4 || !digits.bytes().all(|c| c.is_ascii_digit()) {
                return None;
            }
            let secs =
                digits[..2].parse::<i64>().ok()? * 3600 + digits[2..].parse::<i64>().ok()? * 60;
            if *sign == b'+' { secs } else { -secs }
        }
        _ => return None,
    };
    // 暦日 → 1970-01-01 からの日数（Howard Hinnant の days_from_civil）。
    let (y, m) = if mo <= 2 {
        (y - 1, mo + 9)
    } else {
        (y, mo - 3)
    };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * m + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(days * 86_400 + h * 3600 + mi * 60 + s - offset)
}

impl EventCollector {
    fn push(&mut self, kind: EventKind, key: &str, row: &Value, text: String, qa: Vec<QaPair>) {
        if key.is_empty() || !self.seen.insert((kind, key.to_string())) {
            return;
        }
        self.events.push(SessionEvent {
            kind,
            key: key.to_string(),
            timestamp: self::text(&row["timestamp"]).to_string(),
            text,
            qa,
        });
    }

    fn observe(&mut self, row: &Value) {
        if row["isSidechain"] == true {
            return;
        }
        match text(&row["type"]) {
            "user" => self.user(row),
            "assistant" => self.assistant(row),
            "attachment" => self.queued_prompt(row),
            _ => {}
        }
    }

    fn user(&mut self, row: &Value) {
        if row["isCompactSummary"] == true {
            let summary = text_of_content(&row["message"]["content"], "\n");
            self.push(
                EventKind::Compaction,
                text(&row["uuid"]),
                row,
                summary,
                vec![],
            );
            return;
        }
        let answered = row["message"]["content"].as_array().and_then(|blocks| {
            blocks.iter().find(|b| {
                b["type"] == "tool_result"
                    && b["is_error"] != true
                    && self.question_tool_ids.contains(text(&b["tool_use_id"]))
            })
        });
        if let Some(block) = answered {
            let id = text(&block["tool_use_id"]).to_string();
            let qa = question_answers(&row["toolUseResult"]);
            if !qa.is_empty() {
                self.push(EventKind::Answer, &id, row, String::new(), qa);
            }
            return;
        }
        if let UserRow::Human(raw) = classify_user(row) {
            let request = clean_user_request(&raw);
            if let (false, Some(at)) = (request.is_empty(), epoch_secs(text(&row["timestamp"]))) {
                self.human_requests.entry(request).or_default().push(at);
            }
        }
    }

    fn assistant(&mut self, row: &Value) {
        let Some(blocks) = row["message"]["content"].as_array() else {
            return;
        };
        for block in blocks {
            if block["type"] == "tool_use" && block["name"] == "AskUserQuestion" {
                self.question_tool_ids
                    .insert(text(&block["id"]).to_string());
            }
        }
    }

    fn queued_prompt(&mut self, row: &Value) {
        let a = &row["attachment"];
        if a["type"] != "queued_command"
            || a["commandMode"] != "prompt"
            || a["origin"]["kind"] != "human"
        {
            return;
        }
        let raw = text_of_content(&a["prompt"], "\n");
        if is_command_wrapper(raw.trim_start()) {
            return;
        }
        let request = clean_user_request(&raw);
        if !request.is_empty() {
            self.push(EventKind::Message, text(&row["uuid"]), row, request, vec![]);
        }
    }

    /// 保存済みターンと同じ依頼文（前後60秒以内の同文の人の行がある発言）は捨て、秘密値を伏せ、空のイベントを除く。
    fn finish(self, secrets: &[&str]) -> Vec<SessionEvent> {
        let mut redactions = 0;
        let mut clean = |s: &str| {
            sanitize_text(s, secrets, &mut redactions)
                .trim()
                .to_string()
        };
        let human = self.human_requests;
        self.events
            .into_iter()
            .filter(|e| {
                let near = |at: i64| {
                    epoch_secs(&e.timestamp)
                        .is_some_and(|t| (t - at).abs() <= DUPLICATE_WINDOW_SECS)
                };
                !(e.kind == EventKind::Message
                    && human
                        .get(&e.text)
                        .is_some_and(|times| times.iter().any(|&at| near(at))))
            })
            .map(|mut e| {
                e.text = clean(&e.text);
                for p in &mut e.qa {
                    p.question = clean(&p.question);
                    p.header = clean(&p.header);
                    p.answer = clean(&p.answer);
                    p.labels = p.labels.iter().map(|l| clean(l)).collect();
                }
                e.qa.retain(|p| !p.question.is_empty() && !p.answer.is_empty());
                e
            })
            .filter(|e| match e.kind {
                EventKind::Answer => !e.qa.is_empty(),
                _ => !e.text.is_empty(),
            })
            .collect()
    }
}

/// `toolUseResult` が `{questions:[…], answers:{質問文: 回答}}` の形のときだけ質問と回答を取り出す。
fn question_answers(result: &Value) -> Vec<QaPair> {
    let (Some(questions), Some(answers)) = (
        result["questions"].as_array(),
        result["answers"].as_object(),
    ) else {
        return vec![];
    };
    questions
        .iter()
        .filter_map(|q| {
            let question = text(&q["question"]);
            let answer = answers.get(question)?.as_str()?;
            Some(QaPair {
                question: question.to_string(),
                header: text(&q["header"]).to_string(),
                answer: answer.to_string(),
                labels: q["options"]
                    .as_array()
                    .map(|o| o.iter().map(|o| text(&o["label"]).to_string()).collect())
                    .unwrap_or_default(),
            })
        })
        .collect()
}

fn classify_user(row: &Value) -> UserRow {
    if row["isMeta"] == true || row["isCompactSummary"] == true || row["isSidechain"] == true {
        return UserRow::Ignore;
    }
    let content = &row["message"]["content"];
    let raw = if let Some(s) = content.as_str() {
        s.to_string()
    } else if let Some(blocks) = content.as_array() {
        // ツール結果を含む行はモデルへの返却であり、人の依頼ではない。
        if blocks.iter().any(|b| b["type"] == "tool_result") {
            return UserRow::Ignore;
        }
        blocks
            .iter()
            .filter(|b| b["type"] == "text")
            .map(|b| text(&b["text"]))
            .collect::<Vec<_>>()
            .join("\n")
    } else {
        return UserRow::Ignore;
    };
    let trimmed = raw.trim_start();
    if is_command_wrapper(trimmed) {
        return UserRow::Ignore;
    }
    match row["origin"]["kind"].as_str() {
        Some("human") => UserRow::Human(raw),
        Some(_) => UserRow::Notification,
        // origin の無い旧形式では、既知の自動入力の包みで判断する。
        None if trimmed.starts_with("<task-notification>")
            || trimmed.starts_with("<system-reminder>") =>
        {
            UserRow::Notification
        }
        None => UserRow::Human(raw),
    }
}

/// 指定セッションの行だけからターンを組み立てる。最新のカスタムタイトルも返す。
pub fn parse(path: &Path, session: &str, secrets: &[&str]) -> Result<(Transcript, String)> {
    parse_reader(BufReader::new(fs::File::open(path)?), session, secrets)
}

pub(crate) fn parse_reader(
    reader: impl BufRead,
    session: &str,
    secrets: &[&str],
) -> Result<(Transcript, String)> {
    let (transcript, title, _) = parse_reader_with_events(reader, session, secrets)?;
    Ok((transcript, title))
}

/// `parse` と同じ走査で、圧縮要約・途中の発言・質問回答のイベントも返す。
/// `Transcript` のターンは `parse` と同一で、イベントの有無に影響されない。
pub fn parse_with_events(
    path: &Path,
    session: &str,
    secrets: &[&str],
) -> Result<(Transcript, String, Vec<SessionEvent>)> {
    parse_reader_with_events(BufReader::new(fs::File::open(path)?), session, secrets)
}

pub(crate) fn parse_reader_with_events(
    reader: impl BufRead,
    session: &str,
    secrets: &[&str],
) -> Result<(Transcript, String, Vec<SessionEvent>)> {
    let mut events = EventCollector::default();
    let mut turns: Vec<Turn> = vec![];
    let mut title = String::new();
    // 直前に回答へ取り込んだアシスタント応答のID。同じIDの続きは連結する。
    let mut current_message: Option<String> = None;
    for line in reader.lines() {
        let line = line?;
        let Ok(row) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if text(&row["sessionId"]) != session {
            continue;
        }
        events.observe(&row);
        match text(&row["type"]) {
            "custom-title" => {
                let value = text(&row["customTitle"]).trim();
                if !value.is_empty() {
                    title = value.to_string();
                }
            }
            "user" => match classify_user(&row) {
                UserRow::Human(raw) => {
                    let request = clean_user_request(&raw);
                    if request.is_empty() {
                        continue;
                    }
                    current_message = None;
                    if let Some(turn) = turns.last_mut().filter(|t| t.assistant.is_empty()) {
                        // 回答前に重ねて送られた依頼は同じターンへまとめる（Codex と同じ扱い）。
                        if turn.user != CONTINUATION_LABEL {
                            turn.user.push_str("\n\n");
                            turn.user.push_str(&request);
                            continue;
                        }
                        turn.user = request;
                        turn.source_timestamp = text(&row["timestamp"]).to_string();
                        continue;
                    }
                    turns.push(Turn {
                        user: request,
                        assistant: String::new(),
                        source_timestamp: text(&row["timestamp"]).to_string(),
                    });
                }
                UserRow::Notification => {
                    current_message = None;
                    // 回答済みのターンは閉じ、以降の回答は「続き」ターンへ入れる。
                    if turns.last().is_some_and(|t| !t.assistant.is_empty()) {
                        turns.push(Turn {
                            user: CONTINUATION_LABEL.to_string(),
                            assistant: String::new(),
                            source_timestamp: text(&row["timestamp"]).to_string(),
                        });
                    }
                }
                UserRow::Ignore => {}
            },
            "assistant" if row["isSidechain"] != true => {
                let Some(blocks) = row["message"]["content"].as_array() else {
                    continue;
                };
                // 思考・ツール呼び出し・ツール結果は保存せず、text ブロックだけを回答にする。
                let body = blocks
                    .iter()
                    .filter(|b| b["type"] == "text")
                    .map(|b| text(&b["text"]))
                    .filter(|s| !s.trim().is_empty())
                    .collect::<Vec<_>>()
                    .join("\n");
                if body.trim().is_empty() {
                    continue;
                }
                let Some(turn) = turns.last_mut() else {
                    continue;
                };
                let id = text(&row["message"]["id"]).to_string();
                if !id.is_empty() && current_message.as_deref() == Some(id.as_str()) {
                    turn.assistant.push('\n');
                    turn.assistant.push_str(&body);
                } else {
                    turn.assistant = body;
                    current_message = (!id.is_empty()).then_some(id);
                }
                if turn.source_timestamp.is_empty() {
                    turn.source_timestamp = text(&row["timestamp"]).to_string();
                }
            }
            _ => {}
        }
    }
    // 回答の無いターン（中断・続き未回答）は保存しない。秘匿値の伏せ字化は最後にまとめて行う。
    let mut redactions = 0;
    let turns = turns
        .into_iter()
        .filter(|t| !t.assistant.trim().is_empty())
        .map(|t| Turn {
            user: sanitize_text(&t.user, secrets, &mut redactions),
            assistant: sanitize_text(&t.assistant, secrets, &mut redactions),
            source_timestamp: t.source_timestamp,
        })
        .filter(|t| !t.user.is_empty() && !t.assistant.is_empty())
        .collect();
    let title = sanitize_text(&title, secrets, &mut redactions);
    let events = events.finish(secrets);
    Ok((Transcript { turns, redactions }, title, events))
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: &str = "claude-session";

    fn row(value: Value) -> String {
        format!("{value}\n")
    }
    fn human(text: &str) -> String {
        row(
            json!({"type":"user","sessionId":S,"cwd":"D:\\work","timestamp":"2026-11-12T00:00:00Z","origin":{"kind":"human"},"message":{"role":"user","content":text}}),
        )
    }
    fn say(id: &str, blocks: Value) -> String {
        row(
            json!({"type":"assistant","sessionId":S,"timestamp":"2026-11-12T00:00:01Z","message":{"id":id,"role":"assistant","content":blocks}}),
        )
    }
    fn parse_str(input: &str) -> (Transcript, String) {
        parse_reader(input.as_bytes(), S, &["sk-secret-value"]).unwrap()
    }

    fn fixture() -> String {
        [
            row(json!({"type":"queue-operation","operation":"enqueue","sessionId":S,"content":"依頼A"})),
            human("依頼A"),
            row(json!({"type":"api-request-blob","sessionId":S,"message":{"role":"user","content":[{"type":"text","text":"重複した要求"}]}})),
            row(json!({"type":"attachment","sessionId":S,"attachment":{"content":"<remnifold-index>注入</remnifold-index>"}})),
            say("m1", json!([{"type":"thinking","thinking":"内部思考"}])),
            say("m1", json!([{"type":"text","text":"途中経過"}])),
            say("m1", json!([{"type":"tool_use","name":"Bash","input":{"command":"ls"}}])),
            row(json!({"type":"user","sessionId":S,"message":{"role":"user","content":[{"type":"tool_result","content":"ツール出力"}]}})),
            say("m2", json!([{"type":"text","text":"最終回答1"}])),
            say("m2", json!([{"type":"text","text":"最終回答2 sk-secret-value"}])),
            row(json!({"type":"api-request-blob","sessionId":S,"message":{"role":"assistant","content":[{"type":"text","text":"重複した回答"}]}})),
            row(json!({"type":"user","sessionId":S,"isMeta":true,"message":{"role":"user","content":"メタ"}})),
            row(json!({"type":"user","sessionId":S,"isSidechain":true,"message":{"role":"user","content":"サブエージェント"}})),
            row(json!({"type":"user","sessionId":"other-session","origin":{"kind":"human"},"message":{"role":"user","content":"別セッションの写し"}})),
            row(json!({"type":"custom-title","customTitle":"古いタイトル","sessionId":S})),
            row(json!({"type":"custom-title","customTitle":"新しいタイトル","sessionId":S})),
        ]
        .concat()
    }

    mod fixture_extraction {
        use super::*;

        #[test]
        fn the_last_custom_title_wins() {
            assert_eq!(parse_str(&fixture()).1, "新しいタイトル");
        }

        #[test]
        fn only_the_human_request_with_an_answer_becomes_a_turn() {
            let turns: Vec<_> = parse_str(&fixture())
                .0
                .turns
                .into_iter()
                .map(|t| t.user)
                .collect();
            assert_eq!(turns, vec!["依頼A"]);
        }

        #[test]
        fn the_answer_joins_the_text_blocks_of_the_last_message() {
            let turn = parse_str(&fixture()).0.turns.remove(0);
            assert_eq!(turn.assistant, "最終回答1\n最終回答2 [REDACTED]");
        }

        #[test]
        fn a_known_secret_is_counted_once() {
            assert_eq!(parse_str(&fixture()).0.redactions, 1);
        }

        #[test]
        fn internal_rows_never_reach_the_turn() {
            let turn = parse_str(&fixture()).0.turns.remove(0);
            let leaked: Vec<_> = [
                "内部思考",
                "途中経過",
                "ツール出力",
                "重複",
                "メタ",
                "サブエージェント",
                "別セッション",
                "注入",
            ]
            .into_iter()
            .filter(|l| turn.user.contains(l) || turn.assistant.contains(l))
            .collect();
            assert_eq!(leaked, Vec::<&str>::new());
        }
    }

    mod notification_continuation {
        use super::*;

        fn appended() -> Vec<Turn> {
            let input = format!(
                "{}{}{}{}{}",
                fixture(),
                row(
                    json!({"type":"user","sessionId":S,"origin":{"kind":"task-notification"},"message":{"role":"user","content":"<task-notification>C:/private/path toolu_1</task-notification>"}})
                ),
                say("m3", json!([{"type":"text","text":"通知後の報告"}])),
                human("依頼B"),
                say("m4", json!([{"type":"text","text":"回答B"}])),
            );
            parse_str(&input).0.turns
        }

        fn pair(t: &Turn) -> (&str, &str) {
            (t.user.as_str(), t.assistant.as_str())
        }

        #[test]
        fn the_saved_turn_is_unchanged() {
            let before = parse_str(&fixture()).0.turns;
            let after = appended();
            assert_eq!(pair(&after[0]), pair(&before[0]));
        }

        #[test]
        fn there_are_three_turns() {
            assert_eq!(appended().len(), 3);
        }

        #[test]
        fn a_notification_becomes_a_continuation_turn() {
            let turns = appended();
            assert_eq!(pair(&turns[1]), (CONTINUATION_LABEL, "通知後の報告"));
        }

        #[test]
        fn the_next_human_request_is_a_normal_turn() {
            let turns = appended();
            assert_eq!(pair(&turns[2]), ("依頼B", "回答B"));
        }
    }

    mod legacy_rows {
        use super::*;

        fn turns() -> Vec<Turn> {
            legacy_turns()
        }

        #[test]
        fn there_are_two_turns() {
            assert_eq!(turns().len(), 2);
        }

        #[test]
        fn a_row_without_origin_is_a_human_request() {
            assert_eq!(turns()[0].user, "旧形式の依頼");
        }

        #[test]
        fn a_compact_summary_starts_a_continuation_turn() {
            let t = &turns()[1];
            assert_eq!((t.user.as_str(), t.assistant.as_str()), (CONTINUATION_LABEL, "続き"));
        }
    }

    fn legacy_turns() -> Vec<Turn> {
        let input = [
            row(json!({"type":"user","sessionId":S,"message":{"role":"user","content":"旧形式の依頼"}})),
            say("a", json!([{"type":"text","text":"旧形式の回答"}])),
            row(json!({"type":"user","sessionId":S,"message":{"role":"user","content":"<task-notification>done</task-notification>"}})),
            row(json!({"type":"user","sessionId":S,"origin":{"kind":"human"},"message":{"role":"user","content":"<command-name>/clear</command-name>"}})),
            row(json!({"type":"user","sessionId":S,"isCompactSummary":true,"message":{"role":"user","content":"This session is being continued"}})),
            say("b", json!([{"type":"text","text":"続き"}])),
        ]
        .concat();
        parse_str(&input).0.turns
    }

    fn with_events(input: &str) -> (Transcript, Vec<SessionEvent>) {
        let (t, _, e) =
            parse_reader_with_events(input.as_bytes(), S, &["sk-secret-value"]).unwrap();
        (t, e)
    }
    fn queued(uuid: &str, prompt: Value, origin: Value, mode: &str) -> String {
        let mut attachment = json!({"type":"queued_command","commandMode":mode,"prompt":prompt});
        if !origin.is_null() {
            attachment["origin"] = origin;
        }
        row(
            json!({"type":"attachment","sessionId":S,"uuid":uuid,"timestamp":"2026-11-12T00:00:05Z","attachment":attachment}),
        )
    }
    fn compact(uuid: &str, content: Value) -> String {
        row(
            json!({"type":"user","sessionId":S,"uuid":uuid,"isCompactSummary":true,"timestamp":"2026-11-12T00:00:04Z","message":{"role":"user","content":content}}),
        )
    }
    fn ask(id: &str) -> String {
        say(
            "ma",
            json!([{"type":"tool_use","id":id,"name":"AskUserQuestion","input":{}}]),
        )
    }
    fn answered(id: &str, result: Value, is_error: bool) -> String {
        row(
            json!({"type":"user","sessionId":S,"timestamp":"2026-11-12T00:00:06Z","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":id,"is_error":is_error,"content":"x"}]},"toolUseResult":result}),
        )
    }
    fn good_result() -> Value {
        json!({"questions":[{"question":"方式は？","header":"方式","options":[{"label":"A"},{"label":"B"}]}],"answers":{"方式は？":"A"}})
    }
    fn event_rows() -> String {
        [
            compact("c1", json!("継続の要約 sk-secret-value")),
            compact("c1", json!("同じ uuid の写し")),
            queued("q1", json!([{"type":"text","text":"途中の発言"},{"type":"text","text":"二行目"}]), json!({"kind":"human"}), "prompt"),
            queued("q1", json!("重複"), json!({"kind":"human"}), "prompt"),
            queued("q2", json!("peer"), json!({"kind":"peer"}), "prompt"),
            queued("q3", json!("origin なし"), Value::Null, "prompt"),
            queued("q4", json!("<command-name>/x</command-name>"), json!({"kind":"human"}), "prompt"),
            queued("q5", json!("bash"), json!({"kind":"human"}), "bash"),
            queued("q6", json!("<task-notification>x</task-notification>"), json!({"kind":"task-notification"}), "prompt"),
            queued("q7", json!("依頼A"), json!({"kind":"human"}), "prompt"),
            ask("toolu_ok"),
            answered("toolu_ok", good_result(), false),
            answered("toolu_ok", good_result(), false),
            ask("toolu_err"),
            answered("toolu_err", good_result(), true),
            ask("toolu_str"),
            answered("toolu_str", json!("Your questions have been answered"), false),
            answered("toolu_unknown", good_result(), false),
            row(json!({"type":"user","sessionId":S,"isSidechain":true,"uuid":"c9","isCompactSummary":true,"message":{"role":"user","content":"sub"}})),
            row(json!({"type":"user","sessionId":"other","uuid":"c8","isCompactSummary":true,"message":{"role":"user","content":"他"}})),
        ]
        .concat()
    }

    mod event_rows_with_turns {
        use super::*;

        fn mixed() -> String {
            [event_rows(), fixture()].concat()
        }

        fn interleaved() -> String {
            let base = fixture();
            format!(
                "{}{}{}",
                &base[..base.find('\n').unwrap() + 1],
                event_rows(),
                &base[base.find('\n').unwrap() + 1..]
            )
        }

        fn triples(t: &Transcript) -> Vec<(String, String, String)> {
            t.turns
                .iter()
                .map(|t| (t.user.clone(), t.assistant.clone(), t.source_timestamp.clone()))
                .collect()
        }

        #[test]
        fn events_before_the_turns_leave_them_identical() {
            assert_eq!(triples(&with_events(&mixed()).0), triples(&parse_str(&fixture()).0));
        }

        #[test]
        fn events_between_the_rows_leave_the_turns_identical() {
            assert_eq!(
                triples(&with_events(&interleaved()).0),
                triples(&parse_str(&fixture()).0)
            );
        }

        #[test]
        fn the_plain_parser_ignores_event_rows() {
            assert_eq!(triples(&parse_str(&mixed()).0), triples(&parse_str(&fixture()).0));
        }

        #[test]
        fn only_valid_events_are_kept_in_order() {
            let keys: Vec<_> = with_events(&mixed())
                .1
                .iter()
                .map(|e| (e.kind.as_str().to_owned(), e.key.clone()))
                .collect();
            assert_eq!(
                keys,
                [
                    ("compaction".to_owned(), "c1".to_owned()),
                    ("message".to_owned(), "q1".to_owned()),
                    ("answer".to_owned(), "toolu_ok".to_owned())
                ]
            );
        }

        #[test]
        fn a_compaction_summary_has_its_secret_redacted() {
            assert_eq!(with_events(&mixed()).1[0].text, "継続の要約 [REDACTED]");
        }

        #[test]
        fn a_queued_message_joins_its_text_blocks() {
            assert_eq!(with_events(&mixed()).1[1].text, "途中の発言\n二行目");
        }

        #[test]
        fn an_answer_keeps_the_option_labels() {
            assert_eq!(with_events(&mixed()).1[2].qa[0].labels, ["A", "B"]);
        }

        #[test]
        fn an_answer_keeps_the_chosen_answer() {
            assert_eq!(with_events(&mixed()).1[2].qa[0].answer, "A");
        }
    }

    fn human_at(text: &str, ts: &str) -> String {
        row(
            json!({"type":"user","sessionId":S,"timestamp":ts,"origin":{"kind":"human"},"message":{"role":"user","content":text}}),
        )
    }
    fn queued_at(uuid: &str, text: &str, ts: &str) -> String {
        row(
            json!({"type":"attachment","sessionId":S,"uuid":uuid,"timestamp":ts,"attachment":{"type":"queued_command","commandMode":"prompt","prompt":text,"origin":{"kind":"human"}}}),
        )
    }

    #[test]
    fn an_identical_mid_turn_message_is_dropped_only_near_the_human_row() {
        let input = [
            human_at("続けて", "2026-11-12T00:00:00Z"),
            queued_at("near", "続けて", "2026-11-12T00:00:30Z"),
            queued_at("before", "続けて", "2026-11-11T23:59:30+00:00"),
            queued_at("far", "続けて", "2026-11-12T00:05:00Z"),
            queued_at("unreadable", "続けて", "???"),
            queued_at("other", "別の依頼", "2026-11-12T00:00:10Z"),
        ]
        .concat();
        let (_, events) = with_events(&input);
        let keys: Vec<_> = events.iter().map(|e| e.key.as_str()).collect();
        assert_eq!(keys, ["far", "unreadable", "other"]);
    }

    #[test]
    fn a_mid_turn_message_within_a_second_across_offsets_is_dropped() {
        let adjacent = [
            human_at("続けて", "2026-11-12T09:00:00+09:00"),
            queued_at("same", "続けて", "2026-11-12T00:00:00.500Z"),
        ]
        .concat();
        assert!(with_events(&adjacent).1.is_empty());
    }

    mod meta_of_a_session_file {
        use super::*;

        fn meta_for(session: &str) -> Option<Value> {
            let dir = std::env::temp_dir()
                .join(format!("remnifold-claude-meta-{}", uuid::Uuid::new_v4()));
            fs::create_dir_all(&dir).unwrap();
            let path = dir.join("t.jsonl");
            fs::write(&path, fixture()).unwrap();
            let meta = read_meta(&path, session).unwrap();
            fs::remove_dir_all(&dir).unwrap();
            meta
        }

        #[test]
        fn the_cwd_comes_from_the_matching_row() {
            assert_eq!(meta_for(S).unwrap()["cwd"], "D:\\work");
        }

        #[test]
        fn the_format_is_claude() {
            assert_eq!(meta_for(S).unwrap()["format"], "claude");
        }

        #[test]
        fn another_session_has_no_meta() {
            assert_eq!(meta_for("missing"), None);
        }

        #[test]
        fn an_empty_session_id_has_no_meta() {
            assert_eq!(meta_for(""), None);
        }
    }

    mod epoch_secs {
        use super::*;

        const NOV_12_2026: i64 = 1_794_441_600;

        #[test]
        fn a_utc_timestamp() {
            assert_eq!(epoch_secs("2026-11-12T00:00:00Z"), Some(NOV_12_2026));
        }

        #[test]
        fn the_epoch_itself() {
            assert_eq!(epoch_secs("1970-01-01T00:00:00Z"), Some(0));
        }

        #[test]
        fn one_second_before_the_epoch() {
            assert_eq!(epoch_secs("1969-12-31T23:59:59Z"), Some(-1));
        }

        #[test]
        fn a_leap_day() {
            assert_eq!(epoch_secs("2000-02-29T12:00:00Z"), Some(951_825_600));
        }

        #[test]
        fn a_space_instead_of_the_t() {
            assert_eq!(epoch_secs("2026-11-12 00:00:00Z"), Some(NOV_12_2026));
        }

        #[test]
        fn no_zone_means_utc() {
            assert_eq!(epoch_secs("2026-11-12T00:00:00"), Some(NOV_12_2026));
        }

        #[test]
        fn fractional_seconds_are_ignored() {
            assert_eq!(epoch_secs("2026-11-12T00:00:00.999Z"), Some(NOV_12_2026));
        }

        #[test]
        fn a_positive_offset_with_a_colon() {
            assert_eq!(epoch_secs("2026-11-12T09:00:00+09:00"), Some(NOV_12_2026));
        }

        #[test]
        fn a_positive_offset_without_a_colon() {
            assert_eq!(epoch_secs("2026-11-12T09:00:00+0900"), Some(NOV_12_2026));
        }

        #[test]
        fn a_negative_offset() {
            assert_eq!(epoch_secs("2026-11-11T19:00:00-05:00"), Some(NOV_12_2026));
        }

        #[test]
        fn a_leap_second_is_accepted() {
            assert_eq!(epoch_secs("2026-11-12T00:00:60Z"), Some(NOV_12_2026 + 60));
        }

        #[test]
        fn an_empty_string() {
            assert_eq!(epoch_secs(""), None);
        }

        #[test]
        fn a_date_without_a_time() {
            assert_eq!(epoch_secs("2026-11-12"), None);
        }

        #[test]
        fn another_separator_between_date_and_time() {
            assert_eq!(epoch_secs("2026-11-12X00:00:00Z"), None);
        }

        #[test]
        fn slashes_in_the_date() {
            assert_eq!(epoch_secs("2026/11/12T00:00:00Z"), None);
        }

        #[test]
        fn month_zero() {
            assert_eq!(epoch_secs("2026-00-12T00:00:00Z"), None);
        }

        #[test]
        fn month_thirteen() {
            assert_eq!(epoch_secs("2026-13-12T00:00:00Z"), None);
        }

        #[test]
        fn day_zero() {
            assert_eq!(epoch_secs("2026-11-00T00:00:00Z"), None);
        }

        #[test]
        fn day_thirty_two() {
            assert_eq!(epoch_secs("2026-11-32T00:00:00Z"), None);
        }

        #[test]
        fn a_leap_year_not_divisible_by_four_hundred_has_a_leap_day() {
            assert_eq!(
                epoch_secs("2024-03-01T00:00:00Z").unwrap()
                    - epoch_secs("2024-02-28T00:00:00Z").unwrap(),
                2 * 86_400
            );
        }

        #[test]
        fn an_hour_of_twenty_four() {
            assert_eq!(epoch_secs("2026-11-12T24:00:00Z"), None);
        }

        #[test]
        fn a_minute_of_sixty() {
            assert_eq!(epoch_secs("2026-11-12T00:60:00Z"), None);
        }

        #[test]
        fn a_second_of_sixty_one() {
            assert_eq!(epoch_secs("2026-11-12T00:00:61Z"), None);
        }

        #[test]
        fn an_offset_with_too_few_digits() {
            assert_eq!(epoch_secs("2026-11-12T00:00:00+09"), None);
        }

        #[test]
        fn an_offset_with_non_digits() {
            assert_eq!(epoch_secs("2026-11-12T00:00:00+0x:00"), None);
        }

        #[test]
        fn text_after_the_zone_letter() {
            assert_eq!(epoch_secs("2026-11-12T00:00:00Zx"), None);
        }

        #[test]
        fn full_width_digits() {
            assert_eq!(epoch_secs("２026-11-12T00:00:00Z"), None);
        }
    }

    mod classify_user {
        use super::*;

        fn user(content: Value) -> Value {
            json!({"type":"user","message":{"content":content}})
        }
        fn with(mut row: Value, key: &str, value: Value) -> Value {
            row[key] = value;
            row
        }

        #[test]
        fn a_meta_row_is_ignored() {
            assert!(matches!(classify_user(&with(user(json!("x")), "isMeta", json!(true))), UserRow::Ignore));
        }

        #[test]
        fn a_compact_summary_is_ignored() {
            assert!(matches!(classify_user(&with(user(json!("x")), "isCompactSummary", json!(true))), UserRow::Ignore));
        }

        #[test]
        fn a_sidechain_row_is_ignored() {
            assert!(matches!(classify_user(&with(user(json!("x")), "isSidechain", json!(true))), UserRow::Ignore));
        }

        #[test]
        fn a_row_with_a_tool_result_is_ignored() {
            let row = user(json!([{"type":"text","text":"x"},{"type":"tool_result","content":"y"}]));
            assert!(matches!(classify_user(&row), UserRow::Ignore));
        }

        #[test]
        fn content_that_is_neither_text_nor_blocks_is_ignored() {
            assert!(matches!(classify_user(&user(json!(5))), UserRow::Ignore));
        }

        #[test]
        fn a_command_wrapper_is_ignored_even_from_a_human() {
            let row = with(user(json!("<command-name>/clear</command-name>")), "origin", json!({"kind":"human"}));
            assert!(matches!(classify_user(&row), UserRow::Ignore));
        }

        #[test]
        fn a_human_origin_keeps_the_raw_text() {
            let row = with(user(json!("  依頼 ")), "origin", json!({"kind":"human"}));
            assert!(matches!(classify_user(&row), UserRow::Human(raw) if raw == "  依頼 "));
        }

        #[test]
        fn text_blocks_are_joined_with_newlines() {
            let row = with(
                user(json!([{"type":"text","text":"a"},{"type":"image"},{"type":"text","text":"b"}])),
                "origin",
                json!({"kind":"human"}),
            );
            assert!(matches!(classify_user(&row), UserRow::Human(raw) if raw == "a\nb"));
        }

        #[test]
        fn another_origin_is_a_notification() {
            let row = with(user(json!("done")), "origin", json!({"kind":"task-notification"}));
            assert!(matches!(classify_user(&row), UserRow::Notification));
        }

        #[test]
        fn a_legacy_task_notification_wrapper_is_a_notification() {
            assert!(matches!(classify_user(&user(json!("<task-notification>x</task-notification>"))), UserRow::Notification));
        }

        #[test]
        fn a_legacy_system_reminder_wrapper_is_a_notification() {
            assert!(matches!(classify_user(&user(json!(" <system-reminder>x</system-reminder>"))), UserRow::Notification));
        }

        #[test]
        fn a_legacy_row_without_origin_is_a_human_request() {
            assert!(matches!(classify_user(&user(json!("依頼"))), UserRow::Human(raw) if raw == "依頼"));
        }
    }

    mod user_rows_in_the_collector {
        use super::*;

        fn row(value: Value) -> Value {
            value
        }

        #[test]
        fn a_compaction_summary_becomes_an_event_keyed_by_uuid() {
            let mut c = EventCollector::default();
            c.user(&row(json!({"isCompactSummary":true,"uuid":"u1","timestamp":"t","message":{"content":[{"type":"text","text":"a"},{"type":"text","text":"b"}]}})));
            assert_eq!(
                (c.events[0].kind, c.events[0].key.as_str(), c.events[0].text.as_str()),
                (EventKind::Compaction, "u1", "a\nb")
            );
        }

        #[test]
        fn a_compaction_summary_without_a_uuid_is_dropped() {
            let mut c = EventCollector::default();
            c.user(&row(json!({"isCompactSummary":true,"message":{"content":"x"}})));
            assert!(c.events.is_empty());
        }

        #[test]
        fn an_answer_to_a_known_question_becomes_an_event() {
            let mut c = EventCollector::default();
            c.question_tool_ids.insert("t1".into());
            c.user(&row(json!({"message":{"content":[{"type":"tool_result","tool_use_id":"t1"}]},"toolUseResult":good_result()})));
            assert_eq!((c.events[0].kind, c.events[0].key.as_str()), (EventKind::Answer, "t1"));
        }

        #[test]
        fn an_answer_event_carries_the_chosen_answer() {
            let mut c = EventCollector::default();
            c.question_tool_ids.insert("t1".into());
            c.user(&row(json!({"message":{"content":[{"type":"tool_result","tool_use_id":"t1"}]},"toolUseResult":good_result()})));
            assert_eq!(c.events[0].qa[0].answer, "A");
        }

        #[test]
        fn an_errored_answer_is_not_an_event() {
            let mut c = EventCollector::default();
            c.question_tool_ids.insert("t1".into());
            c.user(&row(json!({"message":{"content":[{"type":"tool_result","tool_use_id":"t1","is_error":true}]},"toolUseResult":good_result()})));
            assert!(c.events.is_empty());
        }

        #[test]
        fn an_answer_to_an_unknown_tool_is_not_an_event() {
            let mut c = EventCollector::default();
            c.user(&row(json!({"message":{"content":[{"type":"tool_result","tool_use_id":"zz"}]},"toolUseResult":good_result()})));
            assert!(c.events.is_empty());
        }

        #[test]
        fn an_answer_without_question_data_is_not_an_event() {
            let mut c = EventCollector::default();
            c.question_tool_ids.insert("t1".into());
            c.user(&row(json!({"message":{"content":[{"type":"tool_result","tool_use_id":"t1"}]},"toolUseResult":"text"})));
            assert!(c.events.is_empty());
        }

        #[test]
        fn a_human_request_is_remembered_with_its_time() {
            let mut c = EventCollector::default();
            c.user(&row(json!({"origin":{"kind":"human"},"timestamp":"2026-11-12T00:00:00Z","message":{"content":"依頼"}})));
            assert_eq!(c.human_requests["依頼"], vec![1_794_441_600]);
        }

        #[test]
        fn a_human_request_without_a_readable_time_is_not_remembered() {
            let mut c = EventCollector::default();
            c.user(&row(json!({"origin":{"kind":"human"},"timestamp":"?","message":{"content":"依頼"}})));
            assert!(c.human_requests.is_empty());
        }

        #[test]
        fn a_request_that_cleans_to_nothing_is_not_remembered() {
            let mut c = EventCollector::default();
            c.user(&row(json!({"origin":{"kind":"human"},"timestamp":"2026-11-12T00:00:00Z","message":{"content":"<system-reminder>x</system-reminder>"}})));
            assert!(c.human_requests.is_empty());
        }

        #[test]
        fn a_notification_is_not_remembered() {
            let mut c = EventCollector::default();
            c.user(&row(json!({"origin":{"kind":"task-notification"},"timestamp":"2026-11-12T00:00:00Z","message":{"content":"done"}})));
            assert!(c.human_requests.is_empty());
        }
    }

    mod read_meta {
        use super::*;

        struct Scratch(std::path::PathBuf);
        impl Scratch {
            fn with(lines: &[Value]) -> (Self, std::path::PathBuf) {
                let dir = std::env::temp_dir().join(format!("remnifold-transcript-meta-{}", uuid::Uuid::new_v4()));
                fs::create_dir_all(&dir).unwrap();
                let path = dir.join("t.jsonl");
                let body: String = lines.iter().map(|l| format!("{l}\n")).collect();
                fs::write(&path, body).unwrap();
                (Self(dir), path)
            }
        }
        impl Drop for Scratch {
            fn drop(&mut self) {
                if std::env::var("REMNIFOLD_KEEP_TEST_STATE").as_deref() != Ok("1") {
                    let _ = fs::remove_dir_all(&self.0);
                }
            }
        }

        fn main_row(kind: &str) -> Value {
            json!({"type":kind,"sessionId":"s","cwd":"D:\\work","timestamp":"2026-11-12T00:00:00Z"})
        }

        #[test]
        fn a_user_row_of_the_session() {
            let (_dir, path) = Scratch::with(&[main_row("user")]);
            assert_eq!(
                read_meta(&path, "s").unwrap(),
                Some(json!({"id":"s","rootSessionId":"s","parentThreadId":"","agentRole":"","timestamp":"2026-11-12T00:00:00Z","isSubagent":false,"cwd":"D:\\work","format":"claude"}))
            );
        }

        #[test]
        fn an_assistant_row_also_counts() {
            let (_dir, path) = Scratch::with(&[main_row("assistant")]);
            assert!(read_meta(&path, "s").unwrap().is_some());
        }

        #[test]
        fn rows_of_other_kinds_do_not_count() {
            let (_dir, path) = Scratch::with(&[main_row("custom-title"), main_row("attachment")]);
            assert_eq!(read_meta(&path, "s").unwrap(), None);
        }

        #[test]
        fn a_sidechain_row_does_not_count() {
            let mut row = main_row("user");
            row["isSidechain"] = json!(true);
            let (_dir, path) = Scratch::with(&[row]);
            assert_eq!(read_meta(&path, "s").unwrap(), None);
        }

        #[test]
        fn a_row_of_another_session_does_not_count() {
            let (_dir, path) = Scratch::with(&[main_row("user")]);
            assert_eq!(read_meta(&path, "t").unwrap(), None);
        }

        #[test]
        fn a_blank_session_is_rejected_without_opening_the_file() {
            assert_eq!(read_meta(Path::new("does-not-exist.jsonl"), "  ").unwrap(), None);
        }

        #[test]
        fn a_missing_file_is_an_error() {
            assert!(read_meta(Path::new("does-not-exist.jsonl"), "s").is_err());
        }

        #[test]
        fn the_first_matching_row_wins() {
            let mut later = main_row("assistant");
            later["cwd"] = json!("D:\\other");
            let (_dir, path) = Scratch::with(&[main_row("user"), later]);
            assert_eq!(read_meta(&path, "s").unwrap().unwrap()["cwd"], "D:\\work");
        }
    }

    mod parse_reader_with_events {
        use super::*;

        fn turns(input: &str) -> Vec<(String, String)> {
            parse_str(input).0.turns.into_iter().map(|t| (t.user, t.assistant)).collect()
        }
        fn pair(user: &str, assistant: &str) -> (String, String) {
            (user.to_owned(), assistant.to_owned())
        }
        fn text_block(text: &str) -> Value {
            json!([{"type":"text","text":text}])
        }

        #[test]
        fn one_request_and_one_answer() {
            let input = [human("依頼"), say("a", text_block("回答"))].concat();
            assert_eq!(turns(&input), vec![pair("依頼", "回答")]);
        }

        #[test]
        fn the_turn_takes_the_time_of_the_request() {
            let input = [human("依頼"), say("a", text_block("回答"))].concat();
            assert_eq!(parse_str(&input).0.turns[0].source_timestamp, "2026-11-12T00:00:00Z");
        }

        #[test]
        fn two_requests_before_an_answer_make_one_turn() {
            let input = [human("一つ目"), human("二つ目"), say("a", text_block("回答"))].concat();
            assert_eq!(turns(&input), vec![pair("一つ目\n\n二つ目", "回答")]);
        }

        #[test]
        fn blocks_of_one_message_are_joined() {
            let input = [human("依頼"), say("a", text_block("前半")), say("a", text_block("後半"))].concat();
            assert_eq!(turns(&input), vec![pair("依頼", "前半\n後半")]);
        }

        #[test]
        fn a_new_message_replaces_the_answer() {
            let input = [human("依頼"), say("a", text_block("途中")), say("b", text_block("最終"))].concat();
            assert_eq!(turns(&input), vec![pair("依頼", "最終")]);
        }

        #[test]
        fn a_message_without_an_id_replaces_the_answer_every_time() {
            let input = [human("依頼"), say("", text_block("一")), say("", text_block("二"))].concat();
            assert_eq!(turns(&input), vec![pair("依頼", "二")]);
        }

        #[test]
        fn a_human_request_ends_the_message_so_the_same_id_starts_over() {
            let input = [
                human("依頼A"),
                say("a", text_block("回答A")),
                human("依頼B"),
                say("a", text_block("回答B")),
            ]
            .concat();
            assert_eq!(turns(&input), vec![pair("依頼A", "回答A"), pair("依頼B", "回答B")]);
        }

        #[test]
        fn an_answer_before_any_request_is_dropped() {
            let input = [say("a", text_block("先走り")), human("依頼"), say("b", text_block("回答"))].concat();
            assert_eq!(turns(&input), vec![pair("依頼", "回答")]);
        }

        #[test]
        fn blocks_that_are_not_text_make_no_answer() {
            let input = [human("依頼"), say("a", json!([{"type":"thinking","thinking":"x"}]))].concat();
            assert_eq!(turns(&input), Vec::<(String, String)>::new());
        }

        #[test]
        fn a_blank_text_block_makes_no_answer() {
            let input = [human("依頼"), say("a", text_block("  \n "))].concat();
            assert_eq!(turns(&input), Vec::<(String, String)>::new());
        }

        #[test]
        fn a_turn_without_an_answer_is_dropped() {
            let input = [human("依頼A"), say("a", text_block("回答A")), human("依頼B")].concat();
            assert_eq!(turns(&input), vec![pair("依頼A", "回答A")]);
        }

        #[test]
        fn a_sidechain_answer_is_ignored() {
            let sidechain = row(json!({"type":"assistant","sessionId":S,"isSidechain":true,"message":{"id":"s","content":text_block("子")}}));
            let input = [human("依頼"), sidechain].concat();
            assert_eq!(turns(&input), Vec::<(String, String)>::new());
        }

        #[test]
        fn rows_of_other_sessions_are_ignored() {
            let other = row(json!({"type":"user","sessionId":"other","origin":{"kind":"human"},"message":{"content":"別"}}));
            let input = [other, human("依頼"), say("a", text_block("回答"))].concat();
            assert_eq!(turns(&input), vec![pair("依頼", "回答")]);
        }

        #[test]
        fn lines_that_are_not_json_are_skipped() {
            let input = ["not json\n".to_owned(), human("依頼"), say("a", text_block("回答"))].concat();
            assert_eq!(turns(&input), vec![pair("依頼", "回答")]);
        }

        #[test]
        fn a_request_that_cleans_to_nothing_is_skipped() {
            let input = [human("<system-reminder>x</system-reminder>"), human("依頼"), say("a", text_block("回答"))].concat();
            assert_eq!(turns(&input), vec![pair("依頼", "回答")]);
        }

        #[test]
        fn a_notification_before_any_answer_adds_no_turn() {
            let note = row(json!({"type":"user","sessionId":S,"origin":{"kind":"task-notification"},"message":{"content":"done"}}));
            let input = [human("依頼"), note, say("a", text_block("回答"))].concat();
            assert_eq!(turns(&input), vec![pair("依頼", "回答")]);
        }

        #[test]
        fn a_notification_after_an_answer_opens_a_continuation_turn() {
            let note = row(json!({"type":"user","sessionId":S,"timestamp":"2026-11-12T00:00:09Z","origin":{"kind":"task-notification"},"message":{"content":"done"}}));
            let input = [human("依頼"), say("a", text_block("回答")), note, say("b", text_block("報告"))].concat();
            let turns = parse_str(&input).0.turns;
            assert_eq!(
                (turns[1].user.as_str(), turns[1].assistant.as_str(), turns[1].source_timestamp.as_str()),
                (CONTINUATION_LABEL, "報告", "2026-11-12T00:00:09Z")
            );
        }

        #[test]
        fn a_request_after_a_notification_takes_over_the_continuation_turn() {
            let note = row(json!({"type":"user","sessionId":S,"origin":{"kind":"task-notification"},"message":{"content":"done"}}));
            let input = [human("依頼A"), say("a", text_block("回答A")), note, human("依頼B"), say("b", text_block("回答B"))].concat();
            assert_eq!(turns(&input), vec![pair("依頼A", "回答A"), pair("依頼B", "回答B")]);
        }

        #[test]
        fn the_latest_non_empty_title_wins() {
            let input = [
                row(json!({"type":"custom-title","customTitle":"古い","sessionId":S})),
                row(json!({"type":"custom-title","customTitle":"  ","sessionId":S})),
            ]
            .concat();
            assert_eq!(parse_str(&input).1, "古い");
        }

        #[test]
        fn secrets_are_redacted_in_the_title_and_counted() {
            let input = row(json!({"type":"custom-title","customTitle":"鍵 sk-secret-value","sessionId":S}));
            let (transcript, title) = parse_str(&input);
            assert_eq!((title, transcript.redactions), ("鍵 [REDACTED]".to_owned(), 1));
        }

        #[test]
        fn secrets_are_redacted_in_the_request_and_the_answer() {
            let input = [human("依頼 sk-secret-value"), say("a", text_block("回答 sk-secret-value"))].concat();
            let (transcript, _) = parse_str(&input);
            assert_eq!(
                (transcript.turns[0].user.as_str(), transcript.turns[0].assistant.as_str(), transcript.redactions),
                ("依頼 [REDACTED]", "回答 [REDACTED]", 2)
            );
        }

        #[test]
        fn an_empty_input_has_no_turns_and_no_title() {
            let (transcript, title) = parse_str("");
            assert_eq!((transcript.turns.len(), title, transcript.redactions), (0, String::new(), 0));
        }
    }
}
