mod support;
use std::{
    io::Write,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

/// 実環境の接続設定を読まないよう、設定フォルダーを空の一時フォルダーへ隔離して実行する。
/// 入力の検証を通ると、接続設定が無いので「接続を利用できない」で止まる（ネットワークへは出ない）。
fn invoke_isolated(args: &[&str], input: &[u8]) -> std::process::Output {
    let home = std::env::temp_dir().join(format!(
        "remnifold-organization-{}",
        uuid::Uuid::new_v4()
    ));
    std::fs::create_dir_all(&home).unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_remnifold"));
    support::isolate(&mut command);
    command
        .arg("memory-organize")
        .args(args)
        .env("CODEX_HOME", &home)
        .env("REMNIFOLD_HOME", &home);
    let output = support::run(&mut command, input, Duration::from_secs(20)).unwrap();
    if std::env::var("REMNIFOLD_KEEP_TEST_STATE").as_deref() != Ok("1") {
        let _ = std::fs::remove_dir_all(&home);
    }
    output
}

fn stderr_of(output: &std::process::Output) -> String {
    String::from_utf8(output.stderr.clone())
        .unwrap()
        .trim()
        .to_owned()
}

const UNAVAILABLE: &str = "Memory organization connection is unavailable.";

fn invoke(args: &[&str], input: &[u8]) -> std::process::Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_remnifold"))
        .arg("memory-organize")
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    // Private mode may close the pipe immediately, before any input is consumed.
    let _ = stdin.write_all(input);
    drop(stdin);
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if child.try_wait().unwrap().is_some() {
            return child.wait_with_output().unwrap();
        }
        if Instant::now() >= deadline {
            child.kill().unwrap();
            child.wait().unwrap();
            panic!("organization stdin subprocess did not terminate");
        }
        thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn private_stdin_rejects_redirected_input_before_readiness() {
    for action in ["commit", "lookup"] {
        let result = invoke(
            &[action, "--line", "--private-stdin"],
            b"{private-secret}\n",
        );
        assert!(!result.status.success());
        assert!(result.stdout.is_empty());
        assert_eq!(
            String::from_utf8(result.stderr).unwrap().trim(),
            "Organization private stdin requires a Windows console."
        );
    }
}

#[test]
fn existing_line_and_eof_input_keep_redacted_errors() {
    for args in [vec!["commit"], vec!["lookup", "--line"]] {
        let result = invoke(&args, "{非公開🌸private-secret}\n".as_bytes());
        assert!(!result.status.success());
        assert!(result.stdout.is_empty());
        assert_eq!(
            String::from_utf8(result.stderr).unwrap().trim(),
            "Organization stdin must contain one JSON object."
        );
    }
    let result = invoke(&["commit", "--line"], b"{}");
    assert!(!result.status.success());
    assert!(result.stdout.is_empty());
    assert_eq!(
        String::from_utf8(result.stderr).unwrap().trim(),
        "Organization line input must end with a newline."
    );
}

mod stdin_input {
    use super::*;

    #[test]
    fn an_object_until_end_of_input_reaches_the_connection_step() {
        let result = invoke_isolated(&["commit"], "{\"content\":\"日本語🌸\"}".as_bytes());
        assert!(!result.status.success());
        assert!(result.stdout.is_empty());
        assert_eq!(stderr_of(&result), UNAVAILABLE);
    }

    #[test]
    fn a_line_reaches_the_connection_step_without_waiting_for_end_of_input() {
        let result = invoke_isolated(&["lookup", "--line"], b"{}\n");
        assert_eq!(stderr_of(&result), UNAVAILABLE);
    }

    #[test]
    fn only_the_first_line_is_read_in_line_mode() {
        let result = invoke_isolated(&["commit", "--line"], b"{}\n{not json");
        assert_eq!(stderr_of(&result), UNAVAILABLE);
    }

    #[test]
    fn empty_input() {
        let result = invoke_isolated(&["commit"], b"");
        assert_eq!(
            stderr_of(&result),
            "Organization stdin must contain one JSON object."
        );
    }

    #[test]
    fn empty_input_in_line_mode() {
        let result = invoke_isolated(&["lookup", "--line"], b"");
        assert_eq!(
            stderr_of(&result),
            "Organization line input must end with a newline."
        );
    }

    #[test]
    fn input_one_byte_over_the_limit() {
        let mut input = vec![b' '; 128_001];
        input[0] = b'{';
        let result = invoke_isolated(&["commit"], &input);
        assert_eq!(stderr_of(&result), "Organization input is too large.");
    }

    #[test]
    fn a_json_array_is_not_an_object() {
        let result = invoke_isolated(&["lookup"], b"[]");
        assert_eq!(
            stderr_of(&result),
            "Organization stdin must contain one JSON object."
        );
    }

    #[test]
    fn an_object_that_fills_the_limit_exactly() {
        let mut input = br#"{"content":""#.to_vec();
        input.resize(128_000 - 2, b'x');
        input.extend_from_slice(b"\"}");
        assert_eq!(input.len(), 128_000);
        let result = invoke_isolated(&["commit"], &input);
        assert_eq!(stderr_of(&result), UNAVAILABLE);
    }
}
