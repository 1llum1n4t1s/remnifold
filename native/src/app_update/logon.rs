//! ログオン時に更新の適用（`remnifold update-apply`）を起動する登録。
//!
//! 多プロセス型の Remnifold は、日中に適用すると他のセッションの MCP を強制終了してしまうため
//! （Velopack の適用は導入先の自分以外の全プロセスを止める）、適用はログオン時だけに行う。
//! その起動点をここで登録・解除する。
//! 別の導入先を指すものでも、書かれた実行ファイルが無くなっていれば、移動前の自分の登録として扱う。
//!
//! - Windows: HKCU の Run キーに値を1つ置く。値名は packId に紐づけ（`<packId> Update`）、
//!   別の導入先を指す同名の値は上書きも削除もしない（同じ packId の別の導入や、他の製品の値を壊さない）。
//! - macOS: `~/Library/LaunchAgents/com.kagayoi.<packId>.update.plist` を置く（`RunAtLoad` で
//!   ログイン時に1回だけ `update-apply` を起動する）。Windows と同じく、別の導入先を指す同名の plist は
//!   上書きも削除もしない。登録時に `launchctl bootstrap` はしない（すぐに起動させず、次のログインで
//!   読み込ませるため）。解除時は、読み込み済みなら `launchctl bootout` してから plist を消す。
//! - Linux: XDG autostart（`$XDG_CONFIG_HOME/autostart`、未設定・相対なら `~/.config/autostart`）に
//!   `com.kagayoi.<packId>.update.desktop` を置く。デスクトップ環境がログイン時に1回だけ
//!   `<AppImage> update-apply` を起動する。起動するのは AppImage 本体（マウント先の実行ファイルは起動ごとに
//!   消えるため）。他の OS と同じく、別の導入先を指す同名のファイルは上書きも削除もしない。
use std::path::{Path, PathBuf};

/// 登録の結果。
#[derive(Debug, PartialEq, Eq)]
pub enum Registration {
    /// 値を新しく作った。
    Created,
    /// 自分の導入先を指す既存の値を、最新の定義へ更新した。
    Updated,
    /// 既に同じ定義だった。
    Unchanged,
    /// 別の導入先を指す同名の値があるため、触らなかった。
    ForeignKept,
}

/// Run キーの値名。packId に紐づけ、他の製品や別の packId の値と衝突しない。
#[cfg_attr(not(windows), allow(dead_code))]
pub fn value_name(app_id: &str) -> String {
    format!("{app_id} Update")
}

/// Run キーに書くコマンド。
///
/// remnifold.exe はコンソール版のため、そのまま起動するとログオンのたびにコンソールが一瞬出る。
/// `conhost.exe --headless` 経由にして、ウィンドウを作らずに起動する。
/// パスは二重引用符で囲む（空白を含む導入先でも1つの引数になる）。
#[cfg_attr(not(windows), allow(dead_code))]
pub fn run_command(executable: &Path) -> String {
    let conhost = std::env::var_os("SystemRoot")
        .map(|root| Path::new(&root).join("System32").join("conhost.exe"))
        .map(|path| path.to_string_lossy().into_owned())
        .unwrap_or_else(|| "conhost.exe".to_string());
    format!(
        "\"{conhost}\" --headless \"{}\" update-apply",
        executable.display()
    )
}

/// 既存の値が、この導入先の実行ファイルを指しているか（引用符で囲んだパスを大小無視で含むか）。
#[cfg_attr(not(windows), allow(dead_code))]
pub fn points_at(command: &str, executable: &Path) -> bool {
    let needle = format!("\"{}\"", executable.display()).to_ascii_lowercase();
    command.to_ascii_lowercase().contains(&needle)
}

/// 実体がもう無いと確かめられるパスか（確かめられないときは、あるものとして扱う）。
pub fn is_gone(path: &Path) -> bool {
    matches!(path.try_exists(), Ok(false))
}

/// 実体が無くなった登録先か。相対パスなど、場所を特定できない形は「ある」として扱う。
fn vanished(path: &Path) -> bool {
    path.is_absolute() && is_gone(path)
}

/// 既存の登録が自分のものか。今の実行ファイルを指すか、書かれた実行ファイルの実体が無いもの
/// （登録名は packId 専用なので、同じ製品の移動前の登録とみなせる）。
fn owns(
    existing: &str,
    executable: &Path,
    points_at: impl Fn(&str, &Path) -> bool,
    registered: impl Fn(&str) -> Option<PathBuf>,
    gone: &dyn Fn(&Path) -> bool,
) -> bool {
    points_at(existing, executable) || registered(existing).is_some_and(|path| gone(&path))
}

/// Run の値から、`update-apply` の直前の引用されたパスを取り出す。
#[cfg_attr(not(windows), allow(dead_code))]
fn registered_in_command(command: &str) -> Option<PathBuf> {
    let quoted = command.strip_suffix(" update-apply")?.strip_suffix('"')?;
    let (_, path) = quoted.rsplit_once('"')?;
    (!path.is_empty()).then(|| PathBuf::from(path))
}

/// 登録する。値が無ければ作り、自分のもの（[`owns`]）なら更新し、別の場所を指す値は触らない。
pub fn register(app_id: &str, executable: &Path) -> std::io::Result<Registration> {
    #[cfg(windows)]
    {
        windows::register_in(
            &windows::RegKey::current_user(),
            windows::RUN_SUBKEY,
            app_id,
            executable,
            &vanished,
        )
    }
    #[cfg(target_os = "macos")]
    {
        macos::register_in(&macos::launch_agents_dir(), app_id, executable, &vanished)
    }
    #[cfg(target_os = "linux")]
    {
        xdg::register_in(&xdg::autostart_dir(), app_id, executable, &vanished)
    }
}

/// 登録先の場所（診断・案内の表示用）。Windows は Run キーの値名、macOS は plist、Linux は .desktop のパス。
pub fn describe(app_id: &str) -> String {
    #[cfg(windows)]
    {
        format!(r"HKCU\{}\{}", windows::RUN_SUBKEY, value_name(app_id))
    }
    #[cfg(target_os = "macos")]
    {
        macos::plist_path(&macos::launch_agents_dir(), app_id)
            .display()
            .to_string()
    }
    #[cfg(target_os = "linux")]
    {
        xdg::desktop_path(&xdg::autostart_dir(), app_id)
            .display()
            .to_string()
    }
}

/// 解除する。自分のもの（[`owns`]）だけを消し、消したかを返す。
pub fn unregister(app_id: &str, executable: &Path) -> std::io::Result<bool> {
    #[cfg(windows)]
    {
        windows::unregister_in(
            &windows::RegKey::current_user(),
            windows::RUN_SUBKEY,
            app_id,
            executable,
            &vanished,
        )
    }
    #[cfg(target_os = "macos")]
    {
        let dir = macos::launch_agents_dir();
        if macos::owns_file(&dir, app_id, executable, &vanished) {
            macos::bootout(app_id);
        }
        macos::unregister_in(&dir, app_id, executable, &vanished)
    }
    #[cfg(target_os = "linux")]
    {
        xdg::unregister_in(&xdg::autostart_dir(), app_id, executable, &vanished)
    }
}

/// 登録の判定（全 OS 共通）。値が無ければ作り、同じなら何もせず、自分のもの（`ours`）なら書き直し、
/// それ以外は他の導入のものとして触らない。
fn reconcile(
    existing: Option<&str>,
    desired: &str,
    ours: impl FnOnce(&str) -> bool,
    write: impl FnOnce(&str) -> std::io::Result<()>,
) -> std::io::Result<Registration> {
    let outcome = match existing {
        None => Registration::Created,
        Some(existing) if existing == desired => return Ok(Registration::Unchanged),
        Some(existing) if ours(existing) => Registration::Updated,
        Some(_) => return Ok(Registration::ForeignKept),
    };
    write(desired)?;
    Ok(outcome)
}

/// 自分のもの（`ours`）だけを消し、消したかを返す（全 OS 共通）。
fn remove_own(
    existing: Option<&str>,
    ours: impl FnOnce(&str) -> bool,
    delete: impl FnOnce() -> std::io::Result<()>,
) -> std::io::Result<bool> {
    match existing {
        Some(existing) if ours(existing) => {
            delete()?;
            Ok(true)
        }
        _ => Ok(false),
    }
}

/// 既存の登録ファイル（通常ファイル）を読む。無ければ None。リンクなど通常ファイルでないものは、
/// 他の導入のものとして扱えるよう空文字を返す（上書きも削除もしない側へ倒す）。
fn read_existing(path: &Path) -> std::io::Result<Option<String>> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() => Ok(Some(
            String::from_utf8_lossy(&std::fs::read(path)?).into_owned(),
        )),
        Ok(_) => Ok(Some(String::new())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

/// 登録ファイルを置き換える（置き場のフォルダーが無ければ作る）。
fn write_file(path: &Path, body: &str) -> std::io::Result<()> {
    crate::common::atomic_write(path, body.as_bytes(), false).map_err(std::io::Error::other)
}

/// Linux の XDG autostart（ログイン時に `update-apply` を1回起動する .desktop ファイル）。
///
/// 設計の要点:
/// - ファイル名は `com.kagayoi.<packId>.update.desktop`。packId に紐づけ、テスト用 packId と本番が衝突しない。
/// - `Exec` は Desktop Entry 仕様の引用規則で書く（パスを二重引用符で囲み、`"` `` ` `` `$` `\` を `\` で
///   エスケープしたうえで、文字列値としての `\` をもう一度重ねる。`%` は `%%`）。改行を含むパスは表せないので
///   登録しない（エラー）。
/// - どの導入のものかの判定には、`Exec` の解析ではなく専用のキー `X-Remnifold-Executable=<パス>` を使う
///   （引用の揺れに左右されない）。
/// - 呼び出し元に `REMNIFOLD_HOME`（設定・状態の置き場の上書き）があれば、ログイン時にも同じ場所を使うよう
///   `/usr/bin/env REMNIFOLD_HOME=… ` を前に付ける（macOS の `EnvironmentVariables` と同じ扱い）。
/// - `X-GNOME-Autostart-enabled=true` と `NoDisplay=true`、`Terminal=false`。端末もメニュー項目も出さない。
///
/// パスの組み立てと本文・照合は OS に依存しないため、Windows の単体テストでも確かめられるよう、
/// このモジュールは全 OS でコンパイルする（Linux 以外では呼ばれない）。
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
mod xdg {
    use super::*;
    use std::{io, path::PathBuf};

    /// 本番の置き場。`$XDG_CONFIG_HOME` が絶対パスならその配下、無ければ `~/.config`。
    /// 隔離検証では `HOME`・`XDG_CONFIG_HOME` を差し替えると、その配下になる。
    pub fn autostart_dir() -> PathBuf {
        std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .filter(|dir| dir.is_absolute())
            .unwrap_or_else(|| crate::common::home_dir().join(".config"))
            .join("autostart")
    }

    /// ファイル名の幹（launchd のラベルと同じ逆 DNS 形式）。
    pub fn entry_name(app_id: &str) -> String {
        format!("com.kagayoi.{app_id}.update")
    }

    pub fn desktop_path(dir: &Path, app_id: &str) -> PathBuf {
        dir.join(format!("{}.desktop", entry_name(app_id)))
    }

    /// Desktop Entry の文字列値のエスケープ（`\` を重ねる）。改行・CR・タブは表せないので None。
    fn string_value(text: &str) -> Option<String> {
        if text.contains(['\n', '\r', '\t']) {
            return None;
        }
        Some(text.replace('\\', "\\\\"))
    }

    /// `Exec` の1引数を引用する（仕様の「予約文字は二重引用符で囲み、`"` `` ` `` `$` `\` を `\` で前置」）。
    /// 文字列値としてのエスケープと `%` の重ねは呼び出し元（[`exec_line`]）で行う。
    fn quote_argument(text: &str) -> String {
        let mut quoted = String::with_capacity(text.len() + 2);
        quoted.push('"');
        for character in text.chars() {
            if matches!(character, '"' | '`' | '$' | '\\') {
                quoted.push('\\');
            }
            quoted.push(character);
        }
        quoted.push('"');
        quoted
    }

    /// `Exec=` の値（文字列値のエスケープと `%` の重ねを済ませたもの）。表せないパスなら None。
    pub fn exec_line(executable: &Path, remnifold_home: Option<&Path>) -> Option<String> {
        let mut arguments = Vec::new();
        if let Some(home) = remnifold_home {
            arguments.push("/usr/bin/env".to_string());
            arguments.push(quote_argument(&format!(
                "REMNIFOLD_HOME={}",
                home.to_string_lossy()
            )));
        }
        arguments.push(quote_argument(&executable.to_string_lossy()));
        arguments.push("update-apply".to_string());
        string_value(&arguments.join(" ").replace('%', "%%"))
    }

    /// 書き込む本文。表せないパス（改行を含むなど）なら None。
    pub fn desktop_body(
        app_id: &str,
        executable: &Path,
        remnifold_home: Option<&Path>,
    ) -> Option<String> {
        let exec = exec_line(executable, remnifold_home)?;
        let marker = string_value(&executable.to_string_lossy())?;
        let app = string_value(app_id)?;
        Some(format!(
            "[Desktop Entry]\nType=Application\nName=Remnifold update ({app})\nComment=Applies a downloaded Remnifold update at login when no other Remnifold process is running\nExec={exec}\nTerminal=false\nNoDisplay=true\nX-GNOME-Autostart-enabled=true\nX-Remnifold-Executable={marker}\n"
        ))
    }

    /// 本文が、この実行ファイル（AppImage）を起動するものか（専用キーの行が完全に一致するか）。
    pub fn points_at(body: &str, executable: &Path) -> bool {
        let Some(marker) = string_value(&executable.to_string_lossy()) else {
            return false;
        };
        let line = format!("X-Remnifold-Executable={marker}");
        body.lines().any(|candidate| candidate == line)
    }

    /// 専用キーの行から実行ファイルを取り出す（[`string_value`] の逆）。
    pub fn registered(body: &str) -> Option<PathBuf> {
        let value = body
            .lines()
            .find_map(|line| line.strip_prefix("X-Remnifold-Executable="))?;
        let path = value.replace("\\\\", "\\");
        (!path.is_empty() && string_value(&path).as_deref() == Some(value))
            .then(|| PathBuf::from(path))
    }

    pub fn register_in(
        dir: &Path,
        app_id: &str,
        executable: &Path,
        gone: &dyn Fn(&Path) -> bool,
    ) -> io::Result<Registration> {
        let path = desktop_path(dir, app_id);
        let home = std::env::var_os("REMNIFOLD_HOME")
            .map(PathBuf::from)
            .filter(|home| home.is_absolute());
        let desired = desktop_body(app_id, executable, home.as_deref()).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "the AppImage path cannot be written to a desktop entry",
            )
        })?;
        reconcile(
            read_existing(&path)?.as_deref(),
            &desired,
            |existing| owns(existing, executable, points_at, registered, gone),
            |body| write_file(&path, body),
        )
    }

    pub fn unregister_in(
        dir: &Path,
        app_id: &str,
        executable: &Path,
        gone: &dyn Fn(&Path) -> bool,
    ) -> io::Result<bool> {
        let path = desktop_path(dir, app_id);
        remove_own(
            read_existing(&path)?.as_deref(),
            |existing| owns(existing, executable, points_at, registered, gone),
            || std::fs::remove_file(&path),
        )
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn scratch() -> PathBuf {
            std::env::temp_dir().join(format!("remnifold-autostart-{}", uuid::Uuid::new_v4()))
        }

        #[test]
        fn entry_is_created_updated_and_removed_only_for_the_own_appimage() {
            let dir = scratch();
            let mine = Path::new("/home/a b/Apps/RemnifoldApp.AppImage");
            let other = Path::new("/opt/RemnifoldApp.AppImage");
            assert_eq!(
                register_in(&dir, "TestApp", mine, &|_| false).unwrap(),
                Registration::Created
            );
            std::fs::write(dir.join("other.desktop"), "other").unwrap();
            assert_eq!(
                register_in(&dir, "TestApp", mine, &|_| false).unwrap(),
                Registration::Unchanged
            );
            let path = desktop_path(&dir, "TestApp");
            assert!(path.ends_with("com.kagayoi.TestApp.update.desktop"));
            let body = std::fs::read_to_string(&path).unwrap();
            assert!(points_at(&body, mine) && !points_at(&body, other));
            assert!(body.starts_with("[Desktop Entry]\n"));
            for needed in [
                "Type=Application",
                "X-GNOME-Autostart-enabled=true",
                "Terminal=false",
            ] {
                assert!(body.lines().any(|line| line == needed), "{needed}");
            }
            assert!(body.lines().any(|line| line.starts_with("Exec=")
                && line.ends_with("\"/home/a b/Apps/RemnifoldApp.AppImage\" update-apply")));
            assert_eq!(
                register_in(&dir, "TestApp", other, &|_| false).unwrap(),
                Registration::ForeignKept
            );
            assert!(!unregister_in(&dir, "TestApp", other, &|_| false).unwrap());
            assert_eq!(std::fs::read_to_string(&path).unwrap(), body);
            std::fs::write(
                &path,
                format!(
                    "[Desktop Entry]\nX-Remnifold-Executable={}\n",
                    mine.display()
                ),
            )
            .unwrap();
            assert_eq!(
                register_in(&dir, "TestApp", mine, &|_| false).unwrap(),
                Registration::Updated
            );
            assert!(unregister_in(&dir, "TestApp", mine, &|_| false).unwrap());
            assert!(!path.exists());
            assert!(!unregister_in(&dir, "TestApp", mine, &|_| false).unwrap());
            assert_eq!(
                std::fs::read_to_string(dir.join("other.desktop")).unwrap(),
                "other"
            );
            let _ = std::fs::remove_dir_all(&dir);
        }

        #[test]
        fn exec_quotes_reserved_characters_and_carries_home() {
            let exe = Path::new(r#"/tmp/a"b$c`d\e%f/R.AppImage"#);
            assert_eq!(
                exec_line(exe, None).unwrap(),
                r#""/tmp/a\\"b\\$c\\`d\\\\e%%f/R.AppImage" update-apply"#
            );
            let with_home = exec_line(Path::new("/x/R.AppImage"), Some(Path::new("/h o"))).unwrap();
            assert_eq!(
                with_home,
                r#"/usr/bin/env "REMNIFOLD_HOME=/h o" "/x/R.AppImage" update-apply"#
            );
            assert!(desktop_body("TestApp", Path::new("/tmp/a\nb"), None).is_none());
            assert!(!points_at(
                "X-Remnifold-Executable=/tmp/a",
                Path::new("/tmp/a\nb")
            ));
            let body = desktop_body("TestApp", Path::new("/x/R.AppImage"), None).unwrap();
            assert!(points_at(&body, Path::new("/x/R.AppImage")));
            assert!(!points_at(&body, Path::new("/x/R.App")));
        }

        #[cfg(unix)]
        #[test]
        fn a_linked_entry_is_treated_as_foreign() {
            let dir = scratch();
            std::fs::create_dir_all(&dir).unwrap();
            let target = dir.join("target.desktop");
            std::fs::write(&target, "x").unwrap();
            std::os::unix::fs::symlink(&target, desktop_path(&dir, "TestApp")).unwrap();
            let exe = Path::new("/x/R.AppImage");
            assert_eq!(
                register_in(&dir, "TestApp", exe, &|_| false).unwrap(),
                Registration::ForeignKept
            );
            assert!(!unregister_in(&dir, "TestApp", exe, &|_| false).unwrap());
            assert_eq!(std::fs::read_to_string(&target).unwrap(), "x");
            let _ = std::fs::remove_dir_all(&dir);
        }
    }
}

/// macOS の LaunchAgent（ログイン時に `update-apply` を1回起動する）。
///
/// 設計の要点:
/// - ラベルは `com.kagayoi.<packId>.update`。packId に紐づけ、テスト用 packId（例 `RemnifoldVelopackTest`）と
///   本番（`RemnifoldApp`）が衝突しない。
/// - `RunAtLoad` だけを立て、`KeepAlive` は付けない（ログインごとに1回走って終わる）。
/// - `AbandonProcessGroup` を立てる。launchd は既定で、ジョブの主プロセスが終わると同じプロセスグループに
///   残った子を終了させる。`update-apply` は自分の終了を待って入れ替える UpdateMac を子として起動するため、
///   これが無いと入れ替えの途中で UpdateMac が止められてしまう。
/// - 呼び出し元に `REMNIFOLD_HOME` があれば（設定・状態の置き場の上書き）、ログイン時にも同じ場所を使うよう
///   `EnvironmentVariables` に引き継ぐ。
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod macos {
    use super::*;
    use std::{io, path::PathBuf};

    /// 本番の置き場。`HOME` を差し替えた隔離検証では、その配下になる。
    pub fn launch_agents_dir() -> PathBuf {
        crate::common::home_dir()
            .join("Library")
            .join("LaunchAgents")
    }

    /// launchd のラベル（逆 DNS 形式）。
    pub fn label(app_id: &str) -> String {
        format!("com.kagayoi.{app_id}.update")
    }

    pub fn plist_path(dir: &Path, app_id: &str) -> PathBuf {
        dir.join(format!("{}.plist", label(app_id)))
    }

    /// plist の文字列要素に入れるための XML エスケープ。
    fn escape(text: &str) -> String {
        text.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
            .replace('"', "&quot;")
    }

    /// 書き込む plist の本文。`remnifold_home` は呼び出し元の `REMNIFOLD_HOME`（無ければ None）。
    pub fn plist_body(app_id: &str, executable: &Path, remnifold_home: Option<&Path>) -> String {
        let environment = remnifold_home
            .map(|home| {
                format!(
                    "\t<key>EnvironmentVariables</key>\n\t<dict>\n\t\t<key>REMNIFOLD_HOME</key>\n\t\t<string>{}</string>\n\t</dict>\n",
                    escape(&home.to_string_lossy())
                )
            })
            .unwrap_or_default();
        format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n<plist version=\"1.0\">\n<dict>\n\t<key>Label</key>\n\t<string>{label}</string>\n\t<key>ProgramArguments</key>\n\t<array>\n\t\t<string>{exe}</string>\n\t\t<string>update-apply</string>\n\t</array>\n\t<key>RunAtLoad</key>\n\t<true/>\n\t<key>AbandonProcessGroup</key>\n\t<true/>\n\t<key>ProcessType</key>\n\t<string>Background</string>\n{environment}</dict>\n</plist>\n",
            label = escape(&label(app_id)),
            exe = escape(&executable.to_string_lossy()),
        )
    }

    /// plist の本文が、この実行ファイルを起動するものか（エスケープ済みのパスの文字列要素を含むか）。
    pub fn points_at(body: &str, executable: &Path) -> bool {
        body.contains(&format!(
            "<string>{}</string>",
            escape(&executable.to_string_lossy())
        ))
    }

    /// ProgramArguments の最初の文字列を取り出す（[`escape`] の逆）。
    pub fn registered(body: &str) -> Option<PathBuf> {
        let (_, arguments) = body.split_once("<key>ProgramArguments</key>")?;
        let array = arguments.trim_start().strip_prefix("<array>")?;
        let value = array.trim_start().strip_prefix("<string>")?;
        let (value, _) = value.split_once("</string>")?;
        let path = value
            .replace("&quot;", "\"")
            .replace("&gt;", ">")
            .replace("&lt;", "<")
            .replace("&amp;", "&");
        (!path.is_empty() && escape(&path) == value).then(|| PathBuf::from(path))
    }

    pub fn owns_file(
        dir: &Path,
        app_id: &str,
        executable: &Path,
        gone: &dyn Fn(&Path) -> bool,
    ) -> bool {
        read_existing(&plist_path(dir, app_id))
            .ok()
            .flatten()
            .is_some_and(|body| owns(&body, executable, points_at, registered, gone))
    }

    pub fn register_in(
        dir: &Path,
        app_id: &str,
        executable: &Path,
        gone: &dyn Fn(&Path) -> bool,
    ) -> io::Result<Registration> {
        let path = plist_path(dir, app_id);
        let home = std::env::var_os("REMNIFOLD_HOME")
            .map(PathBuf::from)
            .filter(|home| home.is_absolute());
        let desired = plist_body(app_id, executable, home.as_deref());
        reconcile(
            read_existing(&path)?.as_deref(),
            &desired,
            |existing| owns(existing, executable, points_at, registered, gone),
            |body| write_file(&path, body),
        )
    }

    pub fn unregister_in(
        dir: &Path,
        app_id: &str,
        executable: &Path,
        gone: &dyn Fn(&Path) -> bool,
    ) -> io::Result<bool> {
        let path = plist_path(dir, app_id);
        remove_own(
            read_existing(&path)?.as_deref(),
            |existing| owns(existing, executable, points_at, registered, gone),
            || std::fs::remove_file(&path),
        )
    }

    #[cfg(target_os = "macos")]
    unsafe extern "C" {
        fn getuid() -> u32;
    }

    /// ログイン中の利用者の GUI ドメインから、このジョブを外す。失敗（未読み込みなど）は無視する。
    #[cfg(target_os = "macos")]
    pub fn bootout(app_id: &str) {
        // SAFETY: getuid は引数を取らず、失敗しない。
        let uid = unsafe { getuid() };
        let _ = std::process::Command::new("/bin/launchctl")
            .arg("bootout")
            .arg(format!("gui/{uid}/{}", label(app_id)))
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn scratch() -> PathBuf {
            let dir =
                std::env::temp_dir().join(format!("remnifold-agents-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&dir).unwrap();
            dir
        }

        #[test]
        fn agent_is_created_updated_and_removed_only_for_the_own_install() {
            let dir = scratch();
            let mine = Path::new("/Users/a b/Apps/Remnifold.app/Contents/MacOS/remnifold");
            let other = Path::new("/Applications/Remnifold.app/Contents/MacOS/remnifold");
            std::fs::write(dir.join("com.example.other.plist"), "other").unwrap();

            assert_eq!(
                register_in(&dir, "TestApp", mine, &|_| false).unwrap(),
                Registration::Created
            );
            assert_eq!(
                register_in(&dir, "TestApp", mine, &|_| false).unwrap(),
                Registration::Unchanged
            );
            let path = plist_path(&dir, "TestApp");
            assert!(path.ends_with("com.kagayoi.TestApp.update.plist"));
            let body = std::fs::read_to_string(&path).unwrap();
            assert!(points_at(&body, mine) && !points_at(&body, other));
            for needed in [
                "<string>update-apply</string>",
                "<key>RunAtLoad</key>",
                "<key>AbandonProcessGroup</key>",
                "<string>com.kagayoi.TestApp.update</string>",
            ] {
                assert!(body.contains(needed), "{needed}");
            }
            assert!(!body.contains("KeepAlive"));
            assert_eq!(
                register_in(&dir, "TestApp", other, &|_| false).unwrap(),
                Registration::ForeignKept
            );
            assert!(!unregister_in(&dir, "TestApp", other, &|_| false).unwrap());
            assert_eq!(std::fs::read_to_string(&path).unwrap(), body);
            std::fs::write(&path, format!("<string>{}</string>", mine.display())).unwrap();
            assert_eq!(
                register_in(&dir, "TestApp", mine, &|_| false).unwrap(),
                Registration::Updated
            );
            assert!(unregister_in(&dir, "TestApp", mine, &|_| false).unwrap());
            assert!(!path.exists());
            assert!(!unregister_in(&dir, "TestApp", mine, &|_| false).unwrap());
            assert_eq!(
                std::fs::read_to_string(dir.join("com.example.other.plist")).unwrap(),
                "other"
            );
        }

        #[test]
        fn special_characters_are_escaped_and_home_is_carried_over() {
            let exe = Path::new("/tmp/a&b<c>/remnifold");
            let body = plist_body("TestApp", exe, Some(Path::new("/tmp/h&ome")));
            assert!(body.contains("<string>/tmp/a&amp;b&lt;c&gt;/remnifold</string>"));
            assert!(body.contains("<key>REMNIFOLD_HOME</key>"));
            assert!(body.contains("<string>/tmp/h&amp;ome</string>"));
            assert!(points_at(&body, exe));
            assert!(!plist_body("TestApp", exe, None).contains("EnvironmentVariables"));
        }

        #[cfg(unix)]
        #[test]
        fn a_linked_plist_is_treated_as_foreign() {
            let dir = scratch();
            let target = dir.join("target.plist");
            std::fs::write(&target, "x").unwrap();
            std::os::unix::fs::symlink(&target, plist_path(&dir, "TestApp")).unwrap();
            let exe = Path::new("/x/remnifold");
            assert_eq!(
                register_in(&dir, "TestApp", exe, &|_| false).unwrap(),
                Registration::ForeignKept
            );
            assert!(!unregister_in(&dir, "TestApp", exe, &|_| false).unwrap());
            assert_eq!(std::fs::read_to_string(&target).unwrap(), "x");
        }
    }
}

#[cfg(windows)]
mod windows {
    use super::*;
    use std::{io, ptr::null_mut};
    use windows_sys::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE, REG_OPTION_NON_VOLATILE, REG_SZ,
        RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegQueryValueExW, RegSetValueExW,
    };

    /// HKCU の Run キー。
    pub const RUN_SUBKEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
    const ERROR_SUCCESS: u32 = 0;
    const ERROR_FILE_NOT_FOUND: u32 = 2;

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn check(status: u32) -> io::Result<()> {
        if status == ERROR_SUCCESS {
            Ok(())
        } else {
            Err(io::Error::from_raw_os_error(status as i32))
        }
    }

    /// 根にするキー。本番は HKCU、テストはファイルに閉じた専用のハイブ（実際の Run キーに触れない）。
    pub struct RegKey {
        handle: HKEY,
        owned: bool,
    }

    impl RegKey {
        pub fn current_user() -> Self {
            Self {
                handle: HKEY_CURRENT_USER,
                owned: false,
            }
        }

        /// ファイルに閉じた専用のハイブを開く（RegLoadAppKeyW。このプロセスだけから見える）。
        #[cfg(test)]
        pub fn load_app_hive(file: &Path) -> io::Result<Self> {
            use windows_sys::Win32::System::Registry::{
                KEY_ALL_ACCESS, REG_PROCESS_APPKEY, RegLoadAppKeyW,
            };
            let path = wide(&file.to_string_lossy());
            let mut handle: HKEY = null_mut();
            // SAFETY: path は NUL 終端、handle は書き込み先の変数。
            check(unsafe {
                RegLoadAppKeyW(
                    path.as_ptr(),
                    &mut handle,
                    KEY_ALL_ACCESS,
                    REG_PROCESS_APPKEY,
                    0,
                )
            })?;
            Ok(Self {
                handle,
                owned: true,
            })
        }

        fn create_subkey(&self, subkey: &str) -> io::Result<Self> {
            let name = wide(subkey);
            let mut handle: HKEY = null_mut();
            // SAFETY: name は NUL 終端、handle は書き込み先の変数。
            check(unsafe {
                RegCreateKeyExW(
                    self.handle,
                    name.as_ptr(),
                    0,
                    std::ptr::null(),
                    REG_OPTION_NON_VOLATILE,
                    KEY_QUERY_VALUE | KEY_SET_VALUE,
                    std::ptr::null(),
                    &mut handle,
                    null_mut(),
                )
            })?;
            Ok(Self {
                handle,
                owned: true,
            })
        }

        /// 文字列の値を読む（無ければ None。文字列型以外の値は空文字として扱い、上書きしない側へ倒す）。
        fn query_string(&self, name: &str) -> io::Result<Option<String>> {
            let name = wide(name);
            let mut kind = 0u32;
            let mut size = 0u32;
            // SAFETY: 大きさだけを問い合わせる（データ領域は null）。
            let status = unsafe {
                RegQueryValueExW(
                    self.handle,
                    name.as_ptr(),
                    std::ptr::null(),
                    &mut kind,
                    null_mut(),
                    &mut size,
                )
            };
            if status == ERROR_FILE_NOT_FOUND {
                return Ok(None);
            }
            check(status)?;
            let mut buffer = vec![0u8; size as usize + 2];
            let mut length = size;
            // SAFETY: buffer は length バイト以上の書き込み可能な領域。
            check(unsafe {
                RegQueryValueExW(
                    self.handle,
                    name.as_ptr(),
                    std::ptr::null(),
                    &mut kind,
                    buffer.as_mut_ptr(),
                    &mut length,
                )
            })?;
            if kind != REG_SZ && kind != 2 {
                return Ok(Some(String::new()));
            }
            let units: Vec<u16> = buffer[..length as usize]
                .chunks_exact(2)
                .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
                .take_while(|unit| *unit != 0)
                .collect();
            Ok(Some(String::from_utf16_lossy(&units)))
        }

        fn set_string(&self, name: &str, value: &str) -> io::Result<()> {
            let name = wide(name);
            let data: Vec<u8> = wide(value)
                .iter()
                .flat_map(|unit| unit.to_le_bytes())
                .collect();
            // SAFETY: data は NUL 終端を含む UTF-16LE のバイト列。
            check(unsafe {
                RegSetValueExW(
                    self.handle,
                    name.as_ptr(),
                    0,
                    REG_SZ,
                    data.as_ptr(),
                    data.len() as u32,
                )
            })
        }

        fn delete_value(&self, name: &str) -> io::Result<()> {
            let name = wide(name);
            // SAFETY: name は NUL 終端。
            let status = unsafe { RegDeleteValueW(self.handle, name.as_ptr()) };
            if status == ERROR_FILE_NOT_FOUND {
                return Ok(());
            }
            check(status)
        }
    }

    impl Drop for RegKey {
        fn drop(&mut self) {
            if self.owned {
                // SAFETY: owned は自分が開いたハンドルだけに立つ。
                unsafe { RegCloseKey(self.handle) };
            }
        }
    }

    pub fn register_in(
        root: &RegKey,
        subkey: &str,
        app_id: &str,
        executable: &Path,
        gone: &dyn Fn(&Path) -> bool,
    ) -> io::Result<Registration> {
        let key = root.create_subkey(subkey)?;
        let name = value_name(app_id);
        let desired = run_command(executable);
        reconcile(
            key.query_string(&name)?.as_deref(),
            &desired,
            |existing| owns(existing, executable, points_at, registered_in_command, gone),
            |value| key.set_string(&name, value),
        )
    }

    pub fn unregister_in(
        root: &RegKey,
        subkey: &str,
        app_id: &str,
        executable: &Path,
        gone: &dyn Fn(&Path) -> bool,
    ) -> io::Result<bool> {
        let key = root.create_subkey(subkey)?;
        let name = value_name(app_id);
        remove_own(
            key.query_string(&name)?.as_deref(),
            |existing| owns(existing, executable, points_at, registered_in_command, gone),
            || key.delete_value(&name),
        )
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn scratch_hive() -> RegKey {
            let dir = std::env::temp_dir().join(format!("remnifold-run-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&dir).unwrap();
            RegKey::load_app_hive(&dir.join("hive.dat")).unwrap()
        }

        #[test]
        fn run_value_is_created_updated_and_removed_only_for_the_own_install() {
            let hive = scratch_hive();
            let mine = Path::new(r"C:\Apps\Remnifold\current\remnifold.exe");
            let other = Path::new(r"D:\Elsewhere\current\remnifold.exe");
            let key = hive.create_subkey(RUN_SUBKEY).unwrap();
            key.set_string("Other", "other.exe").unwrap();

            assert_eq!(
                register_in(&hive, RUN_SUBKEY, "TestApp", mine, &|_| false).unwrap(),
                Registration::Created
            );
            assert_eq!(
                register_in(&hive, RUN_SUBKEY, "TestApp", mine, &|_| false).unwrap(),
                Registration::Unchanged
            );
            assert_eq!(
                register_in(&hive, RUN_SUBKEY, "TestApp", other, &|_| false).unwrap(),
                Registration::ForeignKept
            );
            assert!(!unregister_in(&hive, RUN_SUBKEY, "TestApp", other, &|_| false).unwrap());
            let value = key.query_string("TestApp Update").unwrap().unwrap();
            assert!(points_at(&value, mine) && !points_at(&value, other));
            assert!(value.ends_with("update-apply"));
            key.set_string(
                "TestApp Update",
                &format!("\"{}\" update-apply", mine.display()),
            )
            .unwrap();
            assert_eq!(
                register_in(&hive, RUN_SUBKEY, "TestApp", mine, &|_| false).unwrap(),
                Registration::Updated
            );
            assert!(unregister_in(&hive, RUN_SUBKEY, "TestApp", mine, &|_| false).unwrap());
            assert!(key.query_string("TestApp Update").unwrap().is_none());
            assert_eq!(
                key.query_string("Other").unwrap().as_deref(),
                Some("other.exe")
            );
            assert!(!unregister_in(&hive, RUN_SUBKEY, "TestApp", mine, &|_| false).unwrap());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_entry_form_gives_back_the_path_it_was_written_with() {
        let exe = Path::new(r"/opt/a & <b> \日本語 'c'/remnifold");
        let body = xdg::desktop_body("TestApp", exe, None).unwrap();
        assert_eq!(xdg::registered(&body).as_deref(), Some(exe));
        let body = macos::plist_body("TestApp", exe, None);
        assert_eq!(macos::registered(&body).as_deref(), Some(exe));
        assert_eq!(
            registered_in_command(&run_command(exe)).as_deref(),
            Some(exe)
        );
        for unreadable in ["", "other.exe", "<string>/x</string>"] {
            assert_eq!(xdg::registered(unreadable), None);
            assert_eq!(macos::registered(unreadable), None);
            assert_eq!(registered_in_command(unreadable), None);
        }
    }

    #[test]
    fn an_entry_is_ours_when_it_names_this_file_or_a_vanished_one() {
        let now = Path::new("/new/remnifold");
        let points = |existing: &str, path: &Path| Path::new(existing) == path;
        let registered = |existing: &str| (!existing.is_empty()).then(|| PathBuf::from(existing));
        let ours = |existing: &str, gone: bool| owns(existing, now, points, registered, &|_| gone);
        assert!(ours("/new/remnifold", false));
        assert!(ours("/old/remnifold", true));
        assert!(!ours("/old/remnifold", false));
        assert!(!ours("", true));
        assert!(!vanished(Path::new("remnifold.exe")));
        let file = std::env::temp_dir().join(format!("remnifold-gone-{}", uuid::Uuid::new_v4()));
        assert!(vanished(&file));
        std::fs::write(&file, "x").unwrap();
        assert!(!vanished(&file));
        std::fs::remove_file(&file).unwrap();
    }

    /// 旧版で移動し、状態に以前のパスが残っていない利用者（登録は実体の無い元のパスのまま）。
    #[test]
    fn an_entry_left_at_a_vanished_path_is_taken_over() {
        let dir = std::env::temp_dir().join(format!("remnifold-moved-{}", uuid::Uuid::new_v4()));
        let (old, new) = (dir.join("old.AppImage"), dir.join("new.AppImage"));
        assert_eq!(
            xdg::register_in(&dir, "TestApp", &old, &vanished).unwrap(),
            Registration::Created
        );
        assert_eq!(
            xdg::register_in(&dir, "TestApp", &new, &vanished).unwrap(),
            Registration::Updated
        );
        assert!(xdg::unregister_in(&dir, "TestApp", &new, &vanished).unwrap());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn command_quotes_the_path_and_names_the_subcommand() {
        let exe = Path::new(r"C:\Users\a b\AppData\Local\RemnifoldApp\current\remnifold.exe");
        let command = run_command(exe);
        assert!(command.contains("--headless"));
        assert!(command.ends_with(&format!("\"{}\" update-apply", exe.display())));
        assert!(points_at(&command, exe));
        assert!(!points_at(&command, Path::new(r"C:\Other\remnifold.exe")));
        assert_eq!(value_name("RemnifoldApp"), "RemnifoldApp Update");
    }
}
