//! Setup（Velopack）導入版の更新・登録の処理。
//!
//! # 目的
//! AI 初心者がコマンドを打たずに、Setup で導入し、常に最新版で使えるようにする。共通仕様は
//! `D:\Dev\APP-DISTRIBUTION.md`（単一常駐型と多プロセス型）。
//!
//! # 多プロセス型としての設計
//! Remnifold は、セッションごとに stdio の `mcp` が常駐し、フックが毎プロンプト新しいプロセスで起動する。
//! Velopack の適用（`Update.exe apply`）は導入先の自分以外の全プロセスを強制終了するため、
//! 日中に適用すると別セッションの MCP を巻き込む。そこで次のように分ける。
//! - 起動時の自動適用は全サブコマンドで切る（[`startup`]）。
//! - 確認と取得は、長く動く `mcp` の別スレッドで行う（[`spawn_background`]）。取得だけで適用しない。
//! - 適用はログオン時だけ。`update-apply`（[`update_apply`]）が、導入先に他のプロセスが無いことを確かめ、
//!   署名者を検証してから、再起動なしで適用する。
//! - 登録（Claude Code・Codex）とログオン時の適用の登録は、全 OS で [`registration`] が状態ファイル
//!   （`setup-registration.json`）とあわせて行う。Windows では Velopack のフック（install / updated /
//!   uninstall）からも呼び、いずれも必ず終了コード 0 で終える（フックの失敗でインストール・更新・
//!   アンインストールを止めない）。フックは CLI 1回を3秒で打ち切るため、登録が終わらなかった CLI は状態に
//!   「未完了」と残り、ログオン時の `update-apply`・引数なしの起動・`mcp` の起動で（長めの上限で）やり直す。
//!   macOS ではフックが呼ばれないため、これらの起動だけで登録する。macOS にはアンインストーラーも無いため、
//!   解除は利用者が `uninstall-setup --apply` で行う（[`uninstall_setup`]）。
//! - Linux（AppImage）も macOS と同じく、フック・インストーラー・アンインストーラーが無い（利用者が AppImage を
//!   置いて起動するだけ）。登録・解除は macOS と同じ流れで行い、登録する実行ファイルは AppImage 本体にする
//!   （Velopack の `get_main_exe_path()` は起動のたびに変わるマウント先を指すため）。ログオン時の適用は
//!   XDG autostart（[`logon`]）。
//!
//! # 保存先
//! 設定（`auto_update`）と確認・失敗時刻は、状態フォルダー（`paths::Roots::state`）の
//! `app-update.json` に置く。Velopack の導入先（`current\`）は更新で入れ替わるため使わない。
//! プロセス間の排他は、同じ場所の `app-update.lock` を try-lock して行う。
//!
//! # フィード
//! 更新元の生成は [`update_source`] の1か所に閉じる。
use crate::{connect, paths::Roots, toolport};
use anyhow::{Result, ensure};
use serde_json::{Value, json};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use velopack::{
    ApplyWaitMode, UpdateCheck, UpdateManager, VelopackApp,
    locator::{self, LocationContext, VelopackLocator},
    sources::UpdateSource,
};

mod logon;
mod processes;
mod registration;
mod trust;

/// 本番の更新元。`releases.<channel>.json` と `*-full.nupkg` をここから配信する。
/// 厳格な `install` 用の `releases/<version>/index.json` とは別の階層にしている。
pub const FEED_URL: &str = "https://remnifold-updates.kagayoi.com/velopack";
/// 設定・確認時刻を保存するファイル名（状態フォルダー直下）。
pub const SETTINGS_FILE: &str = "app-update.json";
/// プロセス間の排他に使うファイル名（状態フォルダー直下）。
pub const LOCK_FILE: &str = "app-update.lock";
/// 診断用の小さなログ（フックはコンソールを持たないため、結果の確認はこのファイルで行う）。
pub const LOG_FILE: &str = "app-update.log";
/// 前回の確認（成功・失敗のどちらも）からこの時間が過ぎるまでは、ネットワークへ出ない。
pub const CHECK_INTERVAL: Duration = Duration::from_secs(24 * 60 * 60);
/// 常駐中に「確認の時期か」を見直す間隔。壁時計で判定し直すので、スリープ明けや設定変更にも追随する。
pub const POLL_INTERVAL: Duration = Duration::from_secs(60 * 60);

/// 自動更新の設定と、前回の確認・失敗時刻。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AutoUpdateSettings {
    /// 確認・取得を自動で行うか。未設定は `true`（既定ON）。キー名は `auto_update`。
    pub auto_update: bool,
    /// 前回の確認に成功した時刻（UNIX秒）。
    pub last_checked_at: Option<u64>,
    /// 前回の確認に失敗した時刻（UNIX秒）。失敗しても24時間は再試行しない（起動の多い MCP が毎回通信しないため）。
    pub last_failed_at: Option<u64>,
}

impl Default for AutoUpdateSettings {
    fn default() -> Self {
        Self {
            auto_update: true,
            last_checked_at: None,
            last_failed_at: None,
        }
    }
}

/// JSON から設定を作る。壊れた JSON・型の違う項目は項目ごとに既定値へ戻し、決して失敗しない
/// （更新機能の不調で MCP やフックを止めないため）。
pub fn parse_settings(bytes: &[u8]) -> AutoUpdateSettings {
    let Ok(value) = serde_json::from_slice::<Value>(without_bom(bytes)) else {
        return AutoUpdateSettings::default();
    };
    AutoUpdateSettings {
        auto_update: value
            .get("auto_update")
            .and_then(Value::as_bool)
            .unwrap_or(true),
        last_checked_at: value.get("last_checked_at").and_then(Value::as_u64),
        last_failed_at: value.get("last_failed_at").and_then(Value::as_u64),
    }
}

/// 状態フォルダーから設定を読む。無い・読めない・通常ファイルでない場合は既定値。
pub fn load_settings(state_dir: &Path) -> AutoUpdateSettings {
    let path = state_dir.join(SETTINGS_FILE);
    match fs::symlink_metadata(&path) {
        Ok(meta) if meta.is_file() => fs::read(&path)
            .map(|bytes| parse_settings(&bytes))
            .unwrap_or_default(),
        _ => AutoUpdateSettings::default(),
    }
}

fn without_bom(bytes: &[u8]) -> &[u8] {
    bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes)
}

/// 設定ファイルの内容。無ければ空のオブジェクト。解析できない・オブジェクトでない内容は `.broken` へ
/// 退避して空にする。読めない・退避できないときは Err。
fn settings_value(state_dir: &Path) -> Result<Value> {
    let path = state_dir.join(SETTINGS_FILE);
    let missing = |error: &std::io::Error| error.kind() == std::io::ErrorKind::NotFound;
    let bytes = match fs::symlink_metadata(&path) {
        Ok(meta) if meta.is_file() => match fs::read(&path) {
            Ok(bytes) => Some(bytes),
            Err(error) if missing(&error) => None,
            Err(error) => return Err(error.into()),
        },
        Ok(_) => anyhow::bail!("The update settings path is not a regular file"),
        Err(error) if missing(&error) => None,
        Err(error) => return Err(error.into()),
    };
    Ok(match bytes {
        None => json!({}),
        Some(bytes) => match serde_json::from_slice::<Value>(without_bom(&bytes)) {
            Ok(value) if value.is_object() => value,
            _ => {
                let broken = format!("{SETTINGS_FILE}.broken");
                fs::rename(&path, state_dir.join(&broken))?;
                log_line_in(
                    state_dir,
                    &format!("auto-update: unreadable settings moved to {broken}"),
                );
                json!({})
            }
        },
    })
}

/// 利用者が明示していない確認・適用が使う設定。読めないときは None（何もせず、ログに残す）。
fn automatic_settings(state_dir: &Path) -> Option<AutoUpdateSettings> {
    match settings_value(state_dir) {
        Ok(value) => Some(parse_settings(value.to_string().as_bytes())),
        Err(error) => {
            log_line_in(
                state_dir,
                &format!("auto-update: skipped, settings cannot be read: {error}"),
            );
            None
        }
    }
}

/// 時刻の1項目だけを書き換える。ファイルにある他のキー（利用者が足した項目を含む）は保つ。
/// 読めないときは何も書かない。
/// 書き込み側は排他ロックの保持者だけなので、読み取り→変更→原子的置換で足りる。
fn record_time(state_dir: &Path, key: &str, now: u64) -> Result<()> {
    let mut value = settings_value(state_dir)?;
    value[key] = json!(now);
    crate::common::atomic_write(
        &state_dir.join(SETTINGS_FILE),
        &[serde_json::to_vec_pretty(&value)?, b"\n".to_vec()].concat(),
        false,
    )
}

/// 現在時刻（UNIX秒）。時計が1970年より前の異常値でも 0 として扱う。
pub fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

/// 前回の時刻から24時間以上たったか。未記録と、未来の時刻（時計の巻き戻し・手編集）は「時期」とみなす
/// （永久に確認しなくなるのを避けるため）。
pub fn is_due(last: Option<u64>, now: u64) -> bool {
    match last {
        None => true,
        Some(last) if last > now => true,
        Some(last) => now - last >= CHECK_INTERVAL.as_secs(),
    }
}

/// 自動で確認・取得をするべきか。ON で、成功時刻と失敗時刻の両方が24時間より前のときだけ真。
pub fn should_check(settings: &AutoUpdateSettings, now: u64) -> bool {
    settings.auto_update
        && is_due(settings.last_checked_at, now)
        && is_due(settings.last_failed_at, now)
}

/// 更新元を作る。公開先を変えるときはこの関数だけを差し替える。
///
/// `update-feed-test` 機能付きのビルドに限り、環境変数 `REMNIFOLD_UPDATE_FEED_DIR` の
/// ローカルフォルダーを更新元にできる（隔離した E2E 検証用。本番ビルドにこの分岐は残らない）。
fn update_source() -> Box<dyn UpdateSource> {
    #[cfg(feature = "update-feed-test")]
    if let Some(directory) = std::env::var_os("REMNIFOLD_UPDATE_FEED_DIR") {
        return Box::new(velopack::sources::FileSource::new(PathBuf::from(directory)));
    }
    Box::new(velopack::sources::HttpSource::new(FEED_URL))
}

/// Velopack 管理下（Setup で導入された `current\` 配下）なら、その配置情報。
/// 開発ビルドや旧 `install` 版では None（その場合、このモジュールは何もしない）。
fn locate() -> Option<VelopackLocator> {
    locator::auto_locate_app_manifest(LocationContext::FromCurrentExe).ok()
}

/// Setup（Velopack）で導入されたビルドか。直接起動の案内（[`welcome`]）を出してよいかの判定に使う。
pub fn is_managed() -> bool {
    locate().is_some()
}

fn manager() -> Result<UpdateManager> {
    UpdateManager::new_boxed(update_source(), None, None)
        .map_err(|error| anyhow::anyhow!("Velopack update manager is unavailable: {error}"))
}

/// 診断ログへ1行足す。失敗は無視し（ログのために本処理を失敗させない）、肥大化したら作り直す。
fn log_line(message: &str) {
    log_line_in(&Roots::current().state, message);
}

fn log_line_in(dir: &Path, message: &str) {
    let path = dir.join(LOG_FILE);
    let _ = fs::create_dir_all(dir);
    if fs::metadata(&path).is_ok_and(|meta| meta.len() > 64 * 1024) {
        let _ = fs::remove_file(&path);
    }
    if let Ok(mut file) = fs::OpenOptions::new().create(true).append(true).open(&path) {
        let _ = writeln!(file, "{} {message}", now_unix());
    }
}

/// 起動直後の結果。
pub struct Startup {
    /// Setup 直後の初回起動か（Velopack の firstrun）。
    pub first_run: bool,
}

/// フックの処理を実行し、成否にかかわらず戻る（panic も飲み込む）。Velopack は処理の後に必ず
/// 終了コード 0 でプロセスを終えるため、ここで失敗を外へ出さない。
fn guarded(label: &str, work: impl FnOnce()) {
    if std::panic::catch_unwind(std::panic::AssertUnwindSafe(work)).is_err() {
        log_line(&format!("{label}: unexpected failure"));
    }
}

/// 登録が使う導入情報（登録する実行ファイル・packId・版）。
struct SetupContext {
    /// Claude Code・Codex とログオン時の適用に登録する実行ファイル。Windows は `current\remnifold.exe`、
    /// macOS は `.app/Contents/MacOS/remnifold`、Linux は AppImage 本体（引数はそのまま主実行ファイルへ渡る）。
    executable: PathBuf,
    app_id: String,
    version: String,
}

impl SetupContext {
    fn detect() -> Option<Self> {
        let locator = locate()?;
        #[cfg(target_os = "linux")]
        let executable = locator.get_appimage_path();
        #[cfg(not(target_os = "linux"))]
        let executable = locator.get_main_exe_path();
        Some(Self {
            executable,
            app_id: locator.get_manifest_id(),
            version: locator.get_manifest_version_full_string(),
        })
    }
}

/// インストール・更新の直後の登録（Windows のフック）。`fresh`（インストール）のときは前回の登録を忘れ（以前のパスは残し）、
/// Claude Code・Codex とログオン時の適用を全て張り直す。更新では [`registration::plan_with_hooks_target`] のとおり、
/// ログオン時の適用とフックだけを張り直し、MCP の登録はパスが同じなら CLI を呼ばない（使用中のセッションの
/// 登録を外して付け直さない）。CLI は1回3秒で打ち切り（フックの時間制限のため）、終わらなかった CLI は状態に
/// 未完了と残して、ログオン時の `update-apply` などでやり直す。
#[cfg_attr(not(windows), allow(dead_code))]
fn register_everything(label: &str, fresh: bool, budget: Option<Duration>) {
    let Some(context) = SetupContext::detect() else {
        log_line(&format!("{label}: not a Velopack installation; skipped"));
        return;
    };
    if fresh && let Err(error) = registration::reset(&Roots::current().state) {
        log_line(&format!(
            "{label}: previous registration state not reset: {error}"
        ));
    }
    registration::ensure_within(&context, label, budget);
}

/// アンインストール前の解除。Claude Code・Codex の登録とログオン時の適用を外す。
#[cfg_attr(not(windows), allow(dead_code))]
fn unregister_everything() {
    let Some(context) = SetupContext::detect() else {
        log_line("uninstall: not a Velopack installation; skipped");
        return;
    };
    for line in unregister_context(&context).0 {
        log_line(&format!("uninstall: {line}"));
    }
}

/// 解除の本体。結果を人が読める行（フックは診断ログへ、`uninstall-setup` は標準出力へ出す）と、
/// 失敗の有無で返す。
fn unregister_context(context: &SetupContext) -> (Vec<String>, bool) {
    let mut lines = Vec::new();
    let mut logon_failed = false;
    let state_dir = Roots::current().state;
    let state = registration::load(&state_dir);
    let former = registration::former_paths(&state, &context.executable.to_string_lossy());
    lines.push(
        match logon::unregister(&context.app_id, &context.executable) {
            Ok(removed) => format!("logon apply removed={removed}"),
            Err(error) => {
                logon_failed = true;
                format!("logon apply failed: {error}")
            }
        },
    );
    let gone: Vec<_> = former
        .into_iter()
        .filter(|path| logon::is_gone(path))
        .collect();
    let (tools, tools_failed) =
        connect::unregister_for_setup(&context.executable, &gone, &state.done);
    lines.extend(tools);
    let mut failed = logon_failed || !tools_failed.is_empty();
    if let Err(error) = registration::forget_except(&state_dir, &tools_failed, logon_failed) {
        failed = true;
        lines.push(format!("registration state not removed: {error}"));
    }
    (lines, failed)
}

/// `uninstall-setup --apply` の解除と結果の記入。打ち切りの無い入口なので、CLI の上限を長くする。
fn apply_removal(result: &mut Value, unregister: impl FnOnce() -> (Vec<String>, bool)) {
    connect::set_cli_timeout(connect::RETRY_CLI_TIMEOUT);
    let (lines, failed) = unregister();
    result["status"] = json!(if failed { "partial" } else { "removed" });
    result["results"] = json!(lines);
    result["next"] = json!(if failed {
        "Some registrations could not be removed. Run this command again before you delete or uninstall the app."
    } else {
        "Move the app to the Trash (macOS), delete the AppImage and /var/tmp/velopack/<packId> (Linux) or uninstall it from Settings (Windows). Your memory server, configuration and state folders are kept."
    });
}

/// Setup 版で、登録が今の自分を指していなければ（または前回終わらなかった CLI があれば）登録する
/// （[`registration`]）。引数なしの起動（.pkg の初回起動・AppImage の直接起動・スタートメニュー）、`mcp` の
/// 背景スレッド、ログオン時の `update-apply` から呼ぶ。Windows ではフックの3秒の打ち切りで終わらなかった
/// 登録をここで完了させる（フック以外なので CLI の上限を長めにする）。普段は状態ファイルを読むだけで終わる。
/// Velopack 管理外のビルドでは何もしない。panic しても呼び出し元（MCP・案内・適用）を止めない。
pub fn ensure_registered() {
    if let Some(context) = SetupContext::detect() {
        connect::set_cli_timeout(connect::RETRY_CLI_TIMEOUT);
        guarded("register", || registration::ensure(&context, "register"));
    }
}

/// Setup 版の解除（`remnifold uninstall-setup [--apply]`）。macOS・Linux には Velopack のアンインストーラーが
/// 無いため、利用者が .app をゴミ箱へ入れる（AppImage を消す）前にこれを実行する。Windows でも、アンインストーラーと同じ解除を
/// 手動で行える。`--apply` が無ければ、何を外すかを示すだけで何も変えない。
pub fn uninstall_setup(args: &[String]) -> Result<Value> {
    let mut apply = false;
    for arg in args {
        match arg.as_str() {
            "--apply" => apply = true,
            "--help" | "-h" => {
                return Ok(json!({
                    "usage": "remnifold uninstall-setup [--apply]",
                    "description": "Removes the Setup installation's Claude Code/Codex registrations and logon update entry that point at this executable. Without --apply, only the plan is shown."
                }));
            }
            _ => anyhow::bail!(
                "Unknown uninstall-setup option. Use remnifold uninstall-setup --help."
            ),
        }
    }
    let Some(context) = SetupContext::detect() else {
        return Ok(
            json!({"status":"unmanaged","reason":"this executable is not a Setup (Velopack) installation"}),
        );
    };
    let mut result = json!({
        "executable": context.executable,
        "appId": context.app_id,
        "logonEntry": logon::describe(&context.app_id),
        "applied": apply,
    });
    if !apply {
        result["status"] = json!("planned");
        result["next"] = json!(
            "Run again with --apply, then move the app to the Trash (macOS), delete the AppImage (Linux) or uninstall it from Settings (Windows)."
        );
        return Ok(result);
    }
    apply_removal(&mut result, || {
        let (lines, failed) = unregister_context(&context);
        log_line(&format!("uninstall-setup: {}", lines.join("; ")));
        (lines, failed)
    });
    Ok(result)
}

/// `main()` の最初（引数の解析より前）に、全サブコマンド共通で呼ぶ。
///
/// - 起動時の自動適用を切る（多プロセス型のため。適用は `update-apply` だけが行う）。
/// - Velopack のフック引数（`--veloapp-*`）は、ここで処理して終了コード 0 で終える。
/// - 管理外のビルドでは、Velopack 側が何もせずに戻る。
pub fn startup() -> Startup {
    let first_run = AtomicBool::new(false);
    let mut app = VelopackApp::build().set_auto_apply_on_startup(false);
    #[cfg(windows)]
    {
        app = app
            .on_after_install_fast_callback(|_| {
                guarded("install", || register_everything("install", true, None))
            })
            .on_after_update_fast_callback(|_| {
                guarded("updated", || {
                    register_everything("updated", false, Some(registration::UPDATED_HOOK_BUDGET))
                })
            })
            .on_before_uninstall_fast_callback(|_| guarded("uninstall", unregister_everything));
    }
    app = app.on_first_run(|_| first_run.store(true, Ordering::SeqCst));
    app.run();
    Startup {
        first_run: first_run.load(Ordering::SeqCst),
    }
}

/// 状態フォルダーのロックを取る。他のプロセスが保持していれば None（その場合は何もしない）。
fn try_lock(state_dir: &Path) -> Option<fs::File> {
    try_lock_named(state_dir, LOCK_FILE)
}

/// 状態フォルダーの指定のロックファイルを try-lock する。保持はファイルを閉じるまで（プロセスの終了を含む）。
fn try_lock_named(state_dir: &Path, name: &str) -> Option<fs::File> {
    fs::create_dir_all(state_dir).ok()?;
    let file = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(state_dir.join(name))
        .ok()?;
    file.try_lock().ok()?;
    Some(file)
}

/// 確認・取得を1回行う。新版があれば取得だけして、適用はしない。
fn check_and_download() -> Result<String> {
    let manager = manager()?;
    Ok(match manager.check_for_updates()? {
        UpdateCheck::UpdateAvailable(info) => {
            manager.download_updates(&info, None)?;
            format!(
                "downloaded {}; it is applied at the next logon",
                info.TargetFullRelease.Version
            )
        }
        UpdateCheck::NoUpdateAvailable => "up to date".to_owned(),
        UpdateCheck::RemoteIsEmpty => "the update feed is empty".to_owned(),
    })
}

/// 時期なら、ロックを取って確認・取得する。結果は設定ファイルに記録する。
fn background_cycle(state_dir: &Path) {
    if !should_check(&load_settings(state_dir), now_unix()) {
        return;
    }
    let Some(_lock) = try_lock(state_dir) else {
        return;
    };
    if !automatic_settings(state_dir).is_some_and(|settings| should_check(&settings, now_unix())) {
        return;
    }
    let record = |key| {
        if let Err(error) = record_time(state_dir, key, now_unix()) {
            log_line_in(
                state_dir,
                &format!("auto-update: time not recorded: {error}"),
            );
        }
    };
    match check_and_download() {
        Ok(message) => {
            record("last_checked_at");
            log_line(&format!("auto-update: {message}"));
        }
        Err(error) => {
            record("last_failed_at");
            log_line(&format!("auto-update failed: {error:#}"));
        }
    }
}

/// `mcp` の起動後に、確認・取得の専用スレッドを始める。Velopack 管理外では何もしない。
///
/// 標準出力は MCP のプロトコル専用のため、このスレッドは何も出力しない（結果は診断ログだけ）。
/// プロセスの終了で一緒に止まるので join しない。呼び出しは `mcp` の起動ごとに1回だけにする。
pub fn spawn_background() {
    if locate().is_none() {
        return;
    }
    let state_dir = Roots::current().state;
    let spawned = std::thread::Builder::new()
        .name("remnifold-auto-update".into())
        .spawn(move || {
            ensure_registered();
            loop {
                if std::panic::catch_unwind(|| background_cycle(&state_dir)).is_err() {
                    log_line("auto-update: unexpected failure");
                }
                std::thread::sleep(POLL_INTERVAL);
            }
        });
    if let Err(error) = spawned {
        log_line(&format!("auto-update thread could not start: {error}"));
    }
}

/// `update-apply` の結果。
#[derive(Debug, PartialEq, Eq)]
pub enum ApplyOutcome {
    /// Velopack 管理外（開発ビルド・旧 install 版）。
    Unmanaged,
    /// 設定で自動更新が切られている。
    Disabled,
    /// 保留中の更新が無い。
    NothingPending,
    /// 導入先から他のプロセスが動いているため、適用しなかった（次のログオンに回す）。
    Busy(Vec<u32>),
    /// 署名者などの検証に通らず、適用しなかった。
    Untrusted(String),
    /// 適用を Update.exe に依頼した（このプロセスの終了を待って入れ替わる。再起動しない）。
    Applied(String),
}

impl ApplyOutcome {
    /// 標準出力へ1行で出す JSON。
    pub fn to_json(&self) -> Value {
        match self {
            Self::Unmanaged => json!({"status":"unmanaged"}),
            Self::Disabled => json!({"status":"disabled"}),
            Self::NothingPending => json!({"status":"nothingPending"}),
            Self::Busy(pids) => json!({"status":"busy","processes":pids.len()}),
            Self::Untrusted(reason) => json!({"status":"untrusted","reason":reason}),
            Self::Applied(version) => json!({"status":"applied","version":version}),
        }
    }
}

/// 保留中の更新を、安全な場合だけ適用する。強制終了も再起動もしない。
pub fn update_apply() -> Result<ApplyOutcome> {
    let Some(locator) = locate() else {
        return Ok(ApplyOutcome::Unmanaged);
    };
    ensure_registered();
    let state_dir = Roots::current().state;
    if !automatic_settings(&state_dir).is_some_and(|settings| settings.auto_update) {
        return Ok(ApplyOutcome::Disabled);
    }
    let manager = manager()?;
    let Some(pending) = manager.get_update_pending_restart() else {
        return Ok(ApplyOutcome::NothingPending);
    };
    #[cfg(not(target_os = "linux"))]
    let root = locator.get_root_dir();
    #[cfg(target_os = "linux")]
    let root = locator.get_appimage_path();
    let others = processes::others_in(&root, std::process::id())?;
    if !others.is_empty() {
        log_line(&format!(
            "update-apply: skipped, {} other process(es) are running from the install folder",
            others.len()
        ));
        return Ok(ApplyOutcome::Busy(others));
    }
    let package = locator.get_packages_dir().join(&pending.FileName);
    ensure!(package.is_file(), "The pending update package is missing.");
    if let Err(error) = trust::verify_package(&package) {
        log_line(&format!("update-apply: refused: {error}"));
        return Ok(ApplyOutcome::Untrusted(error.to_string()));
    }
    manager.unsafe_apply_updates(
        &pending,
        true,
        ApplyWaitMode::WaitPid(std::process::id()),
        false,
        Vec::<String>::new(),
    )?;
    log_line(&format!("update-apply: applying {}", pending.Version));
    Ok(ApplyOutcome::Applied(pending.Version.clone()))
}

/// Toolport が別の実行ファイルで Remnifold を提供しているクライアントごとの案内（`welcome.toolport_foreign`）。
/// 直接登録は省かれているので、Toolport 側の command をこの実行ファイルへ向け直すよう促す。
fn toolport_foreign_notices() -> Vec<String> {
    let Some(context) = SetupContext::detect() else {
        return Vec::new();
    };
    let executable = context.executable.to_string_lossy().into_owned();
    let state = registration::load(&crate::paths::Roots::current().state);
    foreign_clients(&state, |tool| registration::detect_tool(tool, &executable))
        .into_iter()
        .map(|(client, command)| {
            crate::locale::tr_with(
                "welcome.toolport_foreign",
                &[
                    ("client", client),
                    ("command", &command),
                    ("executable", &executable),
                ],
            )
        })
        .collect()
}

/// 状態ファイルで `toolport-foreign` として直接登録を省いたクライアントだけを、表示名と Toolport 側の command で返す。
/// 状態は案内の直前の登録処理が書いたものなので、direct・off・done のクライアントには案内しない。
fn foreign_clients(
    state: &registration::State,
    detect: impl Fn(&str) -> toolport::Detection,
) -> Vec<(&'static str, String)> {
    let mut clients = Vec::new();
    for (tool, client) in [("claude", "Claude Code"), ("codex", "Codex")] {
        if !registration::is_toolport_foreign(state, tool) {
            continue;
        }
        if let toolport::Detection::ServedElsewhere { command, .. } = detect(tool) {
            clients.push((client, command));
        }
    }
    clients
}

/// 利用者が直接起動したとき（Setup 直後の初回起動、スタートメニューからの起動）の案内。
/// `mcp` として stdin を待たず、導入済み・登録済みであることと次の手順を示す。
/// 端末が対話的で接続が未設定なら、そのまま `setup` を始める。
pub fn welcome(first_run: bool) -> Result<()> {
    use crate::locale::tr;
    use std::io::IsTerminal;
    println!("{}", tr("welcome.installed"));
    println!("{}", tr("welcome.updates"));
    for line in toolport_foreign_notices() {
        println!("{line}");
    }
    let roots = Roots::current();
    let configured = crate::paths::config_file(&roots, &crate::common::codex_home())
        .ok()
        .flatten()
        .is_some();
    let interactive = std::io::stdin().is_terminal() && std::io::stdout().is_terminal();
    welcome_steps(
        first_run,
        (configured, interactive),
        &mut std::io::BufReader::with_capacity(1, std::io::stdin()),
        &mut ConsoleOut,
        crate::local::setup,
    )
}

/// 標準出力へ println! 相当で書く。書けなければ println! と同じく panic する。
struct ConsoleOut;

impl Write for ConsoleOut {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        std::io::stdout()
            .write_all(buf)
            .expect("failed printing to stdout");
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        std::io::stdout().flush().expect("failed flushing stdout");
        Ok(())
    }
}

/// 案内の続き（接続済みの案内、未接続なら次の手順と対話的な接続設定）。入出力と接続設定は差し替えられる。
/// `state` は（接続設定が済んでいるか, 端末が対話的か）。対話的でない起動は入力を読まない。
fn welcome_steps(
    first_run: bool,
    state: (bool, bool),
    input: &mut impl std::io::BufRead,
    output: &mut impl Write,
    setup: impl FnOnce(&[String]) -> Result<()>,
) -> Result<()> {
    use crate::locale::tr;
    let (configured, interactive) = state;
    if configured {
        writeln!(output, "{}", tr("welcome.configured"))?;
        return Ok(());
    }
    writeln!(output, "{}", tr("welcome.next"))?;
    if !interactive {
        writeln!(output, "{}", tr("welcome.run_setup"))?;
        return Ok(());
    }
    write!(output, "{}", tr("welcome.prompt_url"))?;
    output.flush()?;
    let mut line = String::new();
    input.read_line(&mut line)?;
    let url = line.trim();
    if url.is_empty() {
        writeln!(output, "{}", tr("welcome.later"))?;
    } else {
        setup(&["--base-url".to_string(), url.to_string()])?;
    }
    if first_run {
        write!(output, "{}", tr("welcome.press_enter"))?;
        output.flush()?;
        let mut ignored = String::new();
        let _ = input.read_line(&mut ignored);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch() -> PathBuf {
        let root = std::env::temp_dir().join(format!("app-update-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        root
    }

    #[test]
    fn broken_or_mistyped_json_falls_back_per_field() {
        let default = AutoUpdateSettings::default();
        assert!(default.auto_update);
        assert_eq!(
            (default.last_checked_at, default.last_failed_at),
            (None, None)
        );
        assert_eq!(load_settings(&scratch()), default);
        assert!(!parse_settings(b"\xef\xbb\xbf{\"auto_update\":false}").auto_update);
        for broken in [&b""[..], b"{", b"not json", b"[1,2]", b"null", b"\xff\xfe"] {
            assert_eq!(parse_settings(broken), default);
        }
        let parsed =
            parse_settings(br#"{"auto_update":"no","last_checked_at":123,"last_failed_at":"x"}"#);
        assert!(parsed.auto_update);
        assert_eq!(parsed.last_checked_at, Some(123));
        assert_eq!(parsed.last_failed_at, None);
        assert!(!parse_settings(br#"{"auto_update":false}"#).auto_update);
    }

    #[test]
    fn recording_keeps_other_keys_and_each_time_separately() {
        let dir = scratch();
        fs::write(
            dir.join(SETTINGS_FILE),
            br#"{"auto_update":false,"note":"mine"}"#,
        )
        .unwrap();
        record_time(&dir, "last_checked_at", 1_000).unwrap();
        record_time(&dir, "last_failed_at", 2_000).unwrap();
        let settings = load_settings(&dir);
        assert!(!settings.auto_update);
        assert_eq!(settings.last_checked_at, Some(1_000));
        assert_eq!(settings.last_failed_at, Some(2_000));
        let value: Value =
            serde_json::from_slice(&fs::read(dir.join(SETTINGS_FILE)).unwrap()).unwrap();
        assert_eq!(value["note"], "mine");
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        fs::write(dir.join(SETTINGS_FILE), b"{ broken").unwrap();
        record_time(&dir, "last_checked_at", 5).unwrap();
        assert_eq!(load_settings(&dir).last_checked_at, Some(5));
        let broken = dir.join(format!("{SETTINGS_FILE}.broken"));
        assert_eq!(fs::read(&broken).unwrap(), b"{ broken");
        assert!(
            fs::read_to_string(dir.join(LOG_FILE))
                .unwrap()
                .contains(".broken")
        );
    }

    #[test]
    fn recording_keeps_settings_saved_with_a_byte_order_mark() {
        let dir = scratch();
        fs::write(
            dir.join(SETTINGS_FILE),
            b"\xef\xbb\xbf{\"auto_update\":false}",
        )
        .unwrap();
        record_time(&dir, "last_checked_at", 1).unwrap();
        assert!(!load_settings(&dir).auto_update);
    }

    #[test]
    fn unparsable_settings_are_not_overwritten_when_they_cannot_be_moved() {
        let dir = scratch();
        fs::write(dir.join(SETTINGS_FILE), b"[1]").unwrap();
        fs::create_dir_all(dir.join(format!("{SETTINGS_FILE}.broken/occupied"))).unwrap();
        assert!(record_time(&dir, "last_checked_at", 1).is_err());
        assert_eq!(fs::read(dir.join(SETTINGS_FILE)).unwrap(), b"[1]");
    }

    #[test]
    fn settings_that_cannot_be_read_stop_the_automatic_cycle() {
        let dir = scratch();
        assert!(automatic_settings(&dir).is_some_and(|settings| settings.auto_update));
        fs::create_dir(dir.join(SETTINGS_FILE)).unwrap();
        assert_eq!(automatic_settings(&dir), None);
        background_cycle(&dir);
        let log = fs::read_to_string(dir.join(LOG_FILE)).unwrap();
        assert_eq!(log.matches("settings cannot be read").count(), 2);

        let dir = scratch();
        fs::write(dir.join(SETTINGS_FILE), b"[1]").unwrap();
        fs::create_dir_all(dir.join(format!("{SETTINGS_FILE}.broken/occupied"))).unwrap();
        assert_eq!(automatic_settings(&dir), None);
    }

    #[cfg(unix)]
    #[test]
    fn unreadable_settings_are_left_alone() {
        use std::os::unix::fs::PermissionsExt;
        let dir = scratch();
        let path = dir.join(SETTINGS_FILE);
        fs::write(&path, b"{\"auto_update\":false}").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o000)).unwrap();
        if fs::read(&path).is_err() {
            assert!(record_time(&dir, "last_checked_at", 1).is_err());
        }
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"{\"auto_update\":false}");
    }

    #[test]
    fn a_removal_waits_longer_and_reports_partial_failure() {
        assert!(connect::short_limit(true));
        assert!(!connect::short_limit(false));
        for (failed, status) in [(true, "partial"), (false, "removed")] {
            let mut result = json!({});
            apply_removal(&mut result, || {
                assert!(!connect::short_limit(true));
                assert!(!connect::short_limit(false));
                assert_eq!(
                    connect::tool_registration_worst_case(),
                    connect::RETRY_CLI_TIMEOUT * 3
                );
                (vec!["line".to_owned()], failed)
            });
            assert_eq!(result["status"], status);
            assert_eq!(result["results"], json!(["line"]));
            assert_eq!(
                result["next"]
                    .as_str()
                    .unwrap()
                    .contains("Run this command again"),
                failed
            );
        }
        connect::set_cli_timeout(connect::HOOK_CLI_TIMEOUT);
    }

    #[test]
    fn throttle_counts_both_success_and_failure_times() {
        let day = CHECK_INTERVAL.as_secs();
        assert!(is_due(None, 10));
        assert!(!is_due(Some(1_000), 1_000 + day - 1));
        assert!(is_due(Some(1_000), 1_000 + day));
        assert!(is_due(Some(5_000), 1_000));
        let now = 1_000_000;
        let due = AutoUpdateSettings {
            auto_update: true,
            last_checked_at: Some(now - day),
            last_failed_at: Some(now - day),
        };
        assert!(should_check(&due, now));
        assert!(!should_check(
            &AutoUpdateSettings {
                last_failed_at: Some(now - 60),
                ..due
            },
            now
        ));
        assert!(!should_check(
            &AutoUpdateSettings {
                last_checked_at: Some(now - 60),
                ..due
            },
            now
        ));
        assert!(!should_check(
            &AutoUpdateSettings {
                auto_update: false,
                ..due
            },
            now
        ));
    }

    #[test]
    fn lock_is_exclusive_between_holders() {
        let dir = scratch();
        let first = try_lock(&dir).expect("first holder");
        assert!(try_lock(&dir).is_none(), "second holder must not run");
        drop(first);
        assert!(try_lock(&dir).is_some());
    }

    #[test]
    fn unmanaged_builds_do_nothing() {
        assert!(locate().is_none());
        assert_eq!(update_apply().unwrap(), ApplyOutcome::Unmanaged);
        spawn_background();
    }

    #[test]
    fn outcomes_report_stable_status_codes() {
        assert_eq!(
            ApplyOutcome::NothingPending.to_json()["status"],
            "nothingPending"
        );
        assert_eq!(ApplyOutcome::Busy(vec![1, 2]).to_json()["processes"], 2);
        assert_eq!(
            ApplyOutcome::Applied("9.0.1".into()).to_json()["version"],
            "9.0.1"
        );
    }
}
