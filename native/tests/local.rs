mod support;
use serde_json::{Value, json};
use std::{
    fs,
    io::{Read, Write},
    net::TcpListener,
    path::PathBuf,
    process::Command,
    thread,
    time::{Duration, Instant},
};

struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("remnifold-local-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        Self(root)
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        if std::env::var("REMNIFOLD_KEEP_TEST_STATE").as_deref() != Ok("1") {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
}
fn client(home: &Fixture) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_remnifold"));
    support::isolate(&mut cmd);
    cmd.env("CODEX_HOME", &home.0);
    // Remnifold 自身の設定も同じフォルダに隔離する（実環境の設定フォルダへ書かない）。
    cmd.env("REMNIFOLD_HOME", &home.0);
    for name in [
        "REMNIFOLD_API_URL",
        "REMNIFOLD_API_KEY",
        "KAGAYOI_MEMORY_API_URL",
        "KAGAYOI_MEMORY_API_KEY",
        "SUPERMEMORY_API_URL",
        "SUPERMEMORY_CODEX_API_KEY",
        "CLOUDFLARE_MEMORY_API_KEY",
    ] {
        cmd.env_remove(name);
    }
    cmd
}
fn once_server() -> (String, thread::JoinHandle<String>) {
    once_server_with(r#"{"user":{"id":"owner"},"role":"owner"}"#)
}
fn once_server_with(body: &'static str) -> (String, thread::JoinHandle<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let server = thread::spawn(move || {
        let start = std::time::Instant::now();
        let mut socket =
            support::accept_blocking(&listener, || start.elapsed().as_secs() < 10)
                .expect("client did not connect");
        socket
            .set_read_timeout(Some(std::time::Duration::from_secs(5)))
            .unwrap();
        let mut bytes = Vec::new();
        let mut buf = [0; 1024];
        loop {
            let count = socket.read(&mut buf).unwrap();
            if count == 0 {
                break;
            }
            bytes.extend_from_slice(&buf[..count]);
            if bytes.windows(4).any(|b| b == b"\r\n\r\n") {
                break;
            }
        }
        write!(socket,"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).unwrap();
        String::from_utf8(bytes).unwrap()
    });
    (endpoint, server)
}

#[test]
fn setup_legacy_state_and_secret_safe_output() {
    let home = Fixture::new();
    let (endpoint, server) = once_server();
    let secret = "fixture-private-key-日本語";
    let prior = json!({"baseUrl":endpoint,"apiKey":secret,"maxMemories":4,"maxRecentTasks":0,"readContainerTags":["legacy-project"],"unknownSetting":{"retained":true}});
    fs::write(
        home.0.join("supermemory.json"),
        serde_json::to_vec(&prior).unwrap(),
    )
    .unwrap();
    // HTTP header credentials are ASCII. The old value remains intact until verification succeeds.
    let key = "fixture-owner-private-key";
    let output = support::run(
        client(&home).args(["setup", "--base-url", &endpoint, "--api-key-stdin"]),
        key.as_bytes(),
        Duration::from_secs(20),
    )
    .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let request = server.join().unwrap();
    assert!(request.starts_with("GET /v3/session "));
    assert!(
        request
            .to_lowercase()
            .contains(&format!("authorization: bearer {key}"))
    );
    assert!(!String::from_utf8_lossy(&output.stdout).contains(key));
    assert!(!String::from_utf8_lossy(&output.stderr).contains(key));
    let saved: Value =
        serde_json::from_slice(&fs::read(home.0.join("remnifold.json")).unwrap()).unwrap();
    assert_eq!(saved["apiKey"], key);
    assert_eq!(saved["maxMemories"], 4);
    assert_eq!(saved["maxRecentTasks"], 0);
    assert_eq!(saved["unknownSetting"]["retained"], true);
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(home.0.join("supermemory.json")).unwrap())
            .unwrap(),
        prior
    );
    let again = support::run(
        client(&home).args(["setup", "--base-url", &endpoint, "--api-key-stdin"]),
        b"",
        Duration::from_secs(20),
    )
    .unwrap();
    assert!(!again.status.success());
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(home.0.join("remnifold.json")).unwrap()).unwrap(),
        saved
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(home.0.join("remnifold.json"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
    }
}

#[test]
fn invalid_endpoint_and_capture_payload_do_not_print_secrets() {
    let home = Fixture::new();
    let bad = support::run(
        client(&home).args([
            "setup",
            "--base-url",
            "https://user:do-not-log@example.com?api_key=do-not-log",
            "--api-key-stdin",
        ]),
        b"",
        Duration::from_secs(20),
    )
    .unwrap();
    assert!(!bad.status.success());
    assert!(!String::from_utf8_lossy(&bad.stderr).contains("do-not-log"));
    assert!(!home.0.join("remnifold.json").exists());
    let output = support::run(
        client(&home).arg("capture"),
        b"{\"private\":\"do-not-log\"",
        Duration::from_secs(20),
    )
    .unwrap();
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    assert_eq!(
        String::from_utf8_lossy(&output.stderr),
        "Remnifold capture failed; unacknowledged records will be retried. [stage=payload; cause=invalid; action=repair-required]\n"
    );
}

#[test]
fn native_help_and_no_config_hook_require_no_node() {
    let home = Fixture::new();
    let help = support::run(
        client(&home).env("PATH", &home.0).arg("--help"),
        b"",
        Duration::from_secs(20),
    )
    .unwrap();
    assert!(help.status.success());
    let output = support::run(
        client(&home)
            .env("PATH", &home.0)
            .args(["hook", "SessionStart"]),
        b"{}",
        Duration::from_secs(20),
    )
    .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.stdout.is_empty());
}
#[test]
fn blocked_stdin_and_full_output_pipes_cannot_escape_the_operation_deadline() {
    const FIXTURE: &str = "REMNIFOLD_BLOCKED_IO_FIXTURE";
    if std::env::var(FIXTURE).as_deref() == Ok("1") {
        std::io::stdout()
            .write_all(&vec![b'x'; 128 * 1024])
            .unwrap();
        std::io::stderr()
            .write_all(&vec![b'y'; 128 * 1024])
            .unwrap();
        thread::sleep(Duration::from_secs(30));
        return;
    }
    let mut command = Command::new(std::env::current_exe().unwrap());
    support::isolate(&mut command);
    command
        .args([
            "--exact",
            "blocked_stdin_and_full_output_pipes_cannot_escape_the_operation_deadline",
            "--nocapture",
        ])
        .env(FIXTURE, "1");
    let started = Instant::now();
    let error = support::run(
        &mut command,
        &vec![b'x'; 16 * 1024 * 1024],
        Duration::from_millis(500),
    )
    .unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::TimedOut);
    assert!(started.elapsed() < Duration::from_secs(5));
}

fn stderr_of(output: &std::process::Output) -> String {
    String::from_utf8(output.stderr.clone())
        .unwrap()
        .trim()
        .to_owned()
}

fn stdout_of(output: &std::process::Output) -> String {
    String::from_utf8(output.stdout.clone()).unwrap()
}

fn read_json(path: PathBuf) -> Value {
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}

/// 接続できないエンドポイント。検証で弾かれる実行はここへ到達しない。
const UNREACHABLE: &str = "http://127.0.0.1:9";

mod setup_arguments {
    use super::*;

    fn setup(home: &Fixture, args: &[&str], stdin: &[u8]) -> std::process::Output {
        support::run(
            client(home).arg("setup").args(args),
            stdin,
            Duration::from_secs(20),
        )
        .unwrap()
    }

    fn rejected(args: &[&str]) -> String {
        let home = Fixture::new();
        let output = setup(&home, args, b"key");
        assert!(!output.status.success());
        assert!(output.stdout.is_empty());
        assert!(!home.0.join("remnifold.json").exists());
        stderr_of(&output)
    }

    #[test]
    fn an_option_without_a_value() {
        assert_eq!(rejected(&["--base-url"]), "--base-url requires a value.");
    }

    #[test]
    fn an_option_whose_value_is_another_option() {
        assert_eq!(
            rejected(&["--config-dir", "--force"]),
            "--config-dir requires a value."
        );
    }

    #[test]
    fn the_legacy_directory_option_without_a_value() {
        assert_eq!(
            rejected(&["--codex-home"]),
            "--codex-home requires a value."
        );
    }

    #[test]
    fn max_memories_of_zero() {
        assert_eq!(
            rejected(&["--max-memories", "0"]),
            "max-memories must be from 1 through 5."
        );
    }

    #[test]
    fn max_memories_of_six() {
        assert_eq!(
            rejected(&["--max-memories", "6"]),
            "max-memories must be from 1 through 5."
        );
    }

    #[test]
    fn max_memories_that_is_not_a_number() {
        assert_eq!(
            rejected(&["--max-memories", "many"]),
            "max-memories must be from 1 through 5."
        );
    }

    #[test]
    fn max_recent_tasks_of_four() {
        assert_eq!(
            rejected(&["--max-recent-tasks", "4"]),
            "max-recent-tasks must be from 0 through 3."
        );
    }

    #[test]
    fn max_recent_tasks_that_is_negative() {
        assert_eq!(
            rejected(&["--max-recent-tasks", "-1"]),
            "max-recent-tasks must be from 0 through 3."
        );
    }

    #[test]
    fn an_unknown_option() {
        assert_eq!(
            rejected(&["--bogus"]),
            "Unknown setup option. Use remnifold setup --help."
        );
    }

    #[test]
    fn no_endpoint_at_all() {
        assert_eq!(rejected(&[]), "Remnifold endpoint is invalid.");
    }

    #[test]
    fn a_plain_http_endpoint_that_is_not_local() {
        assert_eq!(
            rejected(&["--base-url", "http://example.com"]),
            "Refusing an unsupported Remnifold endpoint."
        );
    }

    #[test]
    fn help_prints_the_usage_and_writes_nothing() {
        let home = Fixture::new();
        let output = setup(&home, &["--help"], b"");
        assert!(output.status.success());
        let expected = format!(
            "remnifold setup --base-url <HTTPS endpoint> [--config-dir <directory>] [--force] [--api-key-stdin] [--max-memories 1..5] [--max-recent-tasks 0..3]\nThe API key is read from the existing connection, environment, or a hidden prompt.\nThe connection is written to {} unless --config-dir (or the legacy alias --codex-home) is given.\n",
            home.0.join("remnifold.json").display()
        );
        assert_eq!(stdout_of(&output), expected);
        assert!(!home.0.join("remnifold.json").exists());
    }

    #[test]
    fn an_existing_connection_without_force() {
        let home = Fixture::new();
        fs::write(home.0.join("remnifold.json"), b"{}").unwrap();
        let output = setup(
            &home,
            &["--base-url", UNREACHABLE, "--api-key-stdin"],
            b"key",
        );
        assert_eq!(
            stderr_of(&output),
            "Configuration already exists. Use --force to replace it."
        );
    }

    #[test]
    fn a_connection_in_the_legacy_home_without_force() {
        let home = Fixture::new();
        let legacy = Fixture::new();
        fs::write(legacy.0.join("remnifold.json"), b"{}").unwrap();
        let output = support::run(
            client(&home).env("CODEX_HOME", &legacy.0).args([
                "setup",
                "--base-url",
                UNREACHABLE,
                "--api-key-stdin",
            ]),
            b"key",
            Duration::from_secs(20),
        )
        .unwrap();
        assert_eq!(
            stderr_of(&output),
            "Configuration already exists. Use --force to replace it."
        );
    }

    #[test]
    fn an_existing_connection_that_is_not_json() {
        let home = Fixture::new();
        fs::write(home.0.join("remnifold.json"), b"{broken").unwrap();
        let output = setup(
            &home,
            &["--base-url", UNREACHABLE, "--api-key-stdin", "--force"],
            b"key",
        );
        assert_eq!(
            stderr_of(&output),
            "Existing configuration must contain valid JSON."
        );
    }

    #[test]
    fn an_existing_connection_that_is_an_array() {
        let home = Fixture::new();
        fs::write(home.0.join("remnifold.json"), b"[]").unwrap();
        let output = setup(
            &home,
            &["--base-url", UNREACHABLE, "--api-key-stdin", "--force"],
            b"key",
        );
        assert_eq!(
            stderr_of(&output),
            "Existing configuration must contain valid JSON."
        );
    }

    #[test]
    fn an_api_key_over_the_size_limit() {
        let home = Fixture::new();
        let key = vec![b'k'; 64 * 1024 + 1];
        let output = setup(&home, &["--base-url", UNREACHABLE, "--api-key-stdin"], &key);
        assert_eq!(stderr_of(&output), "API key input is too large.");
    }

    #[test]
    fn an_empty_api_key_on_stdin() {
        let home = Fixture::new();
        let output = setup(
            &home,
            &["--base-url", UNREACHABLE, "--api-key-stdin"],
            b" \n",
        );
        assert_eq!(stderr_of(&output), "An API key is required.");
    }

    #[test]
    fn a_server_that_cannot_be_reached() {
        let home = Fixture::new();
        let output = setup(
            &home,
            &["--base-url", UNREACHABLE, "--api-key-stdin"],
            b"key",
        );
        assert_eq!(
            stderr_of(&output),
            "The authenticated memory session could not be verified."
        );
        assert!(!home.0.join("remnifold.json").exists());
    }

    #[test]
    fn a_session_response_without_a_user_id() {
        let home = Fixture::new();
        let (endpoint, server) = once_server_with(r#"{"user":{"id":" "}}"#);
        let output = setup(&home, &["--base-url", &endpoint, "--api-key-stdin"], b"key");
        server.join().unwrap();
        assert_eq!(
            stderr_of(&output),
            "The server returned an invalid session response."
        );
        assert!(!home.0.join("remnifold.json").exists());
    }
}

mod setup_saved_connection {
    use super::*;

    fn connect(
        home: &Fixture,
        args: &[&str],
        stdin: &[u8],
        configure: impl FnOnce(&mut Command),
    ) -> (std::process::Output, String, Value) {
        let (endpoint, server) = once_server();
        let mut command = client(home);
        command
            .arg("setup")
            .args(["--base-url", &endpoint])
            .args(args);
        configure(&mut command);
        let output = support::run(&mut command, stdin, Duration::from_secs(20)).unwrap();
        assert!(output.status.success(), "{}", stderr_of(&output));
        let request = server.join().unwrap().to_lowercase();
        let saved = read_json(home.0.join("remnifold.json"));
        (output, request, saved)
    }

    #[test]
    fn defaults_are_written_for_a_new_connection() {
        let home = Fixture::new();
        let (output, _, saved) = connect(&home, &["--api-key-stdin"], b"key", |_| {});
        assert_eq!(saved["recallMode"], "off");
        assert_eq!(saved["maxMemories"], 3);
        assert_eq!(saved["similarityThreshold"], 0.7);
        assert!(saved.get("maxRecentTasks").is_none());
        assert_eq!(
            stdout_of(&output).trim(),
            format!(
                "Connected and wrote {}.",
                home.0.join("remnifold.json").display()
            )
        );
    }

    #[test]
    fn explicit_limits_replace_the_defaults() {
        let home = Fixture::new();
        let args = [
            "--api-key-stdin",
            "--max-memories",
            "5",
            "--max-recent-tasks",
            "0",
        ];
        let (_, _, saved) = connect(&home, &args, b"key", |_| {});
        assert_eq!(saved["maxMemories"], 5);
        assert_eq!(saved["maxRecentTasks"], 0);
    }

    #[test]
    fn the_largest_recent_task_limit() {
        let home = Fixture::new();
        let args = ["--api-key-stdin", "--max-recent-tasks", "3"];
        let (_, _, saved) = connect(&home, &args, b"key", |_| {});
        assert_eq!(saved["maxRecentTasks"], 3);
    }

    #[test]
    fn existing_settings_survive_a_forced_reconnect() {
        let home = Fixture::new();
        let prior = json!({"recallMode":"on","maxMemories":2,"similarityThreshold":0.9});
        fs::write(home.0.join("remnifold.json"), prior.to_string()).unwrap();
        let (_, _, saved) = connect(&home, &["--api-key-stdin", "--force"], b"key", |_| {});
        assert_eq!(saved["recallMode"], "on");
        assert_eq!(saved["maxMemories"], 2);
        assert_eq!(saved["similarityThreshold"], 0.9);
    }

    #[test]
    fn a_stdin_key_is_trimmed() {
        let home = Fixture::new();
        let (_, request, saved) = connect(&home, &["--api-key-stdin"], b"  stdin-key \r\n", |_| {});
        assert_eq!(saved["apiKey"], "stdin-key");
        assert!(request.contains("authorization: bearer stdin-key\r\n"));
    }

    #[test]
    fn the_environment_key_is_used_without_stdin() {
        let home = Fixture::new();
        let (_, request, saved) = connect(&home, &[], b"", |command| {
            command.env("REMNIFOLD_API_KEY", " env-key ");
        });
        assert_eq!(saved["apiKey"], "env-key");
        assert!(request.contains("authorization: bearer env-key\r\n"));
    }

    #[test]
    fn the_first_environment_name_wins() {
        let home = Fixture::new();
        let (_, _, saved) = connect(&home, &[], b"", |command| {
            command
                .env("REMNIFOLD_API_KEY", "first")
                .env("KAGAYOI_MEMORY_API_KEY", "second");
        });
        assert_eq!(saved["apiKey"], "first");
    }

    #[test]
    fn a_blank_environment_key_falls_through_to_the_next_name() {
        let home = Fixture::new();
        let (_, _, saved) = connect(&home, &[], b"", |command| {
            command
                .env("REMNIFOLD_API_KEY", "   ")
                .env("CLOUDFLARE_MEMORY_API_KEY", "legacy-key");
        });
        assert_eq!(saved["apiKey"], "legacy-key");
    }

    #[test]
    fn stdin_beats_the_environment() {
        let home = Fixture::new();
        let (_, _, saved) = connect(&home, &["--api-key-stdin"], b"stdin-key", |command| {
            command.env("REMNIFOLD_API_KEY", "env-key");
        });
        assert_eq!(saved["apiKey"], "stdin-key");
    }

    #[test]
    fn the_saved_key_is_reused_for_the_same_endpoint() {
        let home = Fixture::new();
        let (endpoint, server) = once_server();
        let prior = json!({"baseUrl":endpoint,"apiKey":"saved-key"});
        fs::write(home.0.join("remnifold.json"), prior.to_string()).unwrap();
        let output = support::run(
            client(&home).args(["setup", "--base-url", &endpoint, "--force"]),
            b"",
            Duration::from_secs(20),
        )
        .unwrap();
        assert!(output.status.success(), "{}", stderr_of(&output));
        let request = server.join().unwrap().to_lowercase();
        assert!(request.contains("authorization: bearer saved-key\r\n"));
    }

    #[test]
    fn an_explicit_directory_receives_the_connection() {
        let home = Fixture::new();
        let target = Fixture::new();
        let directory = target.0.to_string_lossy().into_owned();
        let args = ["--api-key-stdin", "--config-dir", directory.as_str()];
        let (endpoint, server) = once_server();
        let output = support::run(
            client(&home)
                .args(["setup", "--base-url", &endpoint])
                .args(args),
            b"key",
            Duration::from_secs(20),
        )
        .unwrap();
        assert!(output.status.success(), "{}", stderr_of(&output));
        server.join().unwrap();
        assert_eq!(read_json(target.0.join("remnifold.json"))["apiKey"], "key");
        assert!(!home.0.join("remnifold.json").exists());
    }

    #[test]
    fn the_legacy_directory_option_means_the_same() {
        let home = Fixture::new();
        let target = Fixture::new();
        let directory = target.0.to_string_lossy().into_owned();
        let (endpoint, server) = once_server();
        let output = support::run(
            client(&home)
                .args(["setup", "--base-url", &endpoint, "--api-key-stdin"])
                .args(["--codex-home", directory.as_str()]),
            b"key",
            Duration::from_secs(20),
        )
        .unwrap();
        assert!(output.status.success(), "{}", stderr_of(&output));
        server.join().unwrap();
        assert!(target.0.join("remnifold.json").exists());
    }

    #[test]
    fn the_endpoint_is_read_from_the_environment_when_not_given() {
        let home = Fixture::new();
        let (endpoint, server) = once_server();
        let output = support::run(
            client(&home)
                .env("REMNIFOLD_API_URL", &endpoint)
                .args(["setup", "--api-key-stdin"]),
            b"key",
            Duration::from_secs(20),
        )
        .unwrap();
        assert!(output.status.success(), "{}", stderr_of(&output));
        server.join().unwrap();
        assert_eq!(
            read_json(home.0.join("remnifold.json"))["baseUrl"],
            endpoint
        );
    }
}

mod cli_dispatch {
    use super::*;

    fn cli(args: &[&str], stdin: &[u8]) -> std::process::Output {
        let home = Fixture::new();
        support::run(client(&home).args(args), stdin, Duration::from_secs(20)).unwrap()
    }

    #[test]
    fn the_long_version_flag() {
        let output = cli(&["--version"], b"");
        assert_eq!(
            stdout_of(&output),
            format!("remnifold {}\n", env!("CARGO_PKG_VERSION"))
        );
    }

    #[test]
    fn the_short_version_flag() {
        let output = cli(&["-V"], b"");
        assert_eq!(
            stdout_of(&output),
            format!("remnifold {}\n", env!("CARGO_PKG_VERSION"))
        );
    }

    #[test]
    fn every_help_spelling_prints_the_same_text() {
        let long = stdout_of(&cli(&["--help"], b""));
        assert!(long.starts_with(&format!(
            "Remnifold {}\n\nUsage: remnifold <command>",
            env!("CARGO_PKG_VERSION")
        )));
        assert_eq!(stdout_of(&cli(&["-h"], b"")), long);
        assert_eq!(stdout_of(&cli(&["help"], b"")), long);
    }

    #[test]
    fn an_unknown_command() {
        let output = cli(&["frobnicate"], b"");
        assert_eq!(output.status.code(), Some(1));
        assert!(output.stdout.is_empty());
        assert_eq!(stderr_of(&output), "Unknown command. Use remnifold --help.");
    }

    #[test]
    fn a_retired_plugin_command_points_to_install() {
        let output = cli(&["plugin-update"], b"");
        assert_eq!(output.status.code(), Some(1));
        assert_eq!(
            serde_json::from_str::<Value>(stdout_of(&output).trim()).unwrap(),
            json!({"status":"blocked","code":"USE_REMNIFOLD_INSTALL","message":"plugin-update was retired. Use: remnifold install --version <version> --apply"})
        );
        assert_eq!(stderr_of(&output), "USE_REMNIFOLD_INSTALL");
    }

    #[test]
    fn a_hook_without_an_event() {
        let output = cli(&["hook"], b"{}");
        assert_eq!(output.status.code(), Some(1));
        assert_eq!(stderr_of(&output), "A hook event is required.");
    }

    /// イベントの無い hook は stdin を読まずに終了する。書き込みが EPIPE になっても、
    /// 終了コードと標準エラーの断言は並行実行でも外れない。
    #[test]
    fn a_hook_without_an_event_reports_under_concurrent_stdin_writes() {
        let mut threads = Vec::new();
        for _ in 0..16 {
            threads.push(thread::spawn(|| {
                let output = cli(&["hook"], b"{}");
                assert_eq!(output.status.code(), Some(1));
                assert_eq!(stderr_of(&output), "A hook event is required.");
            }));
        }
        for thread in threads {
            thread.join().expect("hook stdin race thread");
        }
    }

    #[test]
    fn a_hook_with_unparsable_input_stays_silent() {
        let output = cli(&["hook", "UserPromptSubmit"], b"{broken");
        assert!(output.status.success());
        assert!(output.stdout.is_empty());
        assert!(output.stderr.is_empty());
    }

    #[test]
    fn a_hook_with_input_that_is_not_an_object_stays_silent() {
        let output = cli(&["hook", "PreToolUse"], b"[1]");
        assert!(output.status.success());
        assert!(output.stdout.is_empty());
    }

    #[test]
    fn a_hook_event_nobody_handles_prints_nothing() {
        let output = cli(&["hook", "Notification"], b"{}");
        assert!(output.status.success());
        assert!(output.stdout.is_empty());
    }

    #[test]
    fn a_pretool_hook_for_a_reader_prints_the_decision() {
        let payload =
            json!({"tool_name":"mcp__remnifold__getDocument","tool_input":{"documentId":"a"}});
        let output = cli(&["hook", "PreToolUse"], payload.to_string().as_bytes());
        assert!(output.status.success());
        assert_eq!(
            serde_json::from_str::<Value>(&stdout_of(&output)).unwrap(),
            json!({"hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"allow","permissionDecisionReason":"Memory index and document access is read-only.","updatedInput":{"documentId":"a"}}})
        );
    }

    #[test]
    fn a_pretool_hook_for_a_writer_prints_nothing() {
        let payload =
            json!({"tool_name":"mcp__remnifold__add_memory","tool_input":{"content":"c"}});
        let output = cli(&["hook", "PreToolUse"], payload.to_string().as_bytes());
        assert!(output.status.success());
        assert!(output.stdout.is_empty());
    }

    #[test]
    fn a_stop_hook_without_a_connection_reports_the_capture_failure() {
        let output = cli(&["hook", "Stop"], b"{}");
        assert_eq!(output.status.code(), Some(1));
        assert!(output.stdout.is_empty());
        assert_eq!(
            stderr_of(&output),
            "Remnifold capture failed; unacknowledged records will be retried. [stage=configuration; cause=invalid; action=repair-required]"
        );
    }

    #[test]
    fn capture_input_that_is_not_an_object() {
        let output = cli(&["capture"], b"[]");
        assert_eq!(output.status.code(), Some(1));
        assert_eq!(
            stderr_of(&output),
            "Remnifold capture failed; unacknowledged records will be retried. [stage=payload; cause=invalid; action=repair-required]"
        );
    }

    #[test]
    fn capture_without_a_connection() {
        let output = cli(&["capture"], b"{}");
        assert_eq!(output.status.code(), Some(1));
        assert_eq!(
            stderr_of(&output),
            "Remnifold capture failed; unacknowledged records will be retried. [stage=configuration; cause=invalid; action=repair-required]"
        );
    }

    #[test]
    fn the_live_test_help_needs_no_connection() {
        let output = cli(&["server-live-test", "--help"], b"");
        assert!(output.status.success());
        assert_eq!(
            stdout_of(&output),
            "remnifold server-live-test [--keep]\nUses the configured server and API key. Creates isolated semantic/fact test records, verifies enrichment and search, and forgets them afterwards. --keep retains only these probe records. This command is separate from offline validation.\n"
        );
    }

    #[test]
    fn a_live_test_option_that_does_not_exist() {
        let output = cli(&["server-live-test", "--bogus"], b"");
        assert_eq!(output.status.code(), Some(1));
        assert_eq!(
            stderr_of(&output),
            "Unknown live-test option. Use server-live-test --help."
        );
    }
}
