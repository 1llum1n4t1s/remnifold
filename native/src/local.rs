//! 接続の設定と診断。Cloudflareリソースの作成はサーバー側のセットアップに任せる。
use crate::{
    common::{self, Config, text},
    search,
};
use anyhow::{Result, bail};
use serde_json::{Value, json};
use std::{
    fs,
    io::{self, Read},
    path::PathBuf,
};

/// `setup` の引数。`--help` は他の引数より先に出会った位置で打ち切る。
#[derive(Debug, PartialEq)]
enum SetupInvocation {
    Help,
    Run(SetupOptions),
}

#[derive(Debug, Default, PartialEq)]
struct SetupOptions {
    base_url: String,
    /// `--config-dir`（旧名 `--codex-home`）で明示した書込み先。無ければ既定のフォルダ。
    config_dir: Option<PathBuf>,
    force: bool,
    stdin_key: bool,
    max_memories: Option<u64>,
    max_recent: Option<u64>,
}

fn parse_setup_args(args: &[String]) -> Result<SetupInvocation> {
    let mut options = SetupOptions::default();
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--force" => options.force = true,
            "--api-key-stdin" => options.stdin_key = true,
            "--base-url" | "--config-dir" | "--codex-home" | "--max-memories"
            | "--max-recent-tasks" => {
                let option = &args[index];
                index += 1;
                let value = args
                    .get(index)
                    .filter(|s| !s.starts_with("--"))
                    .ok_or_else(|| anyhow::anyhow!("{option} requires a value."))?;
                match option.as_str() {
                    "--base-url" => options.base_url = value.clone(),
                    "--config-dir" | "--codex-home" => {
                        options.config_dir = Some(common::absolute_path(&PathBuf::from(value))?);
                    }
                    "--max-memories" => {
                        let n: u64 = value.parse().map_err(|_| {
                            anyhow::anyhow!("max-memories must be from 1 through 5.")
                        })?;
                        if !(1..=5).contains(&n) {
                            bail!("max-memories must be from 1 through 5.");
                        }
                        options.max_memories = Some(n);
                    }
                    _ => {
                        let n: u64 = value.parse().map_err(|_| {
                            anyhow::anyhow!("max-recent-tasks must be from 0 through 3.")
                        })?;
                        if n > 3 {
                            bail!("max-recent-tasks must be from 0 through 3.");
                        }
                        options.max_recent = Some(n);
                    }
                }
            }
            "--help" | "-h" => return Ok(SetupInvocation::Help),
            _ => bail!("{}", crate::locale::tr("setup.unknown_option")),
        }
        index += 1;
    }
    Ok(SetupInvocation::Run(options))
}

/// 使う API キーを選ぶ。`--api-key-stdin` の入力が最優先（空でもそのまま返す）。
/// 次に環境変数（名前の順、空白だけは飛ばす）、同じエンドポイントの保存済みキー。
/// どれも無ければ `None` で、呼び出し側が対話入力を求める。
fn choose_api_key(
    stdin: Option<&str>,
    environment: impl Fn(&str) -> Option<String>,
    saved: &Value,
    base_url: &str,
) -> Option<String> {
    if let Some(input) = stdin {
        return Some(input.trim().to_owned());
    }
    for name in [
        "REMNIFOLD_API_KEY",
        "KAGAYOI_MEMORY_API_KEY",
        "SUPERMEMORY_CODEX_API_KEY",
        "CLOUDFLARE_MEMORY_API_KEY",
    ] {
        if let Some(value) = environment(name) {
            if !value.trim().is_empty() {
                return Some(value.trim().to_owned());
            }
        }
    }
    if common::normalize_endpoint(text(&saved["baseUrl"]))
        .ok()
        .as_deref()
        == Some(base_url)
    {
        let key = text(&saved["apiKey"]).trim().to_owned();
        if !key.is_empty() {
            return Some(key);
        }
    }
    None
}

/// 保存する接続設定。既存の設定は残し、無い項目だけ既定値で埋め、明示した上限で置き換える。
fn connection_document(
    mut raw: Value,
    base_url: &str,
    key: &str,
    max_memories: Option<u64>,
    max_recent: Option<u64>,
) -> Value {
    raw["baseUrl"] = json!(base_url);
    raw["apiKey"] = json!(key);
    if raw.get("recallMode").is_none() {
        raw["recallMode"] = json!("off");
    }
    if raw.get("maxMemories").is_none() {
        raw["maxMemories"] = json!(3);
    }
    if raw.get("similarityThreshold").is_none() {
        raw["similarityThreshold"] = json!(0.7);
    }
    if let Some(n) = max_memories {
        raw["maxMemories"] = json!(n);
    }
    if let Some(n) = max_recent {
        raw["maxRecentTasks"] = json!(n);
    }
    raw
}

pub fn setup(args: &[String]) -> Result<()> {
    // 接続設定の書込み先。既定は Remnifold 自身の設定フォルダ（crate::paths）。
    // --config-dir で変更でき、--codex-home は旧版との互換のため同じ意味で受け付ける。
    let roots = crate::paths::Roots::current();
    let options = match parse_setup_args(args)? {
        SetupInvocation::Help => {
            println!(
                "{}",
                crate::locale::tr_with(
                    "setup.help",
                    &[("config_path", &roots.config_file().display().to_string())]
                )
            );
            return Ok(());
        }
        SetupInvocation::Run(options) => options,
    };
    let explicit_dir = options.config_dir.is_some();
    let dir = options
        .config_dir
        .clone()
        .unwrap_or_else(|| roots.config.clone());
    let SetupOptions {
        mut base_url,
        force,
        stdin_key,
        max_memories,
        max_recent,
        ..
    } = options;
    if base_url.is_empty() {
        base_url = std::env::var("REMNIFOLD_API_URL").unwrap_or_default();
    }
    let base_url = common::normalize_endpoint(base_url.trim())?;
    let path = dir.join("remnifold.json");
    // 既存の接続は書込み先、無ければ旧来の Codex home（明示指定が無い場合）から読み、設定値を引き継ぐ。
    // 旧来の Codex home の remnifold.json も既存の接続とみなし、置き換えには --force を求める
    // （旧製品名のファイルだけなら従来どおり --force なしで引き継ぐ）。
    let legacy = common::codex_home();
    let existing = crate::paths::CONFIG_NAMES
        .iter()
        .map(|name| dir.join(name))
        .chain(
            crate::paths::CONFIG_NAMES
                .iter()
                .filter(|_| !explicit_dir)
                .map(|name| legacy.join(name)),
        )
        .find(|file| file.exists());
    let legacy_current = !explicit_dir && legacy.join("remnifold.json").exists();
    if (path.exists() || legacy_current) && !force {
        bail!("Configuration already exists. Use --force to replace it.");
    }
    let mut raw = json!({});
    if let Some(file) = existing {
        raw = serde_json::from_slice::<Value>(
            &fs::read(file)
                .map_err(|_| anyhow::anyhow!("Existing configuration could not be read."))?,
        )
        .ok()
        .filter(Value::is_object)
        .ok_or_else(|| anyhow::anyhow!("Existing configuration must contain valid JSON."))?;
    }
    let stdin_input = if stdin_key {
        let mut input = String::new();
        io::stdin()
            .take(64 * 1024 + 1)
            .read_to_string(&mut input)
            .map_err(|_| anyhow::anyhow!("API key could not be read."))?;
        if input.len() > 64 * 1024 {
            bail!("API key input is too large.");
        }
        Some(input)
    } else {
        None
    };
    let key = match choose_api_key(
        stdin_input.as_deref(),
        |name| std::env::var(name).ok(),
        &raw,
        &base_url,
    ) {
        Some(key) => key,
        None => rpassword::prompt_password("Memory API key: ")
            .map_err(|_| {
                anyhow::anyhow!(
                    "API key could not be read. Use --api-key-stdin for noninteractive setup."
                )
            })?
            .trim()
            .to_owned(),
    };
    if key.is_empty() {
        bail!("An API key is required.");
    }
    let config = Config {
        base_url: base_url.clone(),
        api_key: key.clone(),
        raw: raw.clone(),
        codex_home: legacy,
        roots,
    };
    let session = common::api(&config, "/v3/session", "GET", None, 8_000)
        .map_err(|_| anyhow::anyhow!("The authenticated memory session could not be verified."))?;
    if text(&session["user"]["id"]).trim().is_empty() {
        bail!("The server returned an invalid session response.");
    }
    let raw = connection_document(raw, &base_url, &key, max_memories, max_recent);
    common::atomic_write(&path, &serde_json::to_vec_pretty(&raw)?, true)
        .map_err(|_| anyhow::anyhow!("{}", crate::locale::tr("setup.save_failed")))?;
    println!(
        "{}",
        crate::locale::tr_with("setup.connected", &[("path", &path.display().to_string())])
    );
    Ok(())
}

pub fn status() -> Result<()> {
    let config = common::load_config(None)?;
    let settings = common::read_settings(&config);
    let context = common::get_read_context(&std::env::current_dir()?, &settings)?;
    let connected = common::api(&config, "/v3/session", "GET", None, 8_000).is_ok();
    let discovery = if connected {
        search::discover_search_containers(&config).ok()
    } else {
        None
    };
    use crate::locale::{tr, tr_with};
    println!(
        "{}\n{}\n{}\n{}\n{}",
        tr("status.title"),
        tr_with(
            "status.api",
            &[(
                "state",
                if connected {
                    tr("status.api_connected")
                } else {
                    tr("status.api_unavailable")
                }
            )]
        ),
        tr("status.storage"),
        tr("status.container"),
        tr_with(
            "status.workspace",
            &[("tag", text(&context["containerTag"]))]
        )
    );
    if let Some(discovery) = discovery {
        println!(
            "{}",
            tr_with(
                "status.scope",
                &[
                    (
                        "count",
                        &discovery["tags"].as_array().map_or(0, Vec::len).to_string()
                    ),
                    (
                        "note",
                        if discovery["complete"] == true {
                            ""
                        } else {
                            tr("status.scope_incomplete")
                        }
                    ),
                ]
            )
        );
    } else {
        println!("{}", tr("status.scope_unavailable"));
    }
    println!(
        "{}\n{}\n{}\n{}\n{}",
        tr_with("status.recall", &[("mode", text(&settings["recallMode"]))]),
        tr("status.session_start"),
        tr("status.details"),
        tr("status.codex_memory"),
        tr("status.mcp")
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strings(args: &[&str]) -> Vec<String> {
        args.iter().map(|arg| (*arg).to_owned()).collect()
    }

    mod parse_setup_args {
        use super::*;

        fn rejected(args: &[&str]) -> String {
            parse_setup_args(&strings(args)).unwrap_err().to_string()
        }

        fn run(args: &[&str]) -> SetupOptions {
            match parse_setup_args(&strings(args)).unwrap() {
                SetupInvocation::Run(options) => options,
                SetupInvocation::Help => panic!("expected a run"),
            }
        }

        #[test]
        fn no_arguments() {
            assert_eq!(run(&[]), SetupOptions::default());
        }

        #[test]
        fn every_option_given() {
            let directory = if cfg!(windows) {
                r"C:\config"
            } else {
                "/config"
            };
            assert_eq!(
                run(&[
                    "--base-url",
                    "https://memory.example",
                    "--config-dir",
                    directory,
                    "--force",
                    "--api-key-stdin",
                    "--max-memories",
                    "5",
                    "--max-recent-tasks",
                    "3",
                ]),
                SetupOptions {
                    base_url: "https://memory.example".into(),
                    config_dir: Some(PathBuf::from(directory)),
                    force: true,
                    stdin_key: true,
                    max_memories: Some(5),
                    max_recent: Some(3),
                }
            );
        }

        #[test]
        fn the_legacy_directory_option_means_the_same() {
            let directory = if cfg!(windows) {
                r"C:\config"
            } else {
                "/config"
            };
            assert_eq!(
                run(&["--codex-home", directory]).config_dir,
                Some(PathBuf::from(directory))
            );
        }

        #[test]
        fn the_smallest_limits() {
            let options = run(&["--max-memories", "1", "--max-recent-tasks", "0"]);
            assert_eq!(
                (options.max_memories, options.max_recent),
                (Some(1), Some(0))
            );
        }

        #[test]
        fn help_in_either_spelling() {
            assert_eq!(
                (
                    parse_setup_args(&strings(&["--help"])).unwrap(),
                    parse_setup_args(&strings(&["-h"])).unwrap()
                ),
                (SetupInvocation::Help, SetupInvocation::Help)
            );
        }

        #[test]
        fn help_stops_before_later_arguments_are_read() {
            assert_eq!(
                parse_setup_args(&strings(&["--force", "--help", "--bogus"])).unwrap(),
                SetupInvocation::Help
            );
        }

        #[test]
        fn an_error_before_help_wins() {
            assert_eq!(
                rejected(&["--bogus", "--help"]),
                crate::locale::tr("setup.unknown_option")
            );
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
        fn max_recent_tasks_that_is_not_a_number() {
            assert_eq!(
                rejected(&["--max-recent-tasks", "few"]),
                "max-recent-tasks must be from 0 through 3."
            );
        }

        #[test]
        fn an_unknown_option() {
            assert_eq!(
                rejected(&["--bogus"]),
                crate::locale::tr("setup.unknown_option")
            );
        }
    }

    mod choose_api_key {
        use super::*;

        const URL: &str = "https://memory.example";

        fn none(_: &str) -> Option<String> {
            None
        }

        fn only(name: &'static str, value: &'static str) -> impl Fn(&str) -> Option<String> {
            move |asked| (asked == name).then(|| value.to_owned())
        }

        #[test]
        fn a_stdin_input_is_trimmed() {
            assert_eq!(
                choose_api_key(Some("  stdin-key \r\n"), none, &json!({}), URL),
                Some("stdin-key".to_owned())
            );
        }

        #[test]
        fn an_empty_stdin_input_is_kept_empty_without_falling_through() {
            let saved = json!({"baseUrl": URL, "apiKey": "saved"});
            assert_eq!(
                choose_api_key(Some(" \n"), only("REMNIFOLD_API_KEY", "env"), &saved, URL),
                Some(String::new())
            );
        }

        #[test]
        fn stdin_beats_the_environment() {
            assert_eq!(
                choose_api_key(
                    Some("stdin-key"),
                    only("REMNIFOLD_API_KEY", "env-key"),
                    &json!({}),
                    URL
                ),
                Some("stdin-key".to_owned())
            );
        }

        #[test]
        fn an_environment_key_is_trimmed() {
            assert_eq!(
                choose_api_key(
                    None,
                    only("REMNIFOLD_API_KEY", " env-key "),
                    &json!({}),
                    URL
                ),
                Some("env-key".to_owned())
            );
        }

        #[test]
        fn the_first_environment_name_wins() {
            let both = |name: &str| match name {
                "REMNIFOLD_API_KEY" => Some("first".to_owned()),
                "KAGAYOI_MEMORY_API_KEY" => Some("second".to_owned()),
                _ => None,
            };
            assert_eq!(
                choose_api_key(None, both, &json!({}), URL),
                Some("first".to_owned())
            );
        }

        #[test]
        fn a_blank_environment_key_falls_through_to_the_next_name() {
            let blank_then_legacy = |name: &str| match name {
                "REMNIFOLD_API_KEY" => Some("   ".to_owned()),
                "CLOUDFLARE_MEMORY_API_KEY" => Some("legacy-key".to_owned()),
                _ => None,
            };
            assert_eq!(
                choose_api_key(None, blank_then_legacy, &json!({}), URL),
                Some("legacy-key".to_owned())
            );
        }

        #[test]
        fn the_saved_key_is_reused_for_the_same_endpoint() {
            let saved = json!({"baseUrl": URL, "apiKey": " saved-key "});
            assert_eq!(
                choose_api_key(None, none, &saved, URL),
                Some("saved-key".to_owned())
            );
        }

        #[test]
        fn the_environment_beats_the_saved_key() {
            let saved = json!({"baseUrl": URL, "apiKey": "saved-key"});
            assert_eq!(
                choose_api_key(None, only("REMNIFOLD_API_KEY", "env-key"), &saved, URL),
                Some("env-key".to_owned())
            );
        }

        #[test]
        fn a_saved_key_for_another_endpoint_is_not_reused() {
            let saved = json!({"baseUrl": "https://other.example", "apiKey": "saved-key"});
            assert_eq!(choose_api_key(None, none, &saved, URL), None);
        }

        #[test]
        fn a_saved_blank_key_asks_for_a_prompt() {
            let saved = json!({"baseUrl": URL, "apiKey": "  "});
            assert_eq!(choose_api_key(None, none, &saved, URL), None);
        }

        #[test]
        fn nothing_to_choose_from() {
            assert_eq!(choose_api_key(None, none, &json!({}), URL), None);
        }
    }

    mod connection_document {
        use super::*;

        #[test]
        fn a_new_connection_gets_the_defaults() {
            assert_eq!(
                connection_document(json!({}), "https://memory.example", "key", None, None),
                json!({
                    "baseUrl": "https://memory.example",
                    "apiKey": "key",
                    "recallMode": "off",
                    "maxMemories": 3,
                    "similarityThreshold": 0.7
                })
            );
        }

        #[test]
        fn existing_settings_survive_and_the_connection_is_replaced() {
            let prior = json!({
                "baseUrl": "https://old.example",
                "apiKey": "old",
                "recallMode": "on",
                "maxMemories": 2,
                "similarityThreshold": 0.9,
                "maxRecentTasks": 1,
                "extra": true
            });
            assert_eq!(
                connection_document(prior, "https://memory.example", "key", None, None),
                json!({
                    "baseUrl": "https://memory.example",
                    "apiKey": "key",
                    "recallMode": "on",
                    "maxMemories": 2,
                    "similarityThreshold": 0.9,
                    "maxRecentTasks": 1,
                    "extra": true
                })
            );
        }

        #[test]
        fn explicit_limits_replace_the_defaults() {
            let document =
                connection_document(json!({}), "https://memory.example", "key", Some(5), Some(0));
            assert_eq!(
                (&document["maxMemories"], &document["maxRecentTasks"]),
                (&json!(5), &json!(0))
            );
        }

        #[test]
        fn explicit_limits_replace_existing_settings() {
            let prior = json!({"maxMemories": 2, "maxRecentTasks": 1});
            let document =
                connection_document(prior, "https://memory.example", "key", Some(4), Some(3));
            assert_eq!(
                (&document["maxMemories"], &document["maxRecentTasks"]),
                (&json!(4), &json!(3))
            );
        }
    }
}
