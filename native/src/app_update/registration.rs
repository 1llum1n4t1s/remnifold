//! Setup 版の登録（Claude Code・Codex と、ログイン時の適用）を、必要なときだけ行う（全 OS 共通）。
//!
//! Windows では Velopack のフック（install では前回の登録を忘れてから、updated ではそのまま）からも呼ぶ。フックは
//! CLI 1回を3秒で打ち切るため、終わらなかった CLI は `done` に入らず、ログオン時の `update-apply`・引数なしの
//! 起動・`mcp` の起動で（30秒の上限で）やり直す。MCP の登録が消えると Claude Code は `mcp` を起動しないので、
//! ログオン時の `update-apply` が確実な再試行の機会になる。
//!
//! Linux（AppImage）も、フックもインストーラーも無い点は macOS と同じなので、同じ判定・同じ状態ファイルを使う。
//! Linux で登録する実行ファイルは AppImage 本体のパスで、利用者が AppImage を移動すると「パスが変わった」として
//! 全てを登録し直す。更新（UpdateNix が同じパスへ `mv -f`）では版だけが変わる。
//!
//! # なぜ必要か
//! Velopack の高速フック（install / updated / uninstall）は Windows でしか呼ばれない（velopack crate
//! 1.2.161 の `VelopackApp` で、フックの登録関数自体が `cfg(target_os = "windows")`）。macOS の .pkg は
//! 導入後に `VELOPACK_FIRSTRUN=1 open <bundle>` でアプリを1回起動するだけで、更新（UpdateMac apply）は
//! アプリを起動しない。そこで、Remnifold 自身が起動したときに「登録が今の自分を指しているか」を確かめ、
//! 違うときだけ登録する。
//!
//! # いつ行うか
//! - 引数なしの起動（.pkg の初回起動・利用者の直接起動）: 同期的に行う。Claude Code が `mcp` を起動するのは
//!   登録の後なので、初心者にとって最初の登録の機会はこの起動しかない。`open` 経由では `VELOPACK_FIRSTRUN` が
//!   届かない場合もあるため、初回起動の判定には頼らない。
//! - `mcp` の起動: 背景の更新スレッドの最初に行う（MCP の応答を遅らせない）。
//! - ログオン時の `update-apply`: 適用の判定より前に行う（自動更新を切っていても行う）。
//! - `hook <event>` など他のサブコマンドでは行わない（毎プロンプト起動するため）。
//!
//! # 軽くする工夫（状態ファイル）
//! 状態フォルダーの `setup-registration.json` に、登録した実行ファイルのパス・版・登録済みの CLI を覚え、
//! 次の場合だけ処理する。普段の `mcp` 起動では、この状態ファイルと接続設定（`recallMode`）の読み込みと
//! PATH の走査だけで終わる。
//! - パスが変わった（初回・導入先の移動）: ログイン時の適用と、見つかった全ての CLI を登録する。
//! - 版だけが変わった（更新の後）: ログイン時の適用の定義と、Claude Code のフックだけを張り直す。
//!   MCP の登録はパスが同じなら有効なままなので CLI は呼ばない（使用中のセッションの設定を外して
//!   付け直すことを避けるため）。
//! - 同じパス・版で、前回見つからなかった・失敗した CLI が今は見つかる: その CLI だけを登録する。
//! - 自動想起（`remnifold.json` の `recallMode`）の on/off が、前回フックを登録したときと違う: Claude Code の
//!   フックだけを張り直す（off では想起用の SessionStart・UserPromptSubmit を外す）。利用者が設定を書き換えた後の
//!   最初の `mcp` 起動などで反映し、Claude Code はフックを起動時に読むため、その次のセッションから効く。
//!   この項目の無い古い状態ファイル（この変更より前の版）では1回だけ張り直す。これが既存の利用者の移行で、
//!   off の利用者の settings.json に残っている想起用のフックを外す（更新の後の張り直しでも同じく外れる）。
//!   張り直しは、この実行ファイルを指す Remnifold のフックがある場合だけ書き込むので、Claude の登録が
//!   `done` に無くても行う（利用者が `connect` で手動登録した場合も移行する）。
//!
//! - Toolport ゲートウェイが既に提供している CLI（[`crate::toolport`] の判定が `Served`: 自分と同じ実体の実行ファイル、
//!   `ServedElsewhere`: 別の実行ファイル）と、`remnifold.json` の `mcpRegistration` が `off` の CLI は、直接登録
//!   （CLI 呼び出し）を省いて状態ファイルの `skipped` に理由（`toolport` / `toolport-foreign` / `off`）を覚える
//!   （Claude Code はフックだけを統合する）。`done` は外さない。`skipped` が `toolport` か `toolport-foreign` で
//!   `auto` のときは、CLI の有無に関係なく起動のたびに判定し直す。`Served` なら `toolport`、`ServedElsewhere` なら
//!   `toolport-foreign`（記録した回だけ `app-update.log` に警告）へ記録し直し、クライアントから Toolport が消えた
//!   （`NotConnected`）ら直接登録へ戻す。`direct` は `skipped` も直接登録し、`off` は自動の追加・修復をしない。
//!
//! 複数のセッションが同時に起動しても二重に登録しないよう、`setup-registration.lock` を try-lock する。
use super::{SetupContext, log_line, logon};
use crate::connect;
use crate::toolport::{self, Detection};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

/// 登録の状態を覚えるファイル（状態フォルダー直下）。
pub const STATE_FILE: &str = "setup-registration.json";
/// 登録の排他に使うファイル（状態フォルダー直下）。
pub const LOCK_FILE: &str = "setup-registration.lock";

/// 前回の登録の状態。
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct State {
    /// 登録した実行ファイルのパス。
    pub executable: Option<String>,
    /// 登録したときの版。
    pub version: Option<String>,
    /// 登録まで済んだ CLI（`claude` / `codex`）。
    pub done: BTreeSet<String>,
    /// ログイン時の適用を登録したか（別の導入の plist が残っていて触れなかった場合は false）。
    pub logon: bool,
    /// Claude Code のフックを、自動想起が有効（true）・無効（false）のどちらの定義で登録したか。
    /// 未登録・古い状態ファイルでは None。
    pub recall: Option<bool>,
    /// 直接登録を省いた CLI と理由（`"toolport"`: Toolport ゲートウェイが既に提供している、`"toolport-foreign"`: Toolport が
    /// 別の実行ファイルで提供している、`"off"`: `mcpRegistration` が off）。`done` とは別で、`done`（直接登録済み）の意味は変えない。古い状態ファイルでは空。
    pub skipped: BTreeMap<String, String>,
    /// Claude Code のフックをまだ置き換えていない可能性のある、以前の実行ファイル。古い状態ファイルでは空。
    pub former: BTreeSet<String>,
}

/// 何をするか。
#[derive(Debug, PartialEq, Eq)]
pub struct Plan {
    /// 状態を作り直す（パスが変わった）。
    pub fresh: bool,
    /// ログイン時の適用を登録し直す。
    pub logon: bool,
    /// CLI で直接登録する CLI。
    pub tools: Vec<&'static str>,
    /// 直接登録を省いて `skipped` に記録する CLI と理由（Claude Code はフックだけを統合する）。
    pub skips: Vec<(&'static str, &'static str)>,
    /// Claude Code のフックだけを張り直す（更新の後・自動想起の切り替えの後）。
    pub refresh_hooks: bool,
}

/// `skipped` の理由。
const SKIP_TOOLPORT: &str = "toolport";
const SKIP_TOOLPORT_FOREIGN: &str = "toolport-foreign";
const SKIP_OFF: &str = "off";

fn skip_reason(reason: &str) -> &'static str {
    match reason {
        SKIP_TOOLPORT => SKIP_TOOLPORT,
        SKIP_TOOLPORT_FOREIGN => SKIP_TOOLPORT_FOREIGN,
        _ => SKIP_OFF,
    }
}

/// JSON から状態を作る。壊れていれば既定（未登録）として扱い、決して失敗しない。
pub fn parse(bytes: &[u8]) -> State {
    let Ok(value) = serde_json::from_slice::<Value>(bytes) else {
        return State::default();
    };
    let strings = |key: &str| {
        value[key]
            .as_array()
            .map(|items| {
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default()
    };
    State {
        executable: value["executable"].as_str().map(str::to_owned),
        version: value["version"].as_str().map(str::to_owned),
        done: strings("done"),
        former: strings("former"),
        logon: value["logon"].as_bool().unwrap_or(false),
        recall: value["recall"].as_bool(),
        skipped: value["skipped"]
            .as_object()
            .map(|items| {
                items
                    .iter()
                    .filter_map(|(tool, reason)| {
                        let reason = reason.as_str()?;
                        [SKIP_TOOLPORT, SKIP_TOOLPORT_FOREIGN, SKIP_OFF]
                            .contains(&reason)
                            .then(|| (tool.clone(), reason.to_owned()))
                    })
                    .collect()
            })
            .unwrap_or_default(),
    }
}

/// 状態ファイルで `tool` が `toolport-foreign` として直接登録を省かれているか。
pub fn is_toolport_foreign(state: &State, tool: &str) -> bool {
    state.skipped.get(tool).map(String::as_str) == Some(SKIP_TOOLPORT_FOREIGN)
}

pub fn load(state_dir: &Path) -> State {
    let path = state_dir.join(STATE_FILE);
    match fs::symlink_metadata(&path) {
        Ok(meta) if meta.is_file() => fs::read(&path).map(|b| parse(&b)).unwrap_or_default(),
        _ => State::default(),
    }
}

fn save(state_dir: &Path, state: &State) -> anyhow::Result<()> {
    let value = json!({
        "executable": state.executable,
        "version": state.version,
        "done": state.done.iter().collect::<Vec<_>>(),
        "logon": state.logon,
        "recall": state.recall,
        "skipped": state.skipped,
        "former": state.former,
    });
    crate::common::atomic_write(
        &state_dir.join(STATE_FILE),
        &[serde_json::to_vec_pretty(&value)?, b"\n".to_vec()].concat(),
        false,
    )
}

/// 状態ファイルを消す（アンインストール用。次に導入したときに登録し直すため）。無ければ何もしない。
pub fn forget(state_dir: &Path) -> std::io::Result<bool> {
    match fs::remove_file(state_dir.join(STATE_FILE)) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

/// 解除の後の状態。すべて外せたら消す。残ったものがあれば、再実行で判定できるよう外せなかった CLI の
/// `done` と以前のパスを残す。`executable`（登録が有効なパス）は空にするので、次の起動は新規と同じに扱う。
pub fn forget_except(state_dir: &Path, failed: &[&str], logon_failed: bool) -> anyhow::Result<()> {
    if failed.is_empty() && !logon_failed {
        forget(state_dir)?;
        return Ok(());
    }
    let mut state = retired(load(state_dir));
    state.done.retain(|tool| failed.contains(&tool.as_str()));
    save(state_dir, &state)
}

/// 有効な登録が無くなった状態。`executable` は以前のパスへ移し、次の起動は新規と同じに扱う。
fn retired(mut state: State) -> State {
    state.former.extend(state.executable.take());
    State {
        done: state.done,
        former: state.former,
        ..State::default()
    }
}

/// インストール直後の初期化。前回の登録は忘れるが、以前のパスは覚えておく。
#[cfg_attr(not(windows), allow(dead_code))]
pub fn reset(state_dir: &Path) -> anyhow::Result<()> {
    let mut state = retired(load(state_dir));
    state.done.clear();
    save(state_dir, &state)
}

/// 今の実行ファイル（`current`）とは違う、過去に登録したパス。片付いたかどうかは問わない。
pub fn former_paths(state: &State, current: &str) -> Vec<PathBuf> {
    state
        .former
        .iter()
        .chain(&state.executable)
        .filter(|path| *path != current)
        .map(PathBuf::from)
        .collect()
}

fn gone_paths(state: &State, current: &str) -> Vec<PathBuf> {
    former_paths(state, current)
        .into_iter()
        .filter(|path| logon::is_gone(path))
        .collect()
}

/// フックを置き換えたら、その対象にした以前のパス（`gone`）だけを忘れる。
fn settle_former(state: &mut State, gone: &[PathBuf], hooks_replaced: bool) {
    if hooks_replaced {
        state
            .former
            .retain(|path| !gone.iter().any(|gone| gone == Path::new(path)));
    }
}

/// 作り直すとき（パスの変更）も、以前の実行ファイルを覚えておく。
fn fresh_state(previous: &State, executable: &str) -> State {
    let mut former = previous.former.clone();
    former.extend(previous.executable.clone());
    former.remove(executable);
    State {
        executable: Some(executable.to_owned()),
        former,
        ..State::default()
    }
}

/// [`plan_with_hooks_target`] を、Claude Code のフックの統合先がある前提で呼ぶ（テスト用）。
#[cfg(test)]
pub fn plan(
    state: &State,
    executable: &str,
    version: &str,
    recall: bool,
    mode: connect::McpMode,
    available: impl Fn(&str) -> bool,
    detect: impl Fn(&str) -> Detection,
) -> Option<Plan> {
    plan_with_hooks_target(
        state, executable, version, recall, mode, available, detect, true,
    )
}

/// 前回の状態と今の導入から、するべきことを決める。何もしなくてよければ None。
/// `recall` は今の自動想起の on/off、`mode` は MCP の自動登録の方針、`available` は CLI が見つかるかの判定、
/// `detect` は Toolport がその CLI（`claude` / `codex`）へ提供しているかの判定（どちらもテストで差し替える）。
///
/// `done`（直接登録済み）の CLI は、どの方針でも外さず、触らない。判定（`detect`）を呼ぶのは、状態を作り直すとき
/// （パスの変更）と、まだ登録も省略もしていない CLI（auto では CLI があるときだけ）、`skipped` の CLI（理由が
/// `toolport` / `toolport-foreign` の auto は CLI の有無に関係なく）だけで、普段の起動では呼ばない。
///
/// 省く CLI のうち Claude Code は、フックだけを統合する。統合先が無い（`claude_hooks_target` が false: Claude Code の
/// CLI も設定フォルダーも無い）ときは、フックを作らず `skipped` にも記録しない（次の起動でまた判断する）。
#[allow(clippy::too_many_arguments)]
pub fn plan_with_hooks_target(
    state: &State,
    executable: &str,
    version: &str,
    recall: bool,
    mode: connect::McpMode,
    available: impl Fn(&str) -> bool,
    detect: impl Fn(&str) -> Detection,
    claude_hooks_target: bool,
) -> Option<Plan> {
    let mut plan = plan_unchecked(state, executable, version, recall, mode, available, detect)?;
    if !claude_hooks_target {
        plan.skips.retain(|(tool, _)| *tool != "claude");
        if !plan.fresh
            && !plan.logon
            && plan.tools.is_empty()
            && plan.skips.is_empty()
            && !plan.refresh_hooks
        {
            return None;
        }
    }
    Some(plan)
}

fn plan_unchecked(
    state: &State,
    executable: &str,
    version: &str,
    recall: bool,
    mode: connect::McpMode,
    available: impl Fn(&str) -> bool,
    detect: impl Fn(&str) -> Detection,
) -> Option<Plan> {
    let judge = |tool: &str| match detect(tool) {
        Detection::Served { .. } => Some(SKIP_TOOLPORT),
        Detection::ServedElsewhere { .. } => Some(SKIP_TOOLPORT_FOREIGN),
        _ => None,
    };
    if state.executable.as_deref() != Some(executable) {
        let mut tools = Vec::new();
        let mut skips = Vec::new();
        for tool in connect::SETUP_TOOLS {
            match mode {
                connect::McpMode::Off => skips.push((tool, SKIP_OFF)),
                connect::McpMode::Auto => match judge(tool) {
                    Some(reason) => skips.push((tool, reason)),
                    None => tools.push(tool),
                },
                connect::McpMode::Direct => tools.push(tool),
            }
        }
        return Some(Plan {
            fresh: true,
            logon: true,
            tools,
            skips,
            refresh_hooks: false,
        });
    }
    let updated = state.version.as_deref() != Some(version);
    let mut tools: Vec<&'static str> = Vec::new();
    let mut skips: Vec<(&'static str, &'static str)> = Vec::new();
    for tool in connect::SETUP_TOOLS {
        if state.done.contains(tool) {
            continue;
        }
        let reason = state.skipped.get(tool).map(String::as_str);
        let retry_hooks = |tool: &str| tool == "claude" && state.recall.is_none();
        match (mode, reason) {
            (connect::McpMode::Off, Some(reason)) => {
                if retry_hooks(tool) {
                    skips.push((tool, skip_reason(reason)));
                }
            }
            (connect::McpMode::Off, None) => skips.push((tool, SKIP_OFF)),
            (connect::McpMode::Direct, _) => {
                if available(tool) {
                    tools.push(tool);
                }
            }
            (connect::McpMode::Auto, Some(previous))
                if previous == SKIP_TOOLPORT || previous == SKIP_TOOLPORT_FOREIGN =>
            {
                let hooks = retry_hooks(tool);
                match detect(tool) {
                    Detection::Served { .. } => {
                        if previous != SKIP_TOOLPORT || hooks {
                            skips.push((tool, SKIP_TOOLPORT));
                        }
                    }
                    Detection::ServedElsewhere { .. } => {
                        if previous != SKIP_TOOLPORT_FOREIGN || hooks {
                            skips.push((tool, SKIP_TOOLPORT_FOREIGN));
                        }
                    }
                    Detection::NotConnected if available(tool) => tools.push(tool),
                    _ => {
                        if hooks {
                            skips.push((tool, skip_reason(previous)));
                        }
                    }
                }
            }
            (connect::McpMode::Auto, _) => {
                if available(tool) {
                    match judge(tool) {
                        Some(reason) => skips.push((tool, reason)),
                        None => tools.push(tool),
                    }
                }
            }
        }
    }
    let logon = updated || !state.logon;
    let hooks_known = state.done.contains("claude") || state.skipped.contains_key("claude");
    let former_gone = state
        .former
        .iter()
        .any(|path| logon::is_gone(Path::new(path)));
    let refresh_hooks = former_gone || (updated && hooks_known) || state.recall != Some(recall);
    if !logon && tools.is_empty() && skips.is_empty() && !refresh_hooks {
        return None;
    }
    Some(Plan {
        fresh: false,
        logon,
        tools,
        skips,
        refresh_hooks,
    })
}

/// `claude` / `codex` を Toolport の判定のクライアントへ変えて、環境から判定する。
/// `executable` は直接登録に使うのと同じ絶対パスで、Toolport の提供が自分と同じ実体かを比べる。
pub fn detect_tool(tool: &str, executable: &str) -> Detection {
    let client = match tool {
        "claude" => toolport::ClientId::ClaudeCode,
        "codex" => toolport::ClientId::Codex,
        _ => return Detection::NotConnected,
    };
    toolport::detect(
        &connect::TOOLPORT_PRODUCT,
        client,
        &toolport::Env::process(),
        executable,
    )
}

/// クライアントごとの判定結果の種類（`Unknown` は理由つき）を1行にする。サーバー id・コマンド・env は含めない。
fn detection_line(label: &str, tool: &str, detection: &Detection) -> String {
    match detection {
        Detection::Unknown(reason) => {
            format!("{label}: {tool}: toolport detection unknown ({reason})")
        }
        other => format!("{label}: {tool}: toolport detection {}", other.kind()),
    }
}

/// Toolport が別の実行ファイルで提供しているため直接登録を省いたことの警告（`app-update.log` 用）。
/// Toolport 側の command は書かず、自分の実行ファイルのパスだけを書く。
fn foreign_warning(label: &str, tool: &str, executable: &str) -> String {
    format!(
        "{label}: {tool}: Toolport serves a different remnifold executable; direct registration skipped. Point the Toolport server's command to {executable}"
    )
}

/// 更新後のフック（Velopack は15秒で打ち切る）で、CLI の登録に使ってよい時間の予算。15秒より十分小さくし、
/// ログオン時の適用・フックの張り直しと、最後に始めた CLI の待ちが収まるようにする。
#[cfg_attr(not(windows), allow(dead_code))]
pub const UPDATED_HOOK_BUDGET: Duration = Duration::from_secs(12);

/// `tools` を順に登録する。`budget` があるときは、次の CLI の登録を始める時点で `elapsed` と最悪の所要時間
/// `worst` の合計が予算を超えるなら、その CLI と以降を始めずに返す（remove と add の途中では打ち切らない
/// ため、始めた登録は最後まで行う）。返す 2 つ目は始めなかった CLI。
fn register_within(
    tools: &[&'static str],
    budget: Option<Duration>,
    worst: Duration,
    elapsed: impl Fn() -> Duration,
    mut register: impl FnMut(&'static str) -> connect::SetupOutcome,
) -> (Vec<connect::SetupOutcome>, Vec<&'static str>) {
    let mut outcomes = Vec::new();
    let mut skipped = Vec::new();
    for &tool in tools {
        if budget.is_some_and(|budget| elapsed() + worst > budget) {
            skipped.push(tool);
        } else {
            outcomes.push(register(tool));
        }
    }
    (outcomes, skipped)
}

/// 必要なら登録する。`label` は診断ログの見出し。失敗は例外にせず、診断ログにだけ残す。
pub fn ensure(context: &SetupContext, label: &str) {
    ensure_within(context, label, None);
}

/// [`ensure`] に、CLI の登録へ使う時間の予算を付けたもの（更新後のフック用。[`UPDATED_HOOK_BUDGET`]）。
/// 予算で始められなかった CLI は未完了のまま状態に残し、次のログオン時の適用などでやり直す。
pub fn ensure_within(context: &SetupContext, label: &str, budget: Option<Duration>) {
    let started = Instant::now();
    let state_dir = crate::paths::Roots::current().state;
    let executable = context.executable.to_string_lossy().into_owned();
    let settings = connect::setup_settings();
    let recall = settings.recall;
    let mode = settings.mode;
    if settings.invalid_mode {
        log_line(&format!(
            "{label}: mcpRegistration is not auto/direct/off; treated as auto"
        ));
    }
    let claude_target = connect::cli_available("claude") || connect::claude_home_exists();
    let make_plan = |state: &State, detect: &dyn Fn(&str) -> Detection| {
        plan_with_hooks_target(
            state,
            &executable,
            &context.version,
            recall,
            mode,
            connect::cli_available,
            detect,
            claude_target,
        )
    };
    if make_plan(&load(&state_dir), &|tool| detect_tool(tool, &executable)).is_none() {
        return;
    }
    let Some(_lock) = super::try_lock_named(&state_dir, LOCK_FILE) else {
        return;
    };
    let previous = load(&state_dir);
    let judged = std::cell::RefCell::new(Vec::new());
    let Some(plan) = make_plan(&previous, &|tool| {
        let detection = detect_tool(tool, &executable);
        judged
            .borrow_mut()
            .push((tool.to_owned(), detection.clone()));
        detection
    }) else {
        return;
    };
    for (tool, detection) in judged.borrow().iter() {
        log_line(&detection_line(label, tool, detection));
    }
    let previous_skipped = previous.skipped.clone();
    let mut state = if plan.fresh {
        fresh_state(&previous, &executable)
    } else {
        previous
    };
    let gone = gone_paths(&state, &executable);
    let mut hooks_replaced = false;
    state.version = Some(context.version.clone());
    if plan.logon {
        match logon::register(&context.app_id, &context.executable) {
            Ok(result) => {
                state.logon = !matches!(result, logon::Registration::ForeignKept);
                log_line(&format!("{label}: logon apply {result:?}"));
            }
            Err(error) => {
                state.logon = false;
                log_line(&format!("{label}: logon apply failed: {error}"));
            }
        }
    }
    let integrates_hooks = plan.skips.iter().any(|(tool, _)| *tool == "claude");
    if integrates_hooks {
        let (integrated, line) =
            connect::integrate_claude_hooks_for_setup(&context.executable, &gone, recall);
        state.recall = integrated.then_some(recall);
        hooks_replaced = integrated;
        log_line(&format!("{label}: {line}"));
    } else if plan.refresh_hooks {
        let (refreshed, line) =
            connect::refresh_claude_hooks_for_setup(&context.executable, &gone, recall);
        state.recall = refreshed.then_some(recall);
        hooks_replaced = refreshed;
        log_line(&format!("{label}: {line}"));
    }
    for (tool, reason) in &plan.skips {
        state
            .skipped
            .insert((*tool).to_owned(), (*reason).to_owned());
        log_line(&format!(
            "{label}: {tool}: MCP registration not added ({reason})"
        ));
        let recorded = previous_skipped.get(*tool).map(String::as_str);
        if *reason == SKIP_TOOLPORT_FOREIGN && (plan.fresh || recorded != Some(*reason)) {
            log_line(&foreign_warning(label, tool, &executable));
        }
    }
    let (outcomes, skipped) = register_within(
        &plan.tools,
        budget,
        connect::tool_registration_worst_case(),
        || started.elapsed(),
        |tool| connect::register_tool_for_setup(&context.executable, tool, recall, &gone),
    );
    for outcome in outcomes {
        if outcome.done {
            state.done.insert(outcome.tool.to_string());
            state.skipped.remove(outcome.tool);
        } else {
            state.done.remove(outcome.tool);
        }
        if outcome.tool == "claude" {
            state.recall = outcome.done.then_some(recall);
            hooks_replaced |= outcome.done;
        }
        log_line(&format!("{label}: {}", outcome.line));
    }
    for tool in skipped {
        log_line(&format!(
            "{label}: {tool}: not started (hook time budget); retried at the next logon"
        ));
    }
    settle_former(&mut state, &gone, hooks_replaced);
    if let Err(error) = save(&state_dir, &state) {
        log_line(&format!("{label}: registration state not saved: {error}"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use connect::McpMode;

    fn settle(state: &mut State, hooks_replaced: bool) {
        let current = state.executable.clone().unwrap();
        let gone = gone_paths(state, &current);
        settle_former(state, &gone, hooks_replaced);
    }

    /// 既定の方針（auto）で、Toolport の判定はどのクライアントも NotConnected のもの。
    fn plan(
        state: &State,
        executable: &str,
        version: &str,
        recall: bool,
        available: impl Fn(&str) -> bool,
    ) -> Option<Plan> {
        super::plan(
            state,
            executable,
            version,
            recall,
            McpMode::Auto,
            available,
            |_| Detection::NotConnected,
        )
    }

    fn served(_: &str) -> Detection {
        Detection::Served {
            server_id: "remnifold-1".into(),
            command: "C:/r.exe".into(),
        }
    }

    fn registered_state() -> State {
        State {
            executable: Some("/A.app/x".into()),
            version: Some("1.0.0".into()),
            done: ["claude".to_string(), "codex".to_string()].into(),
            logon: true,
            recall: Some(false),
            skipped: BTreeMap::new(),
            former: BTreeSet::new(),
        }
    }

    fn skipped(state: &State, items: &[(&str, &str)]) -> State {
        State {
            done: BTreeSet::new(),
            skipped: items
                .iter()
                .map(|(tool, reason)| (tool.to_string(), reason.to_string()))
                .collect(),
            ..state.clone()
        }
    }

    fn done(state: &State, tools: &[&str]) -> State {
        State {
            done: tools.iter().map(|t| t.to_string()).collect(),
            ..state.clone()
        }
    }

    fn outcome(tool: &'static str) -> connect::SetupOutcome {
        connect::SetupOutcome {
            tool,
            done: true,
            line: String::new(),
        }
    }

    mod without_a_claude_hooks_target {
        use super::*;

        fn decide(
            state: &State,
            version: &str,
            claude_hooks_target: bool,
            detect: impl Fn(&str) -> Detection,
        ) -> Option<Plan> {
            plan_with_hooks_target(
                state,
                "/A.app/x",
                version,
                false,
                McpMode::Auto,
                |tool| tool == "claude",
                detect,
                claude_hooks_target,
            )
        }

        fn only_codex_done() -> State {
            done(&registered_state(), &["codex"])
        }

        #[test]
        fn a_claude_skip_is_recorded_only_when_the_hooks_have_a_target() {
            let plan = decide(&only_codex_done(), "1.0.0", true, served).unwrap();
            assert_eq!(plan.skips, vec![("claude", SKIP_TOOLPORT)]);
            assert!(!plan.fresh && !plan.logon && plan.tools.is_empty());
        }

        #[test]
        fn a_lone_claude_skip_without_a_target_leaves_nothing_to_do() {
            assert_eq!(decide(&only_codex_done(), "1.0.0", false, served), None);
        }

        #[test]
        fn other_work_still_runs_but_without_the_claude_skip() {
            let plan = decide(&only_codex_done(), "1.0.1", false, served).unwrap();
            assert!(plan.logon && plan.skips.is_empty() && !plan.fresh);
            let fresh = decide(&State::default(), "1.0.0", false, served).unwrap();
            assert_eq!(fresh.skips, vec![("codex", SKIP_TOOLPORT)]);
            assert!(fresh.fresh && fresh.logon);
        }

        #[test]
        fn direct_registrations_are_not_affected_by_the_missing_target() {
            let plan = decide(&only_codex_done(), "1.0.0", false, |_| {
                Detection::NotConnected
            });
            assert_eq!(plan.map(|plan| plan.tools), Some(vec!["claude"]));
        }
    }

    #[test]
    fn a_hook_budget_stops_before_a_registration_that_might_not_finish() {
        use std::cell::Cell;
        let worst = Duration::from_secs(9);
        let clock = Cell::new(Duration::ZERO);
        let (done, skipped) = register_within(
            &["claude", "codex"],
            Some(UPDATED_HOOK_BUDGET),
            worst,
            || clock.get(),
            |tool| {
                clock.set(clock.get() + worst);
                outcome(tool)
            },
        );
        assert_eq!(done.len(), 1);
        assert_eq!(done[0].tool, "claude");
        assert_eq!(skipped, vec!["codex"]);
        let clock = Cell::new(Duration::ZERO);
        let (done, skipped) = register_within(
            &["claude", "codex"],
            Some(UPDATED_HOOK_BUDGET),
            worst,
            || clock.get(),
            |tool| {
                clock.set(clock.get() + Duration::from_secs(1));
                outcome(tool)
            },
        );
        assert_eq!((done.len(), skipped.len()), (2, 0));
        let clock = Cell::new(Duration::ZERO);
        let (done, skipped) = register_within(
            &["claude", "codex"],
            None,
            worst,
            || clock.get(),
            |tool| {
                clock.set(clock.get() + worst);
                outcome(tool)
            },
        );
        assert_eq!((done.len(), skipped.len()), (2, 0));
    }

    #[test]
    fn a_new_or_moved_install_registers_everything() {
        let everything = Plan {
            fresh: true,
            logon: true,
            tools: vec!["claude", "codex"],
            skips: vec![],
            refresh_hooks: false,
        };
        assert_eq!(
            plan(&State::default(), "/A.app/x", "1.0.0", false, |_| false),
            Some(everything)
        );
        let registered = State {
            executable: Some("/Old.app/x".into()),
            version: Some("1.0.0".into()),
            done: ["claude".to_string(), "codex".to_string()].into(),
            logon: true,
            recall: Some(false),
            skipped: BTreeMap::new(),
            former: BTreeSet::new(),
        };
        assert!(
            plan(&registered, "/A.app/x", "1.0.0", false, |_| true)
                .unwrap()
                .fresh
        );
    }

    #[test]
    fn nothing_happens_when_everything_is_current() {
        let state = State {
            executable: Some("/A.app/x".into()),
            version: Some("1.0.0".into()),
            done: ["claude".to_string(), "codex".to_string()].into(),
            logon: true,
            recall: Some(false),
            skipped: BTreeMap::new(),
            former: BTreeSet::new(),
        };
        assert_eq!(plan(&state, "/A.app/x", "1.0.0", false, |_| true), None);
        let partial = done(&state, &["claude"]);
        assert_eq!(plan(&partial, "/A.app/x", "1.0.0", false, |_| false), None);
        assert_eq!(
            plan(&partial, "/A.app/x", "1.0.0", false, |tool| tool == "codex"),
            Some(Plan {
                fresh: false,
                logon: false,
                tools: vec!["codex"],
                skips: vec![],
                refresh_hooks: false
            })
        );
    }

    #[test]
    fn an_update_refreshes_the_logon_entry_and_hooks_without_cli_calls() {
        let state = State {
            executable: Some("/A.app/x".into()),
            version: Some("1.0.0".into()),
            done: ["claude".to_string(), "codex".to_string()].into(),
            logon: true,
            recall: Some(false),
            skipped: BTreeMap::new(),
            former: BTreeSet::new(),
        };
        assert_eq!(
            plan(&state, "/A.app/x", "1.0.1", false, |_| true),
            Some(Plan {
                fresh: false,
                logon: true,
                tools: vec![],
                skips: vec![],
                refresh_hooks: true
            })
        );
        assert!(
            !plan(
                &done(&state, &["codex"]),
                "/A.app/x",
                "1.0.1",
                false,
                |_| false
            )
            .unwrap()
            .refresh_hooks
        );
    }

    #[test]
    fn a_changed_recall_mode_refreshes_only_the_claude_hooks() {
        let state = State {
            executable: Some("/A.app/x".into()),
            version: Some("1.0.0".into()),
            done: ["claude".to_string(), "codex".to_string()].into(),
            logon: true,
            recall: Some(false),
            skipped: BTreeMap::new(),
            former: BTreeSet::new(),
        };
        let refresh = Some(Plan {
            fresh: false,
            logon: false,
            tools: vec![],
            skips: vec![],
            refresh_hooks: true,
        });
        assert_eq!(plan(&state, "/A.app/x", "1.0.0", true, |_| true), refresh);
        let on = State {
            recall: Some(true),
            ..state.clone()
        };
        assert_eq!(plan(&on, "/A.app/x", "1.0.0", false, |_| true), refresh);
        assert_eq!(plan(&on, "/A.app/x", "1.0.0", true, |_| true), None);
        let legacy = State {
            recall: None,
            ..state.clone()
        };
        assert_eq!(plan(&legacy, "/A.app/x", "1.0.0", false, |_| true), refresh);
        let manual = done(&state, &["codex"]);
        assert_eq!(plan(&manual, "/A.app/x", "1.0.0", true, |_| false), refresh);
        let manual_legacy = State {
            recall: None,
            ..manual.clone()
        };
        assert_eq!(
            plan(&manual_legacy, "/A.app/x", "1.0.0", false, |_| false),
            refresh
        );
        assert_eq!(plan(&manual, "/A.app/x", "1.0.0", false, |_| false), None);
    }

    #[test]
    fn the_state_follows_a_move_a_missing_cli_and_a_partial_removal() {
        let dir = std::env::temp_dir().join(format!("remnifold-reg-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        // 実在しないことを確かめられるパスを使う（GitHub の Windows ランナーには `D:\a` がある）。
        let path = |name: &str| dir.join(name).to_str().unwrap().to_owned();
        let (a, b) = (path("a"), path("b"));
        let (a, b) = (a.as_str(), b.as_str());
        let set = |items: &[&str]| -> BTreeSet<String> {
            items.iter().map(|item| item.to_string()).collect()
        };
        let row = |state: &State| {
            (
                state.executable.clone(),
                state.done.clone(),
                state.former.clone(),
                state.logon,
            )
        };
        let expect = |executable: Option<&str>, done: &[&str], former: &[&str], logon: bool| {
            (executable.map(str::to_owned), set(done), set(former), logon)
        };
        let mut state = fresh_state(&State::default(), a);
        state.done = set(&["claude", "codex"]);
        state.logon = true;
        settle(&mut state, true);
        assert_eq!(
            row(&state),
            expect(Some(a), &["claude", "codex"], &[], true)
        );
        let mut state = fresh_state(&state, b);
        assert_eq!(row(&state), expect(Some(b), &[], &[a], false));
        state.done = set(&["codex"]);
        state.logon = true;
        settle(&mut state, false);
        assert_eq!(row(&state), expect(Some(b), &["codex"], &[a], true));
        save(&dir, &state).unwrap();
        forget_except(&dir, &["codex"], false).unwrap();
        let state = load(&dir);
        assert_eq!(row(&state), expect(None, &["codex"], &[a, b], false));
        assert_eq!(state.version, None);
        let next = plan(&state, b, "1.0.0", false, |_| true).unwrap();
        assert_eq!((next.fresh, next.tools), (true, vec!["claude", "codex"]));
        let mut state = fresh_state(&state, b);
        assert_eq!(row(&state), expect(Some(b), &[], &[a], false));
        state.done = set(&["claude", "codex"]);
        state.logon = true;
        settle(&mut state, true);
        assert_eq!(
            row(&state),
            expect(Some(b), &["claude", "codex"], &[], true)
        );
        save(&dir, &state).unwrap();
        forget_except(&dir, &[], false).unwrap();
        assert_eq!(load(&dir), State::default());
    }

    #[test]
    fn a_reset_for_a_new_install_keeps_the_former_paths() {
        let dir = std::env::temp_dir().join(format!("remnifold-reg-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        save(&dir, &registered_state()).unwrap();
        reset(&dir).unwrap();
        let state = load(&dir);
        let previous = registered_state().executable.unwrap();
        assert_eq!(
            state,
            State {
                former: BTreeSet::from([previous.clone()]),
                ..State::default()
            }
        );
        let next = plan(&state, "/b", "1.0.0", false, |_| true).unwrap();
        assert!(next.fresh);
        assert_eq!(fresh_state(&state, "/b").former, BTreeSet::from([previous]));
    }

    #[test]
    fn hooks_are_refreshed_once_after_the_former_file_is_removed() {
        let dir = std::env::temp_dir().join(format!("remnifold-reg-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let former = dir.join("old");
        fs::write(&former, "x").unwrap();
        let mut state = registered_state();
        state.former = BTreeSet::from([former.to_string_lossy().into_owned()]);
        let next = |state: &State| {
            plan(
                state,
                state.executable.as_deref().unwrap(),
                state.version.as_deref().unwrap(),
                state.recall.unwrap(),
                |_| false,
            )
        };
        assert_eq!(next(&state), None);
        settle(&mut state, true);
        assert_eq!(state.former.len(), 1);
        fs::remove_file(&former).unwrap();
        assert!(next(&state).unwrap().refresh_hooks);
        settle(&mut state, true);
        assert!(state.former.is_empty());
        assert_eq!(next(&state), None);
    }

    #[test]
    fn only_the_paths_whose_hooks_were_replaced_are_forgotten() {
        let mut state = State {
            former: ["/a", "/b"].map(str::to_owned).into(),
            logon: false,
            ..State::default()
        };
        settle_former(&mut state, &[PathBuf::from("/a")], false);
        assert_eq!(state.former.len(), 2);
        settle_former(&mut state, &[PathBuf::from("/a")], true);
        assert_eq!(state.former, BTreeSet::from(["/b".to_owned()]));
    }

    #[test]
    fn state_round_trips_and_broken_files_mean_unregistered() {
        let dir = std::env::temp_dir().join(format!("remnifold-reg-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        assert_eq!(load(&dir), State::default());
        let state = State {
            executable: Some("/A.app/x".into()),
            version: Some("9.0.0".into()),
            done: ["codex".to_string()].into(),
            logon: true,
            recall: Some(false),
            skipped: BTreeMap::new(),
            former: BTreeSet::new(),
        };
        save(&dir, &state).unwrap();
        assert_eq!(load(&dir), state);
        let moved = fresh_state(&state, "/B.app/x");
        assert_eq!(moved.former, BTreeSet::from(["/A.app/x".to_string()]));
        save(&dir, &moved).unwrap();
        assert_eq!(load(&dir), moved);
        assert_eq!(
            fresh_state(&moved, "/A.app/x").former,
            BTreeSet::from(["/B.app/x".to_string()])
        );
        save(&dir, &state).unwrap();
        forget_except(&dir, &["codex", "claude"], false).unwrap();
        assert_eq!(load(&dir).done, BTreeSet::from(["codex".to_string()]));
        forget_except(&dir, &[], false).unwrap();
        assert!(!dir.join(STATE_FILE).exists());
        let state = skipped(
            &registered_state(),
            &[("claude", "toolport"), ("codex", "off")],
        );
        save(&dir, &state).unwrap();
        assert_eq!(load(&dir), state);
        fs::write(dir.join(STATE_FILE), b"{ broken").unwrap();
        assert_eq!(load(&dir), State::default());
        assert!(forget(&dir).unwrap());
        assert!(!forget(&dir).unwrap());
        let legacy = parse(
            br#"{"executable":"/A.app/x","version":"1.0.0","done":["claude"],"logon":true,"recall":false}"#,
        );
        assert!(legacy.skipped.is_empty());
        assert_eq!(legacy.done, BTreeSet::from(["claude".to_string()]));
        let odd = parse(br#"{"skipped":{"claude":"toolport","codex":"later","x":1}}"#);
        assert_eq!(odd.skipped.len(), 1);
    }

    #[test]
    fn a_new_install_in_auto_with_both_served_skips_both_for_toolport() {
        let plan = fresh_plan(McpMode::Auto, served);
        assert_eq!((plan.fresh, plan.tools), (true, Vec::<&str>::new()));
        assert_eq!(
            plan.skips,
            vec![("claude", "toolport"), ("codex", "toolport")]
        );
    }

    #[test]
    fn a_new_install_in_auto_with_only_claude_served_skips_claude_and_registers_codex() {
        let plan = fresh_plan(McpMode::Auto, claude_only_served);
        assert_eq!(plan.tools, vec!["codex"]);
        assert_eq!(plan.skips, vec![("claude", "toolport")]);
    }

    #[test]
    fn an_unknown_detection_in_auto_registers_directly() {
        assert_eq!(
            fresh_plan(McpMode::Auto, |_| Detection::Unknown("x".into())).tools,
            vec!["claude", "codex"]
        );
    }

    #[test]
    fn direct_ignores_the_detection_and_registers_both() {
        let plan = fresh_plan(McpMode::Direct, served);
        assert_eq!(plan.tools, vec!["claude", "codex"]);
        assert_eq!(plan.skips, Vec::<(&str, &str)>::new());
    }

    #[test]
    fn off_registers_nothing_directly_and_remembers_off_as_the_reason() {
        let plan = fresh_plan(McpMode::Off, served);
        assert_eq!(plan.tools, Vec::<&str>::new());
        assert_eq!(plan.skips, vec![("claude", "off"), ("codex", "off")]);
    }

    fn fresh_plan(mode: McpMode, detect: fn(&str) -> Detection) -> Plan {
        super::plan(
            &State::default(),
            "/A.app/x",
            "1.0.0",
            false,
            mode,
            |_| true,
            detect,
        )
        .unwrap()
    }

    fn claude_only_served(tool: &str) -> Detection {
        if tool == "claude" {
            served(tool)
        } else {
            Detection::NotServed
        }
    }

    #[test]
    fn an_update_refreshes_the_hooks_of_a_skipped_claude_without_touching_the_rest() {
        let state = skipped(
            &registered_state(),
            &[("claude", "toolport"), ("codex", "toolport")],
        );
        let update = super::plan(
            &state,
            "/A.app/x",
            "1.0.1",
            false,
            McpMode::Auto,
            |_| true,
            served,
        );
        assert_eq!(
            update,
            Some(Plan {
                fresh: false,
                logon: true,
                tools: vec![],
                skips: vec![],
                refresh_hooks: true
            })
        );
        let claude_done = State {
            done: ["claude".to_string()].into(),
            ..skipped(&state, &[("codex", "toolport")])
        };
        assert!(
            plan(&claude_done, "/A.app/x", "1.0.1", false, |_| false)
                .unwrap()
                .refresh_hooks
        );
        assert_eq!(
            super::plan(
                &state,
                "/A.app/x",
                "1.0.0",
                false,
                McpMode::Auto,
                |_| true,
                served
            ),
            None
        );
    }

    #[test]
    fn a_skipped_toolport_registration_returns_to_direct_only_when_the_gateway_is_gone() {
        let state = State {
            done: ["codex".to_string()].into(),
            ..skipped(&registered_state(), &[("claude", "toolport")])
        };
        let decide = |detection: Detection, available: bool, mode| {
            super::plan(
                &state,
                "/A.app/x",
                "1.0.0",
                false,
                mode,
                move |tool| available && tool == "claude",
                move |_| detection.clone(),
            )
        };
        assert_eq!(
            decide(Detection::NotConnected, true, McpMode::Auto)
                .unwrap()
                .tools,
            vec!["claude"]
        );
        assert_eq!(decide(Detection::NotConnected, false, McpMode::Auto), None);
        for detection in [
            Detection::NotServed,
            Detection::Unknown("x".into()),
            served("claude"),
        ] {
            assert_eq!(decide(detection, true, McpMode::Auto), None);
        }
        assert_eq!(
            decide(served("claude"), true, McpMode::Direct)
                .unwrap()
                .tools,
            vec!["claude"]
        );
        assert_eq!(decide(Detection::NotConnected, true, McpMode::Off), None);
    }

    #[test]
    fn skipped_off_is_judged_again_as_new_when_the_mode_returns_to_auto() {
        let state = skipped(&registered_state(), &[("claude", "off"), ("codex", "off")]);
        let auto = |detect: fn(&str) -> Detection| {
            super::plan(
                &state,
                "/A.app/x",
                "1.0.0",
                false,
                McpMode::Auto,
                |_| true,
                detect,
            )
            .unwrap()
        };
        let plan = auto(served);
        assert!(plan.tools.is_empty());
        assert_eq!(
            plan.skips,
            vec![("claude", "toolport"), ("codex", "toolport")]
        );
        assert_eq!(
            auto(|_| Detection::NotConnected).tools,
            vec!["claude", "codex"]
        );
    }

    fn elsewhere(_: &str) -> Detection {
        Detection::ServedElsewhere {
            server_id: "remnifold-2".into(),
            command: "C:/other/r.exe".into(),
        }
    }

    #[test]
    fn toolport_foreign_is_recorded_and_judged_every_start_in_auto() {
        let plan_for = |state: &State, available: bool, detect: fn(&str) -> Detection| {
            super::plan(
                state,
                "/A.app/x",
                "1.0.0",
                false,
                McpMode::Auto,
                move |_| available,
                detect,
            )
        };
        let fresh = plan_for(&State::default(), true, elsewhere).unwrap();
        assert!(fresh.tools.is_empty());
        assert_eq!(
            fresh.skips,
            vec![
                ("claude", "toolport-foreign"),
                ("codex", "toolport-foreign")
            ]
        );
        let toolport = skipped(
            &registered_state(),
            &[("claude", "toolport"), ("codex", "toolport")],
        );
        let toolport = State {
            done: BTreeSet::new(),
            ..toolport
        };
        assert_eq!(
            plan_for(&toolport, false, elsewhere).unwrap().skips,
            vec![
                ("claude", "toolport-foreign"),
                ("codex", "toolport-foreign")
            ]
        );
        let foreign = State {
            done: BTreeSet::new(),
            ..skipped(
                &registered_state(),
                &[
                    ("claude", "toolport-foreign"),
                    ("codex", "toolport-foreign"),
                ],
            )
        };
        assert_eq!(
            plan_for(&foreign, false, served).unwrap().skips,
            vec![("claude", "toolport"), ("codex", "toolport")]
        );
        for detect in [
            elsewhere as fn(&str) -> Detection,
            |_| Detection::NotServed,
            |_| Detection::Unknown("x".into()),
        ] {
            assert_eq!(plan_for(&foreign, true, detect), None);
        }
        assert_eq!(
            plan_for(&foreign, true, |_| Detection::NotConnected)
                .unwrap()
                .tools,
            vec!["claude", "codex"]
        );
        assert_eq!(plan_for(&foreign, false, |_| Detection::NotConnected), None);
        let mode = |mode| {
            super::plan(
                &foreign,
                "/A.app/x",
                "1.0.0",
                false,
                mode,
                |_| true,
                elsewhere,
            )
        };
        assert_eq!(
            mode(McpMode::Direct).unwrap().tools,
            vec!["claude", "codex"]
        );
        assert_eq!(mode(McpMode::Off), None);
    }

    #[test]
    fn a_foreign_claude_keeps_its_reason_when_the_hooks_are_retried() {
        let failed = State {
            recall: None,
            done: BTreeSet::new(),
            ..skipped(
                &registered_state(),
                &[
                    ("claude", "toolport-foreign"),
                    ("codex", "toolport-foreign"),
                ],
            )
        };
        for (mode, detect) in [
            (McpMode::Auto, elsewhere as fn(&str) -> Detection),
            (McpMode::Auto, |_| Detection::NotServed),
            (McpMode::Off, elsewhere),
        ] {
            let plan =
                super::plan(&failed, "/A.app/x", "1.0.0", false, mode, |_| true, detect).unwrap();
            assert!(plan.tools.is_empty());
            assert_eq!(plan.skips, vec![("claude", "toolport-foreign")]);
        }
        let parsed = parse(br#"{"skipped":{"claude":"toolport-foreign","codex":"future"}}"#);
        assert_eq!(parsed.skipped.len(), 1);
        assert_eq!(parsed.skipped["claude"], "toolport-foreign");
    }

    #[test]
    fn a_skipped_claude_whose_hook_integration_failed_retries_the_hooks_even_when_off() {
        let failed = State {
            recall: None,
            ..skipped(&registered_state(), &[("claude", "off"), ("codex", "off")])
        };
        let retry = |mode| super::plan(&failed, "/A.app/x", "1.0.0", false, mode, |_| true, served);
        let plan = retry(McpMode::Off).unwrap();
        assert!(plan.tools.is_empty());
        assert_eq!(plan.skips, vec![("claude", "off")]);
        let done = State {
            recall: Some(false),
            ..failed.clone()
        };
        assert_eq!(
            super::plan(
                &done,
                "/A.app/x",
                "1.0.0",
                false,
                McpMode::Off,
                |_| true,
                served
            ),
            None
        );
        let toolport = State {
            recall: None,
            ..skipped(&registered_state(), &[("claude", "toolport")])
        };
        let plan = super::plan(
            &toolport,
            "/A.app/x",
            "1.0.0",
            false,
            McpMode::Auto,
            |_| true,
            served,
        )
        .unwrap();
        assert_eq!(
            plan.skips,
            vec![("claude", "toolport"), ("codex", "toolport")]
        );
    }

    #[test]
    fn an_unfinished_client_is_handled_by_the_mode_when_it_is_processed_later() {
        let state = State {
            done: ["claude".to_string()].into(),
            ..registered_state()
        };
        let later = |mode, available: bool, detect: fn(&str) -> Detection| {
            super::plan(
                &state,
                "/A.app/x",
                "1.0.0",
                false,
                mode,
                move |_| available,
                detect,
            )
        };
        assert_eq!(
            later(McpMode::Auto, true, served).unwrap().skips,
            vec![("codex", "toolport")]
        );
        assert_eq!(
            later(McpMode::Auto, true, |_| Detection::NotServed)
                .unwrap()
                .tools,
            vec!["codex"]
        );
        assert_eq!(
            later(McpMode::Auto, false, |_| panic!("no CLI, no detection")),
            None
        );
        let direct = later(McpMode::Direct, true, |_| panic!("direct does not detect")).unwrap();
        assert_eq!(direct.tools, vec!["codex"]);
        assert_eq!(
            later(McpMode::Off, true, served).unwrap().skips,
            vec![("codex", "off")]
        );
    }

    #[test]
    fn a_skipped_off_client_without_its_cli_is_not_judged_when_the_mode_returns_to_auto() {
        let state = skipped(&registered_state(), &[("claude", "off")]);
        let plan = super::plan(
            &state,
            "/A.app/x",
            "1.0.0",
            false,
            McpMode::Auto,
            |_| false,
            |_| panic!("no CLI, no detection"),
        );
        assert_eq!(plan, None);
    }

    #[test]
    fn done_is_never_dropped_and_not_judged_in_any_mode() {
        let state = registered_state();
        for mode in [McpMode::Auto, McpMode::Direct, McpMode::Off] {
            let plan = super::plan(
                &state,
                "/A.app/x",
                "1.0.0",
                false,
                mode,
                |_| true,
                |_| panic!("done registrations must not be judged"),
            );
            assert_eq!(plan, None, "{mode:?}");
        }
    }
}
