//! 単独アプリとして導入した Remnifold を、Claude Code・Codex へ登録する。
//!
//! 登録はどれも導入先の固定の実行ファイル（crate::paths::app_executable）を指し、更新で版が変わっても
//! 登録をやり直さなくてよい。既定では登録内容を表示するだけで、--apply を付けたときだけ書き込む。
//!
//! Claude Code:
//! - MCP サーバーは公式 CLI（`claude mcp add --scope user`）で登録する。CLI が見つからなければ、
//!   実行すべきコマンドを表示して利用者に任せる（設定ファイルを直接書き換えない）。
//! - フック（SessionStart・UserPromptSubmit・Stop・PreToolUse）は settings.json へ統合する。
//!   既存の Remnifold 用の項目（旧ランチャー経由を含む）だけを置き換え、他の設定は保つ。
//!   自動想起（`recallMode`）が off のときは、想起だけに使う SessionStart・UserPromptSubmit を登録せず、
//!   既にある Remnifold の項目も外す（保存の Stop と読み取り許可の PreToolUse は残す）。
//!   壊れた settings.json は書き換えずに止め、初回の書換え前に元の内容を退避する。
//!
//! Codex:
//! - MCP サーバーを公式 CLI（`codex mcp add`）で登録する。フックはプラグイン以外から登録する公式手段が
//!   無いため登録しない（索引の自動想起と保存は Claude Code のフックで行う）。
//!
//! 解除（`--remove`）は、登録の逆を自分の項目だけに行う。settings.json の他のフック・設定、他の MCP 登録は
//! 保つ。Setup（Velopack）版のインストール・更新・アンインストールの各フックからは、
//! [`register_tool_for_setup`] / [`unregister_for_setup`] を通して同じ処理を呼ぶ（失敗しても例外にせず、
//! 結果を文字列で返す。フックの失敗でインストールや更新を止めないため）。
use crate::common::home_dir;
use anyhow::{Result, bail, ensure};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    ffi::OsStr,
    fs,
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

/// Setup（Velopack）のフックから呼ぶ CLI 1回あたりの上限（既定）。Velopack はインストール・アンインストール後の
/// フックを30秒、更新後のフックを15秒で打ち切る。1回を3秒に制限し（remove と add の間で打ち切られると登録が
/// 消えたままになるため、無制限に待たせない）、更新後のフックはさらに合計の時間予算（`app_update::registration`）で
/// 次の CLI の登録を始める前に打ち切る。これで全体が15秒に収まる。
pub const HOOK_CLI_TIMEOUT: Duration = Duration::from_secs(3);

/// フック以外（ログオン時の `update-apply`・引数なしの起動・`mcp` の背景スレッド）で登録をやり直すときの上限。
/// Velopack の打ち切りが無いので長めにし、フックで3秒に収まらなかった登録をここで完了させる。
pub const RETRY_CLI_TIMEOUT: Duration = Duration::from_secs(30);

/// このプロセスで、時間制限付きの CLI 呼び出し（`bounded`）に使う上限（ミリ秒）。プロセスごとに役割が1つ
/// （フック・ログオン時の適用・MCP など）なので、起動の入口で一度だけ [`set_cli_timeout`] で決める。
static CLI_TIMEOUT_MS: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(HOOK_CLI_TIMEOUT.as_millis() as u64);

/// 時間制限付きの CLI 呼び出しの上限を変える（フック以外の入口から、登録をやり直す前に呼ぶ）。
pub fn set_cli_timeout(timeout: Duration) {
    CLI_TIMEOUT_MS.store(
        timeout.as_millis() as u64,
        std::sync::atomic::Ordering::SeqCst,
    );
}

fn cli_timeout() -> Duration {
    Duration::from_millis(CLI_TIMEOUT_MS.load(std::sync::atomic::Ordering::SeqCst))
}

/// CLI を1回実行する。終了コード 0 なら標準出力を返し、非 0 なら None。起動できない・時間切れは Err。
/// `bounded` のときは、子プロセスの木ごと時間で打ち切る（フック用）。
fn run_cli<S: AsRef<OsStr>>(cli: &Path, args: &[S], bounded: bool) -> Result<Option<String>> {
    let mut command = Command::new(cli);
    command.args(args);
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    if let Some(dir) = cli.parent() {
        let mut paths = vec![dir.to_path_buf()];
        if let Some(existing) = std::env::var_os("PATH") {
            paths.extend(std::env::split_paths(&existing));
        }
        if let Ok(joined) = std::env::join_paths(paths) {
            command.env("PATH", joined);
        }
    }
    if bounded {
        return match crate::updater::process::run(command, cli_timeout(), 64 * 1024) {
            Ok(stdout) => Ok(Some(String::from_utf8_lossy(&stdout).into_owned())),
            Err(error) if error.to_string() == "CLI_FAILED" => Ok(None),
            Err(error) => Err(error),
        };
    }
    let output = command
        .output()
        .map_err(|_| anyhow::anyhow!("The command could not be started."))?;
    Ok(output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).into_owned()))
}

/// 登録するフック。マッチャー・タイムアウト・非同期・表示文言はパッケージの hooks.json と揃える。
/// 最後の値は、自動想起（注入）だけに使うフックか（`recallMode` が off なら登録しない）。
/// イベント名・マッチャー・タイムアウト（秒）・非同期・表示文言・想起専用か。
type HookDef = (
    &'static str,
    Option<&'static str>,
    u64,
    bool,
    &'static str,
    bool,
);

const HOOKS: [HookDef; 4] = [
    (
        "PreToolUse",
        Some("^mcp__remnifold__|^mcp__toolport__toolport_(call_tool|run_script)$"),
        5,
        false,
        "Checking tool access...",
        false,
    ),
    (
        "SessionStart",
        None,
        30,
        false,
        "Loading memory index...",
        true,
    ),
    (
        "UserPromptSubmit",
        None,
        12,
        false,
        "Searching memory index...",
        true,
    ),
    ("Stop", None, 120, true, "Saving memory index...", false),
];

/// 自動想起（注入）が有効か。フックの実行時（`hooks::run_hook`）と同じ判定にする: 接続設定を読めない
/// ときも同じ代わりの設定から [`crate::common::read_settings`] で `recallMode` を読み、無ければ off。
pub fn recall_enabled() -> bool {
    setup_settings().recall
}

/// Claude Code・Codex への MCP の自動登録の方針（`remnifold.json` の `mcpRegistration`）。
/// `Auto`（既定）は Toolport が既に提供しているクライアントへの新しい直接登録を省き、`Direct` は常に直接登録し、
/// `Off` は自動の追加・修復をしない（アンインストール時の解除は続ける）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum McpMode {
    #[default]
    Auto,
    Direct,
    Off,
}

impl McpMode {
    /// 設定値から方針を決める。無い（null）は `Auto`。小文字の完全一致（`auto`/`direct`/`off`）だけを受け付け、大文字・前後の空白付きなど不正な値は `Auto` とし、2つ目を false にする。
    pub fn from_setting(value: &Value) -> (McpMode, bool) {
        match value {
            Value::Null => (McpMode::Auto, true),
            Value::String(text) => match text.as_str() {
                "auto" => (McpMode::Auto, true),
                "direct" => (McpMode::Direct, true),
                "off" => (McpMode::Off, true),
                _ => (McpMode::Auto, false),
            },
            _ => (McpMode::Auto, false),
        }
    }
}

/// Setup の登録が使う接続設定（1回だけ読み、判定と書き込みで同じ値を使う）。
#[derive(Debug, Clone, Copy)]
pub struct SetupSettings {
    /// 自動想起（注入）が有効か。
    pub recall: bool,
    /// MCP の自動登録の方針。
    pub mode: McpMode,
    /// `mcpRegistration` が不正な値で、`Auto` として扱ったか（ログ用）。
    pub invalid_mode: bool,
}

/// 接続設定（`remnifold.json`）から [`SetupSettings`] を読む。読めないときは [`recall_enabled`] と同じ代わりの設定を使う。
pub fn setup_settings() -> SetupSettings {
    use crate::common::{Config, codex_home, load_config, read_settings};
    let config = load_config(None).unwrap_or_else(|_| Config {
        base_url: String::new(),
        api_key: String::new(),
        raw: json!({}),
        codex_home: codex_home(),
        roots: crate::paths::Roots::current(),
    });
    let settings = read_settings(&config);
    let (mode, valid) = McpMode::from_setting(&settings["mcpRegistration"]);
    SetupSettings {
        recall: settings["recallMode"] != "off",
        mode,
        invalid_mode: !valid,
    }
}

/// Toolport の判定が Remnifold の MCP サーバーを見分けるための製品情報。
pub const TOOLPORT_PRODUCT: crate::toolport::Product = crate::toolport::Product {
    binary_stem: "remnifold",
    mode_arg: "mcp",
};

/// 手動の `connect` の結果へ、Toolport が既に提供している場合の重複の通知を付ける（登録は止めない）。
/// `sameExecutable` は、提供が登録する実行ファイルと同じ実体か（`Served` は true、別の実行ファイル
/// `ServedElsewhere` は false）。どちらも `duplicate: true`。
fn attach_toolport_notice(result: &mut Value, detection: crate::toolport::Detection) {
    use crate::toolport::Detection;
    let (server_id, command, same) = match detection {
        Detection::Served { server_id, command } => (server_id, command, true),
        Detection::ServedElsewhere { server_id, command } => (server_id, command, false),
        _ => return,
    };
    result["toolport"] = json!({
        "serverId": server_id,
        "command": command,
        "duplicate": true,
        "sameExecutable": same
    });
}

/// `recall` のときに登録するフックのイベント名。
fn registered_events(recall: bool) -> Vec<&'static str> {
    HOOKS
        .iter()
        .filter(|hook| recall || !hook.5)
        .map(|hook| hook.0)
        .collect()
}

pub fn run(args: &[String]) -> Result<()> {
    let Some(tool) = args.first().map(String::as_str) else {
        bail!(
            "Usage: remnifold connect <claude-code|codex> [--remove] [--apply] [--executable <path>] [--cli <path>]"
        );
    };
    if matches!(tool, "--help" | "-h") {
        println!(
            "{}",
            crate::locale::tr_with(
                "connect.help",
                &[(
                    "executable",
                    &crate::paths::app_executable(&crate::paths::app_root())
                        .display()
                        .to_string()
                )]
            )
        );
        return Ok(());
    }
    let mut apply = false;
    let mut remove = false;
    let mut executable = None;
    let mut cli = None;
    let mut index = 1;
    while index < args.len() {
        match args[index].as_str() {
            "--apply" => apply = true,
            "--remove" => remove = true,
            "--executable" | "--cli" => {
                let flag = args[index].clone();
                index += 1;
                let value = args
                    .get(index)
                    .filter(|v| !v.starts_with("--"))
                    .ok_or_else(|| anyhow::anyhow!("{flag} requires a value."))?;
                let path = crate::common::absolute_path(Path::new(value))?;
                if flag == "--executable" {
                    executable = Some(path);
                } else {
                    cli = Some(path);
                }
            }
            _ => bail!("Unknown connect option. Use remnifold connect --help."),
        }
        index += 1;
    }
    if remove {
        let result = match tool {
            "claude-code" => claude_code_remove(executable.as_deref(), cli, apply, false)?,
            "codex" => codex_remove(executable.as_deref(), &[], cli, apply, false)?,
            _ => bail!("Unknown tool. Use claude-code or codex."),
        };
        println!("{}", serde_json::to_string_pretty(&result)?);
        return Ok(());
    }
    let executable =
        executable.unwrap_or_else(|| crate::paths::app_executable(&crate::paths::app_root()));
    ensure!(
        executable.is_file(),
        "Remnifold is not installed at {}. Run remnifold install --version <version> --apply first.",
        executable.display()
    );
    let (mut result, client) = match tool {
        "claude-code" => (
            claude_code(&executable, cli, apply, false, recall_enabled(), &[])?,
            crate::toolport::ClientId::ClaudeCode,
        ),
        "codex" => (
            codex(&executable, cli, apply, false)?,
            crate::toolport::ClientId::Codex,
        ),
        _ => bail!("Unknown tool. Use claude-code or codex."),
    };
    attach_toolport_notice(
        &mut result,
        crate::toolport::detect(
            &TOOLPORT_PRODUCT,
            client,
            &crate::toolport::Env::process(),
            &executable.to_string_lossy(),
        ),
    );
    println!("{}", serde_json::to_string_pretty(&result)?);
    Ok(())
}

/// フックのコマンド文字列。Claude Code は Windows でも Git Bash でフックを実行するため、
/// 区切りを / にした実行ファイルのパスを二重引用符で囲む。引用を壊す文字を含むパスは拒否する。
fn hook_command(executable: &Path, event: &str) -> Result<String> {
    let path = executable.to_string_lossy().replace('\\', "/");
    ensure!(
        !path.contains(['"', '$', '`', '\n', '\r', '\\']),
        "The Remnifold executable path contains characters that cannot be used in a hook command."
    );
    Ok(format!("\"{path}\" hook {event}"))
}

/// このフックのコマンドが、`executable` を呼ぶ登録そのものか。
fn is_hook_of(hook: &Value, event: &str, executable: &Path) -> bool {
    let command = hook["command"].as_str().unwrap_or("").trim();
    hook_command(executable, event)
        .is_ok_and(|ours| normalize_for_match(command) == normalize_for_match(&ours))
}

/// このフック1個が Remnifold の登録か（旧ランチャー経由と、`executable` を呼ぶ登録を含む）。
fn is_remnifold_hook(hook: &Value, event: &str, executable: Option<&Path>) -> bool {
    let command = hook["command"].as_str().unwrap_or("").trim();
    (command.to_ascii_lowercase().contains("remnifold")
        && command.ends_with(&format!(" hook {event}")))
        || executable.is_some_and(|executable| is_hook_of(hook, event, executable))
}

/// 各項目の `hooks` から `ours` に当たるフックだけを除き、この除去で空になった項目を消す。
fn strip_hooks(entries: &mut Vec<Value>, ours: impl Fn(&Value) -> bool) {
    entries.retain_mut(|entry| {
        let Some(hooks) = entry.get_mut("hooks").and_then(Value::as_array_mut) else {
            return true;
        };
        let before = hooks.len();
        hooks.retain(|hook| !ours(hook));
        hooks.len() == before || !hooks.is_empty()
    });
}

/// settings.json の値へ Remnifold のフックを統合する（何度実行しても同じ結果になる）。
/// `recall` が false なら想起用のフックは登録せず、既にある Remnifold の項目を外す（空になったイベントは消す）。
#[cfg(test)]
fn merge_hooks(settings: &mut Value, executable: &Path, recall: bool) -> Result<()> {
    merge_hooks_replacing(settings, executable, &[], recall)
}

/// [`merge_hooks`] の本体。`former`（実体の無い以前の実行ファイル）を呼ぶフックも置き換える。
fn merge_hooks_replacing(
    settings: &mut Value,
    executable: &Path,
    former: &[PathBuf],
    recall: bool,
) -> Result<()> {
    ensure!(
        settings.is_object(),
        "Claude Code settings must be a JSON object; it was not changed."
    );
    if settings.get("hooks").is_none() {
        settings["hooks"] = json!({});
    }
    ensure!(
        settings["hooks"].is_object(),
        "Claude Code settings has a non-object \"hooks\" value; it was not changed."
    );
    for (event, matcher, timeout, asynchronous, status, recall_only) in HOOKS {
        let mut entries = match settings["hooks"].get(event) {
            None => Vec::new(),
            Some(Value::Array(items)) => items.clone(),
            Some(_) => bail!(
                "Claude Code settings has a non-array hooks.{event} value; it was not changed."
            ),
        };
        strip_hooks(&mut entries, |hook| {
            is_remnifold_hook(hook, event, Some(executable))
                || former.iter().any(|former| is_hook_of(hook, event, former))
        });
        if recall_only && !recall {
            if entries.is_empty() {
                settings["hooks"]
                    .as_object_mut()
                    .expect("checked above")
                    .remove(event);
            } else {
                settings["hooks"][event] = Value::Array(entries);
            }
            continue;
        }
        let mut hook = json!({
            "type":"command",
            "command": hook_command(executable, event)?,
            "timeout": timeout,
            "statusMessage": status
        });
        if asynchronous {
            hook["async"] = json!(true);
        }
        let mut entry = json!({"hooks":[hook]});
        if let Some(matcher) = matcher {
            entry["matcher"] = json!(matcher);
        }
        entries.push(entry);
        settings["hooks"][event] = Value::Array(entries);
    }
    Ok(())
}

fn claude_settings_path() -> PathBuf {
    std::env::var_os("CLAUDE_CONFIG_DIR")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| home_dir().join(".claude"))
        .join("settings.json")
}

/// Claude Code の settings.json を読む。無ければ None。
fn read_claude_settings(path: &Path) -> Result<Option<Value>> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => bail!("Claude Code settings could not be read."),
    };
    serde_json::from_slice::<Value>(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes))
        .map(Some)
        .map_err(|_| anyhow::anyhow!("Claude Code settings is not valid JSON; it was not changed."))
}

/// Claude Code の settings.json を書き換える。元のファイルがあり退避がまだ無いときだけ、
/// 利用者が戻せるように元の内容を退避し、その退避先を返す。
fn write_claude_settings(path: &Path, settings: &Value) -> Result<Option<PathBuf>> {
    let backup = path.with_file_name("settings.json.remnifold-backup");
    let copied = path.exists() && !backup.exists();
    if copied {
        fs::copy(path, &backup)?;
    }
    replace_settings_file(
        path,
        &[serde_json::to_vec_pretty(settings)?, b"\n".to_vec()].concat(),
    )?;
    Ok(copied.then_some(backup))
}

/// settings.json を置き換える。リンクは実体へ書き、Unix では元の権限を保つ（秘密値を含みうるため）。
fn replace_settings_file(path: &Path, bytes: &[u8]) -> Result<()> {
    use std::io::Write;
    let target = match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => fs::canonicalize(path).map_err(|_| {
            anyhow::anyhow!(
                "Claude Code settings is a link that cannot be resolved; it was not changed."
            )
        })?,
        _ => path.to_path_buf(),
    };
    let parent = target
        .parent()
        .ok_or_else(|| anyhow::anyhow!("Claude Code settings has no parent folder."))?;
    fs::create_dir_all(parent)?;
    let temporary = parent.join(format!(".remnifold-{}.tmp", uuid::Uuid::new_v4()));
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    let permissions = fs::metadata(&target).ok().map(|meta| meta.permissions());
    #[cfg(unix)]
    if permissions.is_some() {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut output = options.open(&temporary)?;
    let written = (|| -> std::io::Result<()> {
        output.write_all(bytes)?;
        #[cfg(unix)]
        if let Some(permissions) = permissions {
            output.set_permissions(permissions)?;
        }
        output.sync_all()?;
        drop(output);
        fs::rename(&temporary, &target)
    })();
    if written.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    Ok(written?)
}

fn claude_code(
    executable: &Path,
    cli: Option<PathBuf>,
    apply: bool,
    bounded: bool,
    recall: bool,
    former: &[PathBuf],
) -> Result<Value> {
    let mut result = claude_hooks(executable, former, apply, recall)?;
    let mcp_args = mcp_add_args(executable, true);
    result["mcpCommand"] = json!(format!("claude {}", display_args(&mcp_args)));
    if !apply {
        return Ok(result);
    }
    result["mcp"] = register_mcp(
        cli.or_else(|| find_cli("claude")),
        &mcp_args,
        true,
        bounded,
        short_limit(bounded),
    )?;
    Ok(result)
}

/// この呼び出しが、打ち切りの早いフックの上限で動くか。
pub(crate) fn short_limit(bounded: bool) -> bool {
    bounded && cli_timeout() <= HOOK_CLI_TIMEOUT
}

/// Claude Code のフック（settings.json）だけを統合する。MCP の登録（CLI）は行わない。
/// Toolport が MCP を提供している・自動登録を止めている場合でも、フックは統合する。
fn claude_hooks(executable: &Path, former: &[PathBuf], apply: bool, recall: bool) -> Result<Value> {
    claude_hooks_replacing_at(claude_settings_path(), executable, former, apply, recall)
}

#[cfg(test)]
fn claude_hooks_at(
    settings_path: PathBuf,
    executable: &Path,
    apply: bool,
    recall: bool,
) -> Result<Value> {
    claude_hooks_replacing_at(settings_path, executable, &[], apply, recall)
}

fn claude_hooks_replacing_at(
    settings_path: PathBuf,
    executable: &Path,
    former: &[PathBuf],
    apply: bool,
    recall: bool,
) -> Result<Value> {
    let mut settings = read_claude_settings(&settings_path)?.unwrap_or_else(|| json!({}));
    let before = settings.clone();
    merge_hooks_replacing(&mut settings, executable, former, recall)?;
    let mut result = json!({
        "tool":"claude-code",
        "applied":apply,
        "executable":executable,
        "settings":settings_path,
        "hooks": registered_events(recall),
        "recallHooks": recall,
        "hooksChanged": settings != before
    });
    if !apply {
        return Ok(result);
    }
    if settings != before
        && let Some(backup) = write_claude_settings(&settings_path, &settings)?
    {
        result["backup"] = json!(backup);
    }
    Ok(result)
}

fn codex(executable: &Path, cli: Option<PathBuf>, apply: bool, bounded: bool) -> Result<Value> {
    let mcp_args = mcp_add_args(executable, false);
    let mut result = json!({
        "tool":"codex",
        "applied":apply,
        "executable":executable,
        "mcpCommand": format!("codex {}", display_args(&mcp_args)),
        "hooks":"not registered: Codex has no supported way to register hooks outside plugins"
    });
    if apply {
        result["mcp"] = register_mcp(
            cli.or_else(|| find_cli("codex")),
            &mcp_args,
            false,
            bounded,
            short_limit(bounded),
        )?;
    }
    Ok(result)
}

/// パスを比較用に正規化する（区切りを / に揃え、小文字にする。Windows のパスは大小を区別しない）。
fn normalize_for_match(text: &str) -> String {
    text.replace('\\', "/").to_ascii_lowercase()
}

/// このフックのコマンドが、指定の実行ファイルを指しているか。
fn hook_points_at(hook: &Value, executable: &Path) -> bool {
    normalize_for_match(hook["command"].as_str().unwrap_or(""))
        .contains(&normalize_for_match(&executable.to_string_lossy()))
}

/// `former`（実体の無い以前の実行ファイル）を呼ぶ登録そのもののフックを取り除く。
fn remove_former_hooks(settings: &mut Value, former: &Path) -> Result<()> {
    let Some(map) = settings.get_mut("hooks").and_then(Value::as_object_mut) else {
        return Ok(());
    };
    for (event, ..) in HOOKS {
        if let Some(items) = map.get_mut(event).and_then(Value::as_array_mut) {
            strip_hooks(items, |hook| is_hook_of(hook, event, former));
            if items.is_empty() {
                map.remove(event);
            }
        }
    }
    if map.is_empty() {
        settings
            .as_object_mut()
            .expect("hooks was found in an object")
            .remove("hooks");
    }
    Ok(())
}

/// settings.json の値から Remnifold のフックだけを取り除く（何度実行しても同じ結果になる）。
/// `only_executable` を指定すると、その実行ファイルを指すフックに限る。空になったイベントと
/// `hooks` は削除する。形が想定外（配列でない等）の部分は触らない。
fn remove_hooks(settings: &mut Value, only_executable: Option<&Path>) -> Result<()> {
    ensure!(
        settings.is_object(),
        "Claude Code settings must be a JSON object; it was not changed."
    );
    let Some(hooks) = settings.get_mut("hooks") else {
        return Ok(());
    };
    ensure!(
        hooks.is_object(),
        "Claude Code settings has a non-object \"hooks\" value; it was not changed."
    );
    let map = hooks.as_object_mut().expect("checked above");
    for (event, ..) in HOOKS {
        let Some(entries) = map.get_mut(event) else {
            continue;
        };
        let Some(items) = entries.as_array_mut() else {
            bail!("Claude Code settings has a non-array hooks.{event} value; it was not changed.");
        };
        strip_hooks(items, |hook| {
            is_remnifold_hook(hook, event, only_executable)
                && only_executable.is_none_or(|exe| hook_points_at(hook, exe))
        });
        if items.is_empty() {
            map.remove(event);
        }
    }
    if map.is_empty() {
        settings
            .as_object_mut()
            .expect("checked above")
            .remove("hooks");
    }
    Ok(())
}

/// MCP の登録が、指定の実行ファイルを指しているか（`mcp get remnifold` の出力で確かめる）。
/// CLI が非 0 で終わる（登録が無い）ときは false、確かめられない（起動の失敗・時間切れ・出力超過）ときは Err。
fn mcp_points_at(cli: &Path, executables: &[&Path], bounded: bool) -> Result<bool> {
    Ok(
        run_cli(cli, &["mcp", "get", "remnifold"], bounded)?.is_some_and(|stdout| {
            let stdout = normalize_for_match(&stdout);
            executables
                .iter()
                .any(|path| stdout.contains(&normalize_for_match(&path.to_string_lossy())))
        }),
    )
}

fn unregister_mcp(
    cli: Option<PathBuf>,
    claude: bool,
    only_executable: Option<&Path>,
    former: &[PathBuf],
    bounded: bool,
) -> Result<Value> {
    let Some(cli) = cli else {
        return Ok(
            json!({"status":"manual","reason":"CLI not found; remove the remnifold MCP entry yourself"}),
        );
    };
    let unchecked = |_| anyhow::anyhow!("The MCP registration could not be checked.");
    if let Some(executable) = only_executable
        && !mcp_points_at(
            &cli,
            &std::iter::once(executable)
                .chain(former.iter().map(PathBuf::as_path))
                .collect::<Vec<_>>(),
            bounded,
        )
        .map_err(unchecked)?
    {
        return Ok(
            json!({"status":"kept","reason":"the remnifold MCP entry is absent or points at another executable"}),
        );
    }
    let mut remove = vec!["mcp", "remove", "remnifold"];
    if claude {
        remove.extend(["--scope", "user"]);
    }
    let removed = run_cli(&cli, &remove, bounded)
        .map_err(|_| anyhow::anyhow!("The MCP removal command could not be completed."))?;
    if removed.is_some() {
        return Ok(json!({"status":"removed","cli":cli}));
    }
    if run_cli(&cli, &["mcp", "get", "remnifold"], bounded)
        .map_err(unchecked)?
        .is_none()
    {
        return Ok(json!({"status":"absent","cli":cli}));
    }
    bail!("The MCP removal command failed.")
}

fn claude_code_remove(
    executable: Option<&Path>,
    cli: Option<PathBuf>,
    apply: bool,
    bounded: bool,
) -> Result<Value> {
    claude_code_remove_at(
        claude_settings_path(),
        &find_cli,
        executable,
        &[],
        cli,
        apply,
        bounded,
    )
}

/// `settings_path` と CLI の探索（`find`）を呼び出し側が決める形の [`claude_code_remove`]。
fn claude_code_remove_at(
    settings_path: PathBuf,
    find: &dyn Fn(&str) -> Option<PathBuf>,
    executable: Option<&Path>,
    former: &[PathBuf],
    cli: Option<PathBuf>,
    apply: bool,
    bounded: bool,
) -> Result<Value> {
    let existing = read_claude_settings(&settings_path)?;
    let exists = existing.is_some();
    let mut settings = existing.unwrap_or_else(|| json!({}));
    let before = settings.clone();
    remove_hooks(&mut settings, executable)?;
    for path in former {
        remove_former_hooks(&mut settings, path)?;
    }
    let mut result = json!({
        "tool":"claude-code",
        "action":"remove",
        "applied":apply,
        "settings":settings_path,
        "hooksChanged": settings != before,
        "mcpCommand":"claude mcp remove remnifold --scope user"
    });
    if !apply {
        return Ok(result);
    }
    if exists
        && settings != before
        && let Some(backup) = write_claude_settings(&settings_path, &settings)?
    {
        result["backup"] = json!(backup);
    }
    result["mcp"] = unregister_mcp(
        cli.or_else(|| find("claude")),
        true,
        executable,
        former,
        bounded,
    )?;
    Ok(result)
}

fn codex_remove(
    executable: Option<&Path>,
    former: &[PathBuf],
    cli: Option<PathBuf>,
    apply: bool,
    bounded: bool,
) -> Result<Value> {
    let mut result = json!({
        "tool":"codex",
        "action":"remove",
        "applied":apply,
        "mcpCommand":"codex mcp remove remnifold"
    });
    if apply {
        result["mcp"] = unregister_mcp(
            cli.or_else(|| find_cli("codex")),
            false,
            executable,
            former,
            bounded,
        )?;
    }
    Ok(result)
}

/// Setup 版が登録する CLI の名前（`claude` と `codex`）。Setup 版の登録は全 OS 共通で
/// `app_update::registration` が状態ファイルとあわせて [`register_tool_for_setup`] を呼ぶ。
pub const SETUP_TOOLS: [&str; 2] = ["claude", "codex"];

/// [`register_tool_for_setup`] の1つの CLI の結果。
pub struct SetupOutcome {
    /// CLI の名前（`claude` / `codex`）。
    pub tool: &'static str,
    /// 登録まで済んだか。CLI が見つからない・失敗した場合は false（次の機会に再試行してよい）。
    pub done: bool,
    /// 診断ログ用の1行。
    pub line: String,
}

/// 1つの CLI の登録に最悪でかかる時間。`mcp get`・`remove`・`add` の3回が、それぞれ上限まで待つ場合。
/// フックの時間予算（[`crate::app_update::registration`]）が、次の CLI を始めてよいかの判断に使う。
pub fn tool_registration_worst_case() -> Duration {
    cli_timeout() * 3
}

/// 指定の CLI を1つだけ登録する（Setup 版の登録で、未完了の CLI をやり直すために使う）。
/// 未知の名前は CLI が無いものとして扱う。どの失敗も例外にしない。`recall` は [`recall_enabled`] の値。
pub fn register_tool_for_setup(
    executable: &Path,
    tool: &'static str,
    recall: bool,
    former: &[PathBuf],
) -> SetupOutcome {
    let claude = tool == "claude";
    let Some(cli) = SETUP_TOOLS
        .contains(&tool)
        .then(|| find_cli(tool))
        .flatten()
    else {
        return SetupOutcome {
            tool,
            done: false,
            line: format!("{tool}: CLI not found; skipped"),
        };
    };
    let outcome = if claude {
        claude_code(executable, Some(cli), true, true, recall, former)
    } else {
        codex(executable, Some(cli), true, true)
    };
    match outcome {
        Ok(value) => SetupOutcome {
            tool,
            done: true,
            line: format!(
                "{tool}: {}",
                value["mcp"]["status"].as_str().unwrap_or("done")
            ),
        },
        Err(error) => SetupOutcome {
            tool,
            done: false,
            line: format!("{tool}: failed: {error}"),
        },
    }
}

/// 更新の後や自動想起の切り替えの後に、Claude Code の settings.json にある Remnifold のフックだけを
/// 最新の定義（`recall` に応じたイベント）へ張り直す。
/// CLI は呼ばない（MCP の登録は実行ファイルのパスが変わらない限り有効なままで、使用中のセッションの
/// 設定を CLI で外して付け直すことを避けるため）。この実行ファイルを指す Remnifold のフックが1つも
/// 無ければ（利用者が外した・未登録）、何も書かない。返す bool は、張り直しが済んだ（変更不要を含む）か。
pub fn refresh_claude_hooks_for_setup(
    executable: &Path,
    former: &[PathBuf],
    recall: bool,
) -> (bool, String) {
    match refresh_claude_hooks_at(&claude_settings_path(), executable, former, recall) {
        Ok(true) => (true, "claude: hooks updated".to_string()),
        Ok(false) => (true, "claude: hooks unchanged".to_string()),
        Err(error) => (false, format!("claude: hooks failed: {error}")),
    }
}

/// [`refresh_claude_hooks_for_setup`] の本体。書き換えたら true。
fn refresh_claude_hooks_at(
    settings_path: &Path,
    executable: &Path,
    former: &[PathBuf],
    recall: bool,
) -> Result<bool> {
    let Some(mut settings) = read_claude_settings(settings_path)? else {
        return Ok(false);
    };
    let ours = HOOKS.iter().any(|(event, ..)| {
        settings["hooks"][event].as_array().is_some_and(|items| {
            items
                .iter()
                .filter_map(|entry| entry["hooks"].as_array())
                .flatten()
                .any(|hook| {
                    (is_remnifold_hook(hook, event, Some(executable))
                        && hook_points_at(hook, executable))
                        || former.iter().any(|path| is_hook_of(hook, event, path))
                })
        })
    });
    if !ours {
        return Ok(false);
    }
    let before = settings.clone();
    merge_hooks_replacing(&mut settings, executable, former, recall)?;
    if settings == before {
        return Ok(false);
    }
    write_claude_settings(settings_path, &settings)?;
    Ok(true)
}

/// Toolport が MCP を提供している（または自動登録を止めている）Claude Code で、フックだけを統合する
/// （CLI は呼ばない。settings.json が無ければ作る）。返す bool は、統合が済んだ（変更不要を含む）か。
pub fn integrate_claude_hooks_for_setup(
    executable: &Path,
    former: &[PathBuf],
    recall: bool,
) -> (bool, String) {
    match claude_hooks(executable, former, true, recall) {
        Ok(value) => (
            true,
            if value["hooksChanged"] == true {
                "claude: hooks integrated (MCP registration not needed)".to_string()
            } else {
                "claude: hooks unchanged (MCP registration not needed)".to_string()
            },
        ),
        Err(error) => (false, format!("claude: hooks failed: {error}")),
    }
}

/// Claude Code の設定フォルダー（`~/.claude`、`CLAUDE_CONFIG_DIR` があればそれ）があるか。
pub fn claude_home_exists() -> bool {
    claude_settings_path().parent().is_some_and(Path::is_dir)
}

/// その CLI が見つかるか（プロセスを起動しない軽い確認。登録をやり直すべきかの判定に使う）。
pub fn cli_available(tool: &str) -> bool {
    find_cli(tool).is_some()
}

/// Setup（Velopack）のアンインストールフックから呼ぶ解除。導入先の実行ファイルを指す登録だけを消し、
/// 別の場所（旧 install 版など）を指す登録は保つ。`former`（実体の無い以前のパス）の登録も自分のものとして外す。失敗は例外にせず、結果の行と解除に失敗した CLI で返す。
/// `registered`（MCP を登録した記録のある CLI）は、CLI が見つからず外せないときも失敗にする。
pub fn unregister_for_setup(
    executable: &Path,
    former: &[PathBuf],
    registered: &BTreeSet<String>,
) -> (Vec<String>, Vec<&'static str>) {
    unregister_with(
        executable,
        former,
        registered,
        claude_settings_path(),
        &find_cli,
    )
}

/// `settings_path` と CLI の探索（`find`）を呼び出し側が決める形の [`unregister_for_setup`]。
fn unregister_with(
    executable: &Path,
    former: &[PathBuf],
    registered: &BTreeSet<String>,
    settings_path: PathBuf,
    find: &dyn Fn(&str) -> Option<PathBuf>,
) -> (Vec<String>, Vec<&'static str>) {
    let mut lines = Vec::new();
    let mut failed = Vec::new();
    let remove_claude = |cli: Option<PathBuf>| {
        claude_code_remove_at(
            settings_path.clone(),
            find,
            Some(executable),
            former,
            cli,
            true,
            true,
        )
    };
    for (tool, claude) in [("claude", true), ("codex", false)] {
        let Some(cli) = find(tool) else {
            let left = registered.contains(tool);
            if claude {
                lines.push(match remove_claude(None) {
                    Ok(_) => "claude: CLI not found; hooks removed, MCP entry left".to_string(),
                    Err(error) => {
                        failed.push(tool);
                        format!("claude: failed: {error}")
                    }
                });
            } else {
                lines.push(format!("{tool}: CLI not found on PATH; skipped"));
            }
            if left && !failed.contains(&tool) {
                failed.push(tool);
            }
            continue;
        };
        let outcome = if claude {
            remove_claude(Some(cli))
        } else {
            codex_remove(Some(executable), former, Some(cli), true, true)
        };
        lines.push(match outcome {
            Ok(value) => format!(
                "{tool}: {}",
                value["mcp"]["status"].as_str().unwrap_or("done")
            ),
            Err(error) => {
                failed.push(tool);
                format!("{tool}: failed: {error}")
            }
        });
    }
    (lines, failed)
}

fn mcp_add_args(executable: &Path, claude: bool) -> Vec<String> {
    let mut args = vec!["mcp".to_string(), "add".to_string()];
    if claude {
        args.extend(["--scope".to_string(), "user".to_string()]);
    }
    args.extend([
        "remnifold".to_string(),
        "--".to_string(),
        executable.to_string_lossy().into_owned(),
        "mcp".to_string(),
    ]);
    args
}

/// [`mcp_add_args`] の引数から、登録する実行ファイル（`--` の直後）を取り出す。
fn add_executable(add: &[String]) -> Option<&str> {
    let separator = add.iter().position(|arg| arg == "--")?;
    add.get(separator + 1).map(String::as_str)
}

fn display_args(args: &[String]) -> String {
    args.iter()
        .map(|arg| {
            if arg.contains([' ', '"']) {
                format!("\"{arg}\"")
            } else {
                arg.clone()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// 既存の remnifold 登録を外してから登録し直す（同じ名前の古い登録を残さない）。
fn register_mcp(
    cli: Option<PathBuf>,
    add: &[String],
    claude: bool,
    bounded: bool,
    short: bool,
) -> Result<Value> {
    let Some(cli) = cli else {
        return Ok(json!({"status":"manual","reason":"CLI not found; run mcpCommand yourself"}));
    };
    if let Some(executable) = add_executable(add) {
        match mcp_points_at(&cli, &[Path::new(executable)], bounded) {
            Ok(true) => return Ok(json!({"status":"unchanged","cli":cli})),
            Err(_) if short => bail!("The MCP registration could not be checked."),
            _ => {}
        }
    }
    let mut remove = vec!["mcp", "remove", "remnifold"];
    if claude {
        remove.extend(["--scope", "user"]);
    }
    let _ = run_cli(&cli, &remove, bounded);
    let added = run_cli(&cli, add, bounded)
        .map_err(|_| anyhow::anyhow!("The MCP registration command could not be completed."))?;
    ensure!(added.is_some(), "The MCP registration command failed.");
    Ok(json!({"status":"registered","cli":cli}))
}

/// PATH から実行ファイルを探す（Windows は .exe だけを対象にし、スクリプトのラッパーは使わない）。
///
/// macOS では PATH に無ければ、CLI の代表的な導入先も探す。Setup 版の初回起動（インストーラーの `open`）や
/// ログイン時の起動は launchd の最小限の PATH で動くため、PATH だけでは `~/.local/bin/claude`
/// （Claude Code の公式導入先）や Homebrew の `codex` を見つけられないため。PATH を先に探すので、
/// PATH に置いた CLI（検証用のスタブを含む）が常に優先される。
fn find_cli(name: &str) -> Option<PathBuf> {
    let file = if cfg!(windows) {
        format!("{name}.exe")
    } else {
        name.to_string()
    };
    let dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|path| std::env::split_paths(&path).collect())
        .unwrap_or_default();
    #[cfg(target_os = "macos")]
    let dirs: Vec<PathBuf> = dirs
        .into_iter()
        .chain(macos_cli_fallback_dirs(&home_dir()))
        .collect();
    #[cfg(target_os = "linux")]
    let dirs: Vec<PathBuf> = dirs
        .into_iter()
        .chain(linux_cli_fallback_dirs(&home_dir()))
        .collect();
    dirs.into_iter()
        .map(|dir| dir.join(&file))
        .find(|path| path.is_file())
}

/// Linux で PATH の後に探す、CLI の代表的な導入先（探す順）。AppImage をファイルマネージャーから起動した場合や、
/// XDG autostart から起動した場合は、ログインシェルで足される `~/.local/bin` などが PATH に無いことがあるため。
/// 全 OS でコンパイルし、単体テストで順序を確かめる。
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn linux_cli_fallback_dirs(home: &Path) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if home.is_absolute() {
        dirs.push(home.join(".local/bin"));
        dirs.push(home.join(".claude/local"));
        dirs.push(home.join(".npm-global/bin"));
    }
    dirs.push(PathBuf::from("/usr/local/bin"));
    dirs.push(PathBuf::from("/home/linuxbrew/.linuxbrew/bin"));
    dirs
}

/// macOS で PATH の後に探す、CLI の代表的な導入先（探す順）。
#[cfg(target_os = "macos")]
fn macos_cli_fallback_dirs(home: &Path) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if home.is_absolute() {
        dirs.push(home.join(".local/bin"));
        dirs.push(home.join(".claude/local"));
        dirs.push(home.join(".npm-global/bin"));
    }
    dirs.push(PathBuf::from("/opt/homebrew/bin"));
    dirs.push(PathBuf::from("/usr/local/bin"));
    dirs
}

#[cfg(test)]
mod tests {
    use super::*;

    /// CLI の出力上限を超える `mcp get` の応答（時間に依存せず「確かめられない」を作る）。
    fn unreadable_get(dir: &Path) {
        fs::write(dir.join("get.out"), "x".repeat(70_000)).unwrap();
    }

    mod mcp_registration {
        use super::*;

        #[test]
        fn a_matching_entry_is_left_as_it_is() {
            for claude in [true, false] {
                let dir = scratch();
                let cli = stub_cli(&dir);
                fs::write(dir.join("get.out"), "command: wanted-exe").unwrap();
                let add = mcp_add_args(Path::new("wanted-exe"), claude);
                let result = register_mcp(Some(cli), &add, claude, true, true).unwrap();
                assert_eq!(
                    (result["status"].clone(), calls(&dir)),
                    (json!("unchanged"), vec!["mcp get remnifold".to_owned()])
                );
            }
        }

        #[test]
        fn an_unverifiable_entry_is_not_removed_under_the_short_limit() {
            let dir = scratch();
            let cli = stub_cli(&dir);
            unreadable_get(&dir);
            let add = mcp_add_args(Path::new("wanted-exe"), true);
            assert_eq!(
                message(register_mcp(Some(cli.clone()), &add, true, true, true)),
                "The MCP registration could not be checked."
            );
            assert_eq!(calls(&dir), vec!["mcp get remnifold".to_owned()]);
            let result = register_mcp(Some(cli), &add, true, true, false).unwrap();
            assert_eq!(result["status"], "registered");
            assert_eq!(
                calls(&dir)[2..],
                [
                    "mcp remove remnifold --scope user".to_owned(),
                    "mcp add --scope user remnifold -- wanted-exe mcp".to_owned()
                ]
            );
        }

        #[test]
        fn a_failed_removal_that_cannot_be_checked_is_an_error() {
            let dir = scratch();
            let cli = stub_cli(&dir);
            unreadable_get(&dir);
            fs::write(dir.join("remove.fail"), "").unwrap();
            assert_eq!(
                message(unregister_mcp(Some(cli), true, None, &[], true)),
                "The MCP registration could not be checked."
            );
        }
    }

    fn app_exe() -> PathBuf {
        std::env::temp_dir().join("Remnifold App/bin/remnifold.exe")
    }

    fn other_tool_start() -> Value {
        json!({"hooks":[{"type":"command","command":"other-tool start"}]})
    }

    mod merge_hooks {
        use super::*;

        fn legacy_settings() -> Value {
            json!({
                "model":"keep",
                "hooks":{
                    "SessionStart":[
                        {"hooks":[{"type":"command","command":"bash \"C:/Users/u/.claude/hooks/remnifold.sh\" hook SessionStart"}]},
                        other_tool_start()
                    ],
                    "Notification":[{"hooks":[{"type":"command","command":"notify"}]}]
                }
            })
        }

        fn merged(recall: bool) -> Value {
            let mut settings = legacy_settings();
            merge_hooks(&mut settings, &app_exe(), recall).unwrap();
            settings
        }

        fn only_other_tool() -> Value {
            json!({"hooks":{"SessionStart":[other_tool_start()]}})
        }

        #[test]
        fn a_second_merge_changes_nothing() {
            let once = merged(true);
            let mut twice = once.clone();
            merge_hooks(&mut twice, &app_exe(), true).unwrap();
            assert_eq!(twice, once);
        }

        #[test]
        fn a_merge_keeps_other_settings_and_registers_the_tool_and_stop_hooks() {
            let settings = merged(true);
            assert_eq!(settings["model"], "keep");
            assert_eq!(
                settings["hooks"]["Notification"],
                json!([{"hooks":[{"type":"command","command":"notify"}]}])
            );
            assert_eq!(
                settings["hooks"]["PreToolUse"][0]["matcher"],
                "^mcp__remnifold__|^mcp__toolport__toolport_(call_tool|run_script)$"
            );
            assert_eq!(settings["hooks"]["Stop"][0]["hooks"][0]["async"], true);
            assert_eq!(settings["hooks"]["Stop"][0]["hooks"][0]["timeout"], 120);
        }

        #[test]
        fn the_legacy_script_entry_is_replaced_and_the_other_tools_entry_stays_first() {
            let expected = format!(
                "\"{}\" hook SessionStart",
                app_exe().to_string_lossy().replace('\\', "/")
            );
            assert_eq!(
                merged(true)["hooks"]["SessionStart"],
                json!([
                    other_tool_start(),
                    {"hooks":[{"type":"command","command":expected,"timeout":30,"statusMessage":"Loading memory index..."}]}
                ])
            );
        }

        #[test]
        fn recall_on_registers_the_prompt_hook() {
            let mut settings = only_other_tool();
            merge_hooks(&mut settings, &app_exe(), true).unwrap();
            assert!(settings["hooks"]["UserPromptSubmit"].is_array());
        }

        #[test]
        fn recall_off_removes_only_the_recall_entries() {
            let mut settings = only_other_tool();
            merge_hooks(&mut settings, &app_exe(), true).unwrap();
            merge_hooks(&mut settings, &app_exe(), false).unwrap();
            assert_eq!(
                (
                    settings["hooks"]["SessionStart"].clone(),
                    settings["hooks"].get("UserPromptSubmit").cloned()
                ),
                (json!([other_tool_start()]), None)
            );
        }

        #[test]
        fn recall_off_keeps_saving_and_read_permission() {
            let mut settings = only_other_tool();
            merge_hooks(&mut settings, &app_exe(), false).unwrap();
            assert_eq!(
                (
                    settings["hooks"]["Stop"].is_array(),
                    settings["hooks"]["PreToolUse"].is_array()
                ),
                (true, true)
            );
        }

        #[test]
        fn a_second_recall_off_merge_changes_nothing() {
            let mut off = only_other_tool();
            merge_hooks(&mut off, &app_exe(), false).unwrap();
            let mut twice = off.clone();
            merge_hooks(&mut twice, &app_exe(), false).unwrap();
            assert_eq!(twice, off);
        }

        #[test]
        fn turning_recall_back_on_registers_it_again() {
            let mut settings = only_other_tool();
            merge_hooks(&mut settings, &app_exe(), false).unwrap();
            merge_hooks(&mut settings, &app_exe(), true).unwrap();
            assert_eq!(
                (
                    settings["hooks"]["SessionStart"].as_array().unwrap().len(),
                    settings["hooks"]["UserPromptSubmit"].is_array()
                ),
                (2, true)
            );
        }

        #[test]
        fn a_mixed_group_loses_only_our_hook_and_then_settles() {
            let mut settings = json!({"hooks":{"Stop":[
                {"matcher":"m","hooks":[
                    {"type":"command","command":"\"/old/remnifold\" hook Stop"},
                    {"type":"command","command":"other-tool stop"}
                ]},
                {"hooks":[]}
            ]}});
            merge_hooks(&mut settings, &app_exe(), true).unwrap();
            assert_eq!(
                settings["hooks"]["Stop"][0],
                json!({"matcher":"m","hooks":[{"type":"command","command":"other-tool stop"}]})
            );
            assert_eq!(settings["hooks"]["Stop"][1], json!({"hooks":[]}));
            let once = settings.clone();
            merge_hooks(&mut settings, &app_exe(), true).unwrap();
            assert_eq!(settings, once);
        }

        #[test]
        fn a_renamed_executable_recognizes_its_own_hooks() {
            let renamed = Path::new("/opt/apps/Memory.AppImage");
            let mut settings = json!({});
            merge_hooks(&mut settings, renamed, true).unwrap();
            let once = settings.clone();
            merge_hooks(&mut settings, renamed, true).unwrap();
            assert_eq!(settings, once);
            let path = scratch().join("settings.json");
            fs::write(&path, settings.to_string()).unwrap();
            assert!(refresh_claude_hooks_at(&path, renamed, &[], false).unwrap());
            remove_hooks(&mut settings, Some(renamed)).unwrap();
            assert_eq!(settings, json!({}));
        }

        #[test]
        fn a_moved_executable_replaces_the_hooks_of_its_former_path_only() {
            let former = PathBuf::from("/opt/apps/Memory.AppImage");
            let moved = Path::new("/home/a/Notes.AppImage");
            let other = json!({"type":"command","command":"\"/opt/other\" hook Stop"});
            let mut settings = json!({});
            merge_hooks(&mut settings, &former, true).unwrap();
            settings["hooks"]["Stop"]
                .as_array_mut()
                .unwrap()
                .push(json!({"hooks":[other]}));
            let path = scratch().join("settings.json");
            fs::write(&path, settings.to_string()).unwrap();
            assert!(!refresh_claude_hooks_at(&path, moved, &[], true).unwrap());
            assert!(refresh_claude_hooks_at(&path, moved, &[former], true).unwrap());
            let text = fs::read_to_string(&path).unwrap();
            assert!(!text.contains("Memory.AppImage"));
            assert!(text.contains("/opt/other"));
        }

        #[test]
        fn a_refresh_needs_one_hook_that_is_ours_and_points_here() {
            let path = scratch().join("settings.json");
            let here = app_exe().to_string_lossy().replace('\\', "/");
            let settings = json!({"hooks":{"Stop":[{"hooks":[
                {"type":"command","command":"\"/old/remnifold\" hook Stop"},
                {"type":"command","command":format!("wrapper \"{here}\"")}
            ]}]}})
            .to_string();
            fs::write(&path, &settings).unwrap();
            assert!(!refresh_claude_hooks_at(&path, &app_exe(), &[], true).unwrap());
            assert_eq!(fs::read_to_string(&path).unwrap(), settings);
        }

        #[test]
        fn settings_that_are_not_an_object_are_refused() {
            assert!(merge_hooks(&mut json!([]), &app_exe(), true).is_err());
        }

        #[test]
        fn a_hooks_value_that_is_not_an_object_is_refused() {
            assert!(merge_hooks(&mut json!({"hooks":[]}), &app_exe(), true).is_err());
        }

        #[test]
        fn an_event_that_is_not_a_list_is_refused() {
            assert!(merge_hooks(&mut json!({"hooks":{"Stop":{}}}), &app_exe(), false).is_err());
        }
    }

    mod hook_command {
        use super::*;

        #[test]
        fn a_double_quote_in_the_path_is_refused() {
            assert!(hook_command(Path::new("/tmp/a\"b/remnifold"), "Stop").is_err());
        }

        #[test]
        fn a_dollar_sign_in_the_path_is_refused() {
            assert!(hook_command(Path::new("/tmp/$HOME/remnifold"), "Stop").is_err());
        }
    }

    mod remove_hooks {
        use super::*;

        fn installed() -> Value {
            let mut settings = json!({
                "model":"keep",
                "hooks":{
                    "SessionStart":[other_tool_start()],
                    "Notification":[{"hooks":[{"type":"command","command":"notify"}]}]
                }
            });
            merge_hooks(&mut settings, &app_exe(), true).unwrap();
            settings
        }

        fn removed() -> Value {
            let mut settings = installed();
            remove_hooks(&mut settings, Some(&app_exe())).unwrap();
            settings
        }

        #[test]
        fn another_executable_removes_nothing() {
            let other = std::env::temp_dir().join("Elsewhere/remnifold.exe");
            let mut untouched = installed();
            remove_hooks(&mut untouched, Some(&other)).unwrap();
            assert_eq!(untouched, installed());
        }

        #[test]
        fn removing_again_without_a_filter_changes_nothing() {
            let once = removed();
            let mut again = once.clone();
            remove_hooks(&mut again, None).unwrap();
            assert_eq!(again, once);
        }

        #[test]
        fn only_remnifold_entries_are_removed() {
            let settings = removed();
            assert_eq!(settings["model"], "keep");
            assert_eq!(
                settings["hooks"]["Notification"],
                json!([{"hooks":[{"type":"command","command":"notify"}]}])
            );
            assert_eq!(
                settings["hooks"]["SessionStart"],
                json!([other_tool_start()])
            );
            assert_eq!(settings["hooks"].get("Stop"), None);
        }

        #[test]
        fn a_mixed_group_keeps_the_other_hook_and_empty_groups_stay() {
            let mut settings = json!({"hooks":{"Stop":[
                {"hooks":[
                    {"type":"command","command":"\"/a/remnifold\" hook Stop"},
                    {"type":"command","command":"other-tool stop"}
                ]},
                {"hooks":[]}
            ]}});
            remove_hooks(&mut settings, None).unwrap();
            assert_eq!(
                settings["hooks"]["Stop"],
                json!([
                    {"hooks":[{"type":"command","command":"other-tool stop"}]},
                    {"hooks":[]}
                ])
            );
        }

        #[test]
        fn a_settings_file_with_only_remnifold_entries_becomes_empty() {
            let mut only = json!({"hooks":{}});
            merge_hooks(&mut only, &app_exe(), true).unwrap();
            remove_hooks(&mut only, None).unwrap();
            assert_eq!(only, json!({}));
        }

        #[test]
        fn an_event_that_is_not_a_list_is_refused() {
            assert!(remove_hooks(&mut json!({"hooks":{"Stop":{}}}), None).is_err());
        }

        #[test]
        fn settings_that_are_not_an_object_are_refused() {
            assert!(remove_hooks(&mut json!([]), None).is_err());
        }
    }

    /// macOS の代替の探索先は、利用者単位の場所を Homebrew より先に探す（相対の HOME は使わない）。
    #[cfg(target_os = "macos")]
    #[test]
    fn macos_fallback_dirs_prefer_user_locations() {
        let dirs = macos_cli_fallback_dirs(Path::new("/Users/a"));
        assert_eq!(dirs[0], Path::new("/Users/a/.local/bin"));
        assert!(dirs.iter().all(|dir| dir.is_absolute()));
        assert!(
            dirs.iter()
                .position(|d| d == Path::new("/opt/homebrew/bin"))
                .unwrap()
                > dirs
                    .iter()
                    .position(|d| d == Path::new("/Users/a/.claude/local"))
                    .unwrap()
        );
        assert!(
            macos_cli_fallback_dirs(Path::new(""))
                .iter()
                .all(|dir| !dir.starts_with(".local"))
        );
    }

    /// Linux の代替の探索先も、利用者単位の場所を先に探し、相対の HOME は使わない。
    #[test]
    fn linux_fallback_dirs_prefer_user_locations() {
        let home = std::env::temp_dir().join("home-a");
        let dirs = linux_cli_fallback_dirs(&home);
        assert_eq!(dirs[0], home.join(".local/bin"));
        assert!(
            dirs.iter()
                .position(|d| d == Path::new("/usr/local/bin"))
                .unwrap()
                > dirs
                    .iter()
                    .position(|d| d == &home.join(".claude/local"))
                    .unwrap()
        );
        assert!(
            linux_cli_fallback_dirs(Path::new("rel"))
                .iter()
                .all(|dir| !dir.starts_with("rel"))
        );
    }

    #[test]
    fn mcp_registration_points_at_the_fixed_executable() {
        let exe = Path::new("/opt/Remnifold App/bin/remnifold");
        assert_eq!(
            display_args(&mcp_add_args(exe, true)),
            "mcp add --scope user remnifold -- \"/opt/Remnifold App/bin/remnifold\" mcp"
        );
        assert_eq!(
            display_args(&mcp_add_args(exe, false)),
            "mcp add remnifold -- \"/opt/Remnifold App/bin/remnifold\" mcp"
        );
    }

    #[test]
    fn the_registration_mode_defaults_to_auto_and_flags_invalid_values() {
        assert_eq!(McpMode::from_setting(&Value::Null), (McpMode::Auto, true));
        assert_eq!(
            McpMode::from_setting(&json!("direct")),
            (McpMode::Direct, true)
        );
        assert_eq!(McpMode::from_setting(&json!("off")), (McpMode::Off, true));
        assert_eq!(McpMode::from_setting(&json!("Off")), (McpMode::Auto, false));
        assert_eq!(
            McpMode::from_setting(&json!(" off ")),
            (McpMode::Auto, false)
        );
        assert_eq!(McpMode::from_setting(&json!("auto")), (McpMode::Auto, true));
        assert_eq!(
            McpMode::from_setting(&json!("sometimes")),
            (McpMode::Auto, false)
        );
        assert_eq!(McpMode::from_setting(&json!(true)), (McpMode::Auto, false));
    }

    #[test]
    fn a_manual_connect_only_reports_the_duplicate_when_toolport_serves_it() {
        use crate::toolport::Detection;
        let mut result = json!({"tool": "codex"});
        attach_toolport_notice(&mut result, Detection::NotServed);
        attach_toolport_notice(&mut result, Detection::Unknown("x".into()));
        assert!(result.get("toolport").is_none());
        attach_toolport_notice(
            &mut result,
            Detection::Served {
                server_id: "remnifold-1".into(),
                command: "C:/r.exe".into(),
            },
        );
        assert_eq!(
            result["toolport"],
            json!({"serverId": "remnifold-1", "command": "C:/r.exe", "duplicate": true, "sameExecutable": true})
        );
        attach_toolport_notice(
            &mut result,
            Detection::ServedElsewhere {
                server_id: "remnifold-2".into(),
                command: "C:/other/r.exe".into(),
            },
        );
        assert_eq!(
            result["toolport"],
            json!({"serverId": "remnifold-2", "command": "C:/other/r.exe", "duplicate": true, "sameExecutable": false})
        );
    }

    fn scratch() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("remnifold-connect-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn message<T>(result: Result<T>) -> String {
        match result {
            Ok(_) => panic!("expected an error"),
            Err(error) => error.to_string(),
        }
    }

    /// 呼び出しを calls.log に残し、get.out / get.fail / remove.fail の有無で応答を変える偽の CLI。
    fn stub_cli(dir: &Path) -> PathBuf {
        #[cfg(windows)]
        let (name, body) = (
            "stub.cmd",
            "@echo off\r\necho %*>>\"%~dp0calls.log\"\r\nif \"%2\"==\"get\" (\r\n  if exist \"%~dp0get.fail\" exit 1\r\n  if exist \"%~dp0get.out\" type \"%~dp0get.out\"\r\n  exit /b 0\r\n)\r\nif \"%2\"==\"remove\" (\r\n  if exist \"%~dp0remove.fail\" exit 1\r\n  exit /b 0\r\n)\r\nexit /b 0\r\n",
        );
        #[cfg(not(windows))]
        let (name, body) = (
            "stub.sh",
            "#!/bin/sh\nd=$(dirname \"$0\")\necho \"$@\" >> \"$d/calls.log\"\nif [ \"$2\" = get ]; then\n  [ -e \"$d/get.fail\" ] && exit 1\n  [ -e \"$d/get.out\" ] && cat \"$d/get.out\"\n  exit 0\nfi\nif [ \"$2\" = remove ]; then\n  [ -e \"$d/remove.fail\" ] && exit 1\n  exit 0\nfi\nexit 0\n",
        );
        let path = dir.join(name);
        fs::write(&path, body).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
            let mut started = false;
            for _ in 0..200 {
                match std::process::Command::new(&path).output() {
                    Err(error) if error.raw_os_error() == Some(26) => {
                        std::thread::sleep(std::time::Duration::from_millis(25));
                    }
                    result => {
                        result.unwrap();
                        started = true;
                        break;
                    }
                }
            }
            assert!(started, "the stub CLI stayed busy");
            let _ = fs::remove_file(dir.join("calls.log"));
        }
        path
    }

    fn calls(dir: &Path) -> Vec<String> {
        fs::read_to_string(dir.join("calls.log"))
            .unwrap_or_default()
            .lines()
            .map(|l| l.trim().to_owned())
            .collect()
    }

    fn no_cli(_: &str) -> Option<PathBuf> {
        None
    }

    mod cli_runs {
        use super::*;
        #[test]
        fn a_zero_exit_returns_stdout() {
            let dir = scratch();
            let cli = stub_cli(&dir);
            fs::write(dir.join("get.out"), "hello").unwrap();
            for bounded in [false, true] {
                let out = run_cli(&cli, &["mcp", "get", "remnifold"], bounded).unwrap();
                assert_eq!(
                    out.map(|s| s.trim().to_owned()),
                    Some("hello".to_owned()),
                    "{bounded}"
                );
            }
        }
        #[test]
        fn a_non_zero_exit_is_none() {
            let dir = scratch();
            let cli = stub_cli(&dir);
            fs::write(dir.join("get.fail"), "").unwrap();
            for bounded in [false, true] {
                assert_eq!(
                    run_cli(&cli, &["mcp", "get", "remnifold"], bounded).unwrap(),
                    None,
                    "{bounded}"
                );
            }
        }
        #[test]
        fn a_missing_program_cannot_be_started() {
            let missing = scratch().join("absent-cli");
            assert_eq!(
                message(run_cli(&missing, &["x"], false)),
                "The command could not be started."
            );
        }
        #[test]
        fn a_missing_program_is_an_error_when_bounded() {
            let missing = scratch().join("absent-cli");
            assert!(run_cli(&missing, &["x"], true).is_err());
        }
    }

    mod claude_hooks_file {
        use super::*;
        fn exe() -> PathBuf {
            PathBuf::from("remnifold-fixture")
        }
        #[test]
        fn a_dry_run_reports_without_creating_the_file() {
            let path = scratch().join("settings.json");
            let result = claude_hooks_at(path.clone(), &exe(), false, true).unwrap();
            assert_eq!(
                (
                    result["applied"].clone(),
                    result["hooksChanged"].clone(),
                    result["hooks"].clone(),
                    path.exists()
                ),
                (
                    json!(false),
                    json!(true),
                    json!(registered_events(true)),
                    false
                )
            );
        }
        #[test]
        fn an_apply_writes_pretty_json_with_a_trailing_newline() {
            let path = scratch().join("nested").join("settings.json");
            claude_hooks_at(path.clone(), &exe(), true, true).unwrap();
            let text = fs::read_to_string(&path).unwrap();
            let parsed: Value = serde_json::from_str(&text).unwrap();
            assert_eq!(
                (
                    text.ends_with("}\n"),
                    parsed["hooks"].as_object().map(|h| h.len())
                ),
                (true, Some(registered_events(true).len()))
            );
        }
        #[test]
        fn the_original_is_backed_up_once() {
            let dir = scratch();
            let path = dir.join("settings.json");
            fs::write(&path, r#"{"theme":"dark"}"#).unwrap();
            let first = claude_hooks_at(path.clone(), &exe(), true, true).unwrap();
            let second = claude_hooks_at(path.clone(), &exe(), true, false).unwrap();
            let backup = fs::read_to_string(dir.join("settings.json.remnifold-backup")).unwrap();
            assert_eq!(
                (
                    first["backup"].is_string(),
                    second["backup"].is_string(),
                    backup
                ),
                (true, false, r#"{"theme":"dark"}"#.to_owned())
            );
        }
        #[test]
        fn a_second_identical_apply_changes_nothing() {
            let path = scratch().join("settings.json");
            claude_hooks_at(path.clone(), &exe(), true, true).unwrap();
            let before = fs::read(&path).unwrap();
            let second = claude_hooks_at(path.clone(), &exe(), true, true).unwrap();
            assert_eq!(
                (second["hooksChanged"].clone(), fs::read(&path).unwrap()),
                (json!(false), before)
            );
        }
        #[test]
        fn without_recall_only_the_pre_tool_and_stop_hooks_remain() {
            let result = claude_hooks_at(scratch().join("s.json"), &exe(), false, false).unwrap();
            assert_eq!(
                (result["hooks"].clone(), result["recallHooks"].clone()),
                (json!(["PreToolUse", "Stop"]), json!(false))
            );
        }
        #[test]
        fn broken_json_is_left_alone() {
            let path = scratch().join("settings.json");
            fs::write(&path, "{").unwrap();
            assert_eq!(
                message(claude_hooks_at(path.clone(), &exe(), true, true)),
                "Claude Code settings is not valid JSON; it was not changed."
            );
            assert_eq!(fs::read_to_string(&path).unwrap(), "{");
        }
        #[test]
        fn a_byte_order_mark_is_accepted_and_only_the_backup_keeps_it() {
            let dir = scratch();
            let path = dir.join("settings.json");
            fs::write(&path, "\u{feff}{\"theme\":\"dark\"}").unwrap();
            claude_hooks_at(path.clone(), &exe(), true, true).unwrap();
            assert!(fs::read(&path).unwrap().starts_with(b"{"));
            assert_eq!(
                fs::read_to_string(dir.join("settings.json.remnifold-backup")).unwrap(),
                "\u{feff}{\"theme\":\"dark\"}"
            );
        }
        #[test]
        fn a_failed_replacement_leaves_no_temporary_file() {
            let dir = scratch();
            let path = dir.join("settings.json");
            fs::create_dir_all(path.join("occupied")).unwrap();
            assert!(replace_settings_file(&path, b"{}").is_err());
            assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        }
        #[cfg(unix)]
        #[test]
        fn a_linked_settings_file_is_written_through_with_its_mode() {
            use std::os::unix::fs::{PermissionsExt, symlink};
            let dir = scratch();
            let real = dir.join("real.json");
            let link = dir.join("settings.json");
            fs::write(&real, "{}").unwrap();
            fs::set_permissions(&real, fs::Permissions::from_mode(0o640)).unwrap();
            symlink(&real, &link).unwrap();
            claude_hooks_at(link.clone(), &exe(), true, true).unwrap();
            assert!(fs::symlink_metadata(&link).unwrap().is_symlink());
            assert!(fs::read_to_string(&real).unwrap().contains("hooks"));
            assert_eq!(
                fs::metadata(&real).unwrap().permissions().mode() & 0o777,
                0o640
            );
        }
        #[cfg(unix)]
        #[test]
        fn a_dangling_settings_link_is_not_replaced() {
            let dir = scratch();
            let link = dir.join("settings.json");
            std::os::unix::fs::symlink(dir.join("absent.json"), &link).unwrap();
            assert!(claude_hooks_at(link.clone(), &exe(), true, true).is_err());
            assert!(fs::symlink_metadata(&link).unwrap().is_symlink());
        }
        #[test]
        fn a_directory_in_place_of_the_file_cannot_be_read() {
            let path = scratch().join("settings.json");
            fs::create_dir_all(&path).unwrap();
            assert_eq!(
                message(claude_hooks_at(path, &exe(), true, true)),
                "Claude Code settings could not be read."
            );
        }
        #[test]
        fn settings_that_are_not_an_object_are_refused() {
            let path = scratch().join("settings.json");
            fs::write(&path, "[1]").unwrap();
            assert!(claude_hooks_at(path, &exe(), true, true).is_err());
        }
    }

    mod claude_removal {
        use super::*;
        const EXE: &str = "remnifold-fixture";
        fn installed(dir: &Path) -> PathBuf {
            let path = dir.join("settings.json");
            claude_hooks_at(path.clone(), Path::new(EXE), true, true).unwrap();
            path
        }
        fn remove(
            path: PathBuf,
            cli: Option<PathBuf>,
            exe: Option<&str>,
            apply: bool,
        ) -> Result<Value> {
            claude_code_remove_at(path, &no_cli, exe.map(Path::new), &[], cli, apply, false)
        }
        #[test]
        fn missing_settings_are_not_created() {
            let dir = scratch();
            let path = dir.join("settings.json");
            let result = remove(path.clone(), None, None, true).unwrap();
            assert_eq!(
                (
                    result["hooksChanged"].clone(),
                    result["mcp"]["status"].clone(),
                    path.exists()
                ),
                (json!(false), json!("manual"), false)
            );
        }
        #[test]
        fn a_dry_run_changes_nothing_and_skips_the_cli() {
            let dir = scratch();
            let path = installed(&dir);
            let before = fs::read(&path).unwrap();
            let result = remove(path.clone(), None, None, false).unwrap();
            assert_eq!(
                (
                    result["hooksChanged"].clone(),
                    result.get("mcp").is_some(),
                    fs::read(&path).unwrap()
                ),
                (json!(true), false, before)
            );
        }
        #[test]
        fn an_apply_removes_the_hooks_after_a_backup() {
            let dir = scratch();
            let path = installed(&dir);
            let result = remove(path.clone(), None, None, true).unwrap();
            let parsed: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
            assert_eq!(
                (
                    result["backup"].is_string(),
                    dir.join("settings.json.remnifold-backup").exists(),
                    parsed
                        .get("hooks")
                        .and_then(|h| h.as_object())
                        .map_or(0, |h| h.len()),
                ),
                (true, true, 0)
            );
        }
        #[test]
        fn an_entry_for_another_executable_is_kept_when_filtering_by_executable() {
            let dir = scratch();
            let path = installed(&dir);
            let result = remove(path, None, Some("another-executable"), true).unwrap();
            assert_eq!(result["hooksChanged"], json!(false));
        }
        #[test]
        fn broken_json_is_left_alone() {
            let path = scratch().join("settings.json");
            fs::write(&path, "{").unwrap();
            assert_eq!(
                message(remove(path, None, None, true)),
                "Claude Code settings is not valid JSON; it was not changed."
            );
        }
        #[test]
        fn a_directory_in_place_of_the_file_cannot_be_read() {
            let path = scratch().join("settings.json");
            fs::create_dir_all(&path).unwrap();
            assert_eq!(
                message(remove(path, None, None, true)),
                "Claude Code settings could not be read."
            );
        }
        #[test]
        fn the_mcp_entry_is_kept_when_it_points_elsewhere() {
            let dir = scratch();
            let cli = stub_cli(&dir);
            fs::write(dir.join("get.out"), "elsewhere").unwrap();
            let result =
                remove(dir.join("none.json"), Some(cli), Some("wanted-exe"), true).unwrap();
            assert_eq!(
                (result["mcp"]["status"].clone(), calls(&dir)),
                (json!("kept"), vec!["mcp get remnifold".to_owned()])
            );
        }
        #[test]
        fn the_mcp_entry_is_removed_when_it_points_at_the_executable() {
            let dir = scratch();
            let cli = stub_cli(&dir);
            fs::write(dir.join("get.out"), "command: wanted-exe").unwrap();
            let result =
                remove(dir.join("none.json"), Some(cli), Some("wanted-exe"), true).unwrap();
            assert_eq!(
                (result["mcp"]["status"].clone(), calls(&dir)),
                (
                    json!("removed"),
                    vec![
                        "mcp get remnifold".to_owned(),
                        "mcp remove remnifold --scope user".to_owned()
                    ]
                )
            );
        }
        #[test]
        fn without_a_filter_the_mcp_entry_is_removed_directly() {
            let dir = scratch();
            let cli = stub_cli(&dir);
            let result = remove(dir.join("none.json"), Some(cli), None, true).unwrap();
            assert_eq!(
                (result["mcp"]["status"].clone(), calls(&dir)),
                (
                    json!("removed"),
                    vec!["mcp remove remnifold --scope user".to_owned()]
                )
            );
        }
        #[test]
        fn a_failed_removal_of_an_entry_that_is_gone_counts_as_absent() {
            let dir = scratch();
            let cli = stub_cli(&dir);
            fs::write(dir.join("remove.fail"), "").unwrap();
            fs::write(dir.join("get.fail"), "").unwrap();
            let result = remove(dir.join("none.json"), Some(cli), None, true).unwrap();
            assert_eq!(result["mcp"]["status"], json!("absent"));
        }
        #[test]
        fn a_failed_removal_of_an_entry_that_remains_is_an_error() {
            let dir = scratch();
            let cli = stub_cli(&dir);
            fs::write(dir.join("remove.fail"), "").unwrap();
            assert_eq!(
                message(remove(dir.join("none.json"), Some(cli), None, true)),
                "The MCP removal command failed."
            );
        }
        #[test]
        fn the_cli_found_by_name_is_used_when_none_is_given() {
            let dir = scratch();
            let cli = stub_cli(&dir);
            let find = move |name: &str| (name == "claude").then(|| cli.clone());
            let result =
                claude_code_remove_at(dir.join("none.json"), &find, None, &[], None, true, false)
                    .unwrap();
            assert_eq!(result["mcp"]["status"], json!("removed"));
        }
    }

    mod setup_unregistration {
        use super::*;
        #[test]
        fn without_any_cli_only_the_claude_hooks_are_handled() {
            let path = scratch().join("settings.json");
            assert_eq!(
                unregister_with(Path::new("exe"), &[], &BTreeSet::new(), path, &no_cli),
                (
                    vec![
                        "claude: CLI not found; hooks removed, MCP entry left".to_owned(),
                        "codex: CLI not found on PATH; skipped".to_owned(),
                    ],
                    vec![]
                )
            );
        }
        #[test]
        fn a_registered_entry_that_cannot_be_removed_without_its_cli_is_a_failure() {
            let path = scratch().join("settings.json");
            let registered = BTreeSet::from(["claude".to_owned(), "codex".to_owned()]);
            assert_eq!(
                unregister_with(Path::new("exe"), &[], &registered, path, &no_cli).1,
                vec!["claude", "codex"]
            );
        }
        #[test]
        fn entries_left_by_a_vanished_former_path_are_removed() {
            let dir = scratch();
            let cli = stub_cli(&dir);
            let former = PathBuf::from("/old/Memory.AppImage");
            let mut settings = json!({});
            merge_hooks(&mut settings, &former, true).unwrap();
            let path = dir.join("settings.json");
            fs::write(&path, settings.to_string()).unwrap();
            fs::write(dir.join("get.out"), "/old/Memory.AppImage mcp").unwrap();
            let find = move |_: &str| Some(cli.clone());
            let (lines, failed) = unregister_with(
                Path::new("/new/Notes.AppImage"),
                &[former],
                &BTreeSet::new(),
                path.clone(),
                &find,
            );
            assert_eq!(
                (lines, failed),
                (
                    vec!["claude: removed".to_owned(), "codex: removed".to_owned()],
                    vec![]
                )
            );
            assert!(!fs::read_to_string(&path).unwrap().contains("Memory"));
        }
        #[test]
        fn corrupt_claude_settings_are_reported_as_a_failure() {
            let path = scratch().join("settings.json");
            fs::write(&path, "{").unwrap();
            let (lines, failed) =
                unregister_with(Path::new("exe"), &[], &BTreeSet::new(), path, &no_cli);
            assert_eq!(
                (lines[0].as_str(), failed),
                (
                    "claude: failed: Claude Code settings is not valid JSON; it was not changed.",
                    vec!["claude"]
                )
            );
        }
        #[test]
        fn both_clis_remove_their_entries() {
            let dir = scratch();
            let cli = stub_cli(&dir);
            fs::write(dir.join("get.out"), "exe").unwrap();
            let find = move |_: &str| Some(cli.clone());
            assert_eq!(
                (
                    unregister_with(
                        Path::new("exe"),
                        &[],
                        &BTreeSet::new(),
                        dir.join("none.json"),
                        &find
                    ),
                    calls(&dir)
                ),
                (
                    (
                        vec!["claude: removed".to_owned(), "codex: removed".to_owned()],
                        vec![]
                    ),
                    vec![
                        "mcp get remnifold".to_owned(),
                        "mcp remove remnifold --scope user".to_owned(),
                        "mcp get remnifold".to_owned(),
                        "mcp remove remnifold".to_owned(),
                    ]
                )
            );
        }
        #[test]
        fn entries_for_another_executable_are_kept() {
            let dir = scratch();
            let cli = stub_cli(&dir);
            fs::write(dir.join("get.out"), "other").unwrap();
            let find = move |_: &str| Some(cli.clone());
            assert_eq!(
                unregister_with(
                    Path::new("exe"),
                    &[],
                    &BTreeSet::new(),
                    dir.join("none.json"),
                    &find
                ),
                (
                    vec!["claude: kept".to_owned(), "codex: kept".to_owned()],
                    vec![]
                )
            );
        }
        #[test]
        fn an_entry_that_cannot_be_checked_is_a_failure_not_kept() {
            let dir = scratch();
            let cli = stub_cli(&dir);
            unreadable_get(&dir);
            let find = move |_: &str| Some(cli.clone());
            assert_eq!(
                unregister_with(
                    Path::new("exe"),
                    &[],
                    &BTreeSet::new(),
                    dir.join("none.json"),
                    &find
                ),
                (
                    vec![
                        "claude: failed: The MCP registration could not be checked.".to_owned(),
                        "codex: failed: The MCP registration could not be checked.".to_owned(),
                    ],
                    vec!["claude", "codex"]
                )
            );
        }
        #[test]
        fn a_failing_removal_is_reported_per_tool() {
            let dir = scratch();
            let cli = stub_cli(&dir);
            fs::write(dir.join("get.out"), "exe").unwrap();
            fs::write(dir.join("remove.fail"), "").unwrap();
            let find = move |_: &str| Some(cli.clone());
            assert_eq!(
                unregister_with(
                    Path::new("exe"),
                    &[],
                    &BTreeSet::new(),
                    dir.join("none.json"),
                    &find
                ),
                (
                    vec![
                        "claude: failed: The MCP removal command failed.".to_owned(),
                        "codex: failed: The MCP removal command failed.".to_owned(),
                    ],
                    vec!["claude", "codex"]
                )
            );
        }
    }

    mod command_entry {
        use super::*;
        fn args(list: &[&str]) -> Vec<String> {
            list.iter().map(|s| s.to_string()).collect()
        }
        #[test]
        fn no_arguments_print_the_usage() {
            assert_eq!(
                message(run(&[])),
                "Usage: remnifold connect <claude-code|codex> [--remove] [--apply] [--executable <path>] [--cli <path>]"
            );
        }
        #[test]
        fn help_flags_succeed() {
            for flag in ["--help", "-h"] {
                assert!(run(&args(&[flag])).is_ok(), "{flag}");
            }
        }
        #[test]
        fn an_unknown_option() {
            assert_eq!(
                message(run(&args(&["codex", "--bogus"]))),
                "Unknown connect option. Use remnifold connect --help."
            );
        }
        #[test]
        fn a_flag_without_a_value() {
            for (list, text) in [
                (
                    &["codex", "--executable"][..],
                    "--executable requires a value.",
                ),
                (&["codex", "--cli"][..], "--cli requires a value."),
                (
                    &["codex", "--cli", "--apply"][..],
                    "--cli requires a value.",
                ),
            ] {
                assert_eq!(message(run(&args(list))), text, "{list:?}");
            }
        }
        #[test]
        fn removal_for_an_unknown_tool() {
            assert_eq!(
                message(run(&args(&["bogus", "--remove"]))),
                "Unknown tool. Use claude-code or codex."
            );
        }
        #[test]
        fn a_missing_executable_asks_for_an_installation() {
            let missing = scratch().join("remnifold-absent");
            let text = message(run(&args(&[
                "codex",
                "--executable",
                &missing.to_string_lossy(),
            ])));
            assert_eq!(
                text,
                format!(
                    "Remnifold is not installed at {}. Run remnifold install --version <version> --apply first.",
                    missing.display()
                )
            );
        }
        #[test]
        fn an_unknown_tool_with_an_existing_executable() {
            let file = scratch().join("remnifold-fixture");
            fs::write(&file, "").unwrap();
            assert_eq!(
                message(run(&args(&[
                    "bogus",
                    "--executable",
                    &file.to_string_lossy()
                ]))),
                "Unknown tool. Use claude-code or codex."
            );
        }
    }
}
