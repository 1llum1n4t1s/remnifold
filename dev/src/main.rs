mod ci;
#[cfg(test)]
#[allow(dead_code)]
#[path = "ci_runner.rs"]
mod ci_runner_contract;
mod client_e2e;
mod fake_cli;
mod package;
mod r2;
// native と同じ配布形式の実装を共有する。native 側でだけ使う項目（R2 updater 用の設定解析など）は
// xtask では未使用になるため、このモジュールに限り未使用警告を抑える。
#[allow(dead_code)]
#[path = "../../native/src/release_manifest.rs"]
mod release_manifest;
// native と同じ保存場所の解決を使い、updater fixture の作業ルートがそれと重ならないことを確かめる。
#[allow(dead_code)]
#[path = "../../native/src/paths.rs"]
mod paths;
mod server_tests;
mod source;
mod tools;
mod updater_e2e;

use anyhow::{Result, bail};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    process::Command,
};

fn main() {
    if let Err(error) = run() {
        eprintln!("{error}");
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    if let Some(result) = fake_cli::dispatch() {
        return result;
    }
    let repo = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("workspace root")
        .to_path_buf();
    let mut args = std::env::args().skip(1);
    let command = args.next().unwrap_or_else(|| "help".into());
    if let Some(result) = early_command(&command, &mut args, &repo) {
        return result;
    }
    ensure_known_command(&command)?;
    let options = parse_options(&mut args)?;
    let target = options
        .get("--target")
        .map(String::as_str)
        .unwrap_or(host_target());
    package::executable(target)?;
    anyhow::ensure!(
        package::TARGETS.contains(&target),
        "Unsupported current target"
    );
    let source_mode = source_mode(&options)?;
    let (root, work) = validation_roots(&options, &repo)?;
    prepare_work(&repo, &command, &work)?;
    let binary = options
        .get("--binary")
        .map(PathBuf::from)
        .unwrap_or_else(|| binary_path(&repo, false, None));
    if command == "bootstrap-test" {
        return updater_e2e::bootstrap_tests(
            &repo,
            &work,
            &binary,
            &required_path(&options, "--archive")?,
        );
    }
    let configured = tools::prepare(&root)?;
    Job {
        repo: &repo,
        configured: &configured,
        work: &work,
        options: &options,
        binary: &binary,
        target,
        source_mode,
    }
    .dispatch(&command)
}

const HELP: &str = "cargo xtask <prepare|type-check|native-test|server-test|client-test|updater-test|bootstrap-test|package|verify|check>\n\nOptions: --tool-root <absolute-cache> --work-root <absolute-output>\nPackage: --target <Rust target> --binary <executable> --output <archive>\nSource: --source-mode commit|checkout (package/verify default: commit)\nVerify/update tests: --archive <archive> [--previous-archive <old-native-package>]";
const COMMANDS: [&str; 10] = [
    "prepare",
    "type-check",
    "native-test",
    "server-test",
    "client-test",
    "updater-test",
    "bootstrap-test",
    "package",
    "verify",
    "check",
];
const OPTIONS: [&str; 9] = [
    "--tool-root",
    "--work-root",
    "--target",
    "--binary",
    "--output",
    "--archive",
    "--source-commit",
    "--source-mode",
    "--previous-archive",
];

/// 設定の解決より前に処理するコマンド（公開・CI の検査・ヘルプ）。該当しなければ None。
fn early_command(
    command: &str,
    args: &mut impl Iterator<Item = String>,
    repo: &Path,
) -> Option<Result<()>> {
    match command {
        "r2-stage" => Some(r2::stage(&args.collect::<Vec<_>>())),
        "r2-publish" => Some(r2::publish(&args.collect::<Vec<_>>())),
        "r2-smoke" => Some(r2::smoke(&args.collect::<Vec<_>>())),
        "ci-release-branch" => {
            Some(no_arguments(args, command).and_then(|()| ci::release_branch(repo)))
        }
        "ci-release-tag" => Some(no_arguments(args, command).and_then(|()| ci::release_tag(repo))),
        "help" | "--help" | "-h" => {
            println!("{HELP}");
            Some(Ok(()))
        }
        _ => None,
    }
}
fn no_arguments(args: &mut impl Iterator<Item = String>, command: &str) -> Result<()> {
    if args.next().is_some() {
        bail!("{command} does not accept arguments");
    }
    Ok(())
}
fn ensure_known_command(command: &str) -> Result<()> {
    if !COMMANDS.contains(&command) {
        bail!("Unknown command: {command}");
    }
    Ok(())
}
fn parse_options(args: &mut impl Iterator<Item = String>) -> Result<BTreeMap<String, String>> {
    let mut options = BTreeMap::new();
    while let Some(option) = args.next() {
        if !OPTIONS.contains(&option.as_str()) {
            bail!("Unknown option: {option}");
        }
        let value = args
            .next()
            .filter(|value| !value.starts_with("--"))
            .ok_or_else(|| anyhow::anyhow!("{option} needs a value"))?;
        if options.insert(option.clone(), value).is_some() {
            bail!("Duplicate option: {option}");
        }
    }
    Ok(options)
}
fn source_mode(options: &BTreeMap<String, String>) -> Result<&str> {
    let mode = options
        .get("--source-mode")
        .map(String::as_str)
        .unwrap_or("commit");
    if !matches!(mode, "commit" | "checkout") {
        bail!("Source mode must be commit or checkout");
    }
    Ok(mode)
}
/// ツールのキャッシュと検証出力のルートを決め、絶対パスで安全なことを確かめる。
fn validation_roots(options: &BTreeMap<String, String>, repo: &Path) -> Result<(PathBuf, PathBuf)> {
    let root = options
        .get("--tool-root")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("REMNIFOLD_TOOL_ROOT").map(PathBuf::from))
        .unwrap_or_else(|| repo.join(".devtools"));
    let work = options
        .get("--work-root")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("REMNIFOLD_VALIDATION_DIR").map(PathBuf::from))
        .map(Ok)
        .unwrap_or_else(default_work)?;
    if !root.is_absolute() || !work.is_absolute() {
        bail!("Tool and validation roots must be absolute");
    }
    package::safe_path(&root)?;
    package::safe_path(&work)?;
    Ok((root, work))
}
fn prepare_work(repo: &Path, command: &str, work: &Path) -> Result<()> {
    if matches!(command, "check" | "updater-test" | "bootstrap-test") {
        updater_e2e::validate_work_root(repo, work)?;
        updater_e2e::create_private_fixture_dir(work, true)?;
    } else {
        fs::create_dir_all(work)?;
    }
    Ok(())
}

/// ツールの準備後に実行するコマンドが共有する入力。
struct Job<'a> {
    repo: &'a Path,
    configured: &'a tools::Toolchain,
    work: &'a Path,
    options: &'a BTreeMap<String, String>,
    binary: &'a Path,
    target: &'a str,
    source_mode: &'a str,
}
impl Job<'_> {
    fn dispatch(&self, command: &str) -> Result<()> {
        let (repo, configured, work) = (self.repo, self.configured, self.work);
        match command {
            "prepare" => {
                self.print_tools();
                Ok(())
            }
            "type-check" => tools::check_types(configured, repo, work),
            "native-test" => native_tests(repo, configured, work),
            "server-test" => server_tests::run(repo, configured, work),
            "client-test" => self.client_test(),
            "updater-test" => self.updater_test(),
            "package" => self.package(),
            "verify" => self.verify(),
            "check" => self.check(),
            _ => bail!("Unknown command: {command}"),
        }
    }
    fn print_tools(&self) {
        println!("esbuild: {}", self.configured.esbuild.display());
        println!("TypeScript: {}", self.configured.tsc.display());
        println!("workerd: {}", self.configured.workerd.display());
    }
    fn previous_archive(&self) -> Option<PathBuf> {
        self.options.get("--previous-archive").map(PathBuf::from)
    }
    fn client_test(&self) -> Result<()> {
        if !self.options.contains_key("--binary") {
            build_native(self.repo, self.configured, None, false)?;
        }
        client_e2e::run(self.repo, self.configured, self.work, self.binary)
    }
    fn updater_test(&self) -> Result<()> {
        let archive = required_path(self.options, "--archive")?;
        updater_e2e::run(
            self.repo,
            self.configured,
            self.work,
            self.binary,
            &archive,
            self.previous_archive().as_deref(),
        )
    }
    fn package(&self) -> Result<()> {
        let (repo, target) = (self.repo, self.target);
        let commit = source_commit(repo, self.options)?;
        if self.source_mode == "commit" {
            source::verify_checkout(repo, &commit)?;
        }
        let binary = match self.options.get("--binary") {
            Some(path) => PathBuf::from(path),
            None => {
                build_native(repo, self.configured, Some(target), true)?;
                binary_path(repo, true, Some(target))
            }
        };
        let output = self
            .options
            .get("--output")
            .map(PathBuf::from)
            .unwrap_or_else(|| repo.join("dist").join(format!("remnifold-{target}.tar.gz")));
        let archive = package::build(repo, target, &binary, &output, &commit)?;
        verify_source(repo, &archive, &commit, self.source_mode)?;
        println!("{}", archive.display());
        Ok(())
    }
    fn verify(&self) -> Result<()> {
        let archive = required_path(self.options, "--archive")?;
        let commit = source_commit(self.repo, self.options)?;
        package::verify(self.repo, self.target, self.binary, &archive, &commit)?;
        verify_source(self.repo, &archive, &commit, self.source_mode)
    }
    fn check(&self) -> Result<()> {
        let (repo, configured, work, target) = (self.repo, self.configured, self.work, self.target);
        tools::check_types(configured, repo, work)?;
        native_tests(repo, configured, work)?;
        server_tests::run(repo, configured, &work.join("server"))?;
        build_native(repo, configured, None, false)?;
        // `--binary` の指定がなければ build_native が作る既定の実行ファイル（self.binary と同じ解決）。
        let native = self.binary;
        client_e2e::run(repo, configured, &work.join("client"), native)?;
        let output = work
            .join(format!("package-{}", uuid::Uuid::new_v4()))
            .join(format!("remnifold-{target}.tar.gz"));
        let commit = source_commit(repo, self.options)?;
        let archive = package::build(repo, target, native, &output, &commit)?;
        updater_e2e::run(
            repo,
            configured,
            &work.join("updater"),
            native,
            &archive,
            self.previous_archive().as_deref(),
        )?;
        run_command(
            Command::new("git")
                .args(["diff", "--check"])
                .current_dir(repo),
            "diff check",
        )?;
        println!(
            "Local Node-free validation passed; the test archive is verified against this checkout, without release commit verification"
        );
        Ok(())
    }
}

fn verify_source(repo: &Path, archive: &Path, commit: &str, mode: &str) -> Result<()> {
    if mode == "commit" {
        source::verify(repo, archive, commit)?;
        println!("Archive and release commit verified");
    } else {
        println!(
            "Archive verified against this local checkout; release commit identity is unverified"
        );
    }
    Ok(())
}

fn required_path(options: &BTreeMap<String, String>, name: &str) -> Result<PathBuf> {
    options
        .get(name)
        .map(PathBuf::from)
        .ok_or_else(|| anyhow::anyhow!("{name} is required"))
}
fn host_target() -> &'static str {
    if cfg!(all(windows, target_arch = "x86_64")) {
        "x86_64-pc-windows-msvc"
    } else if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        "aarch64-apple-darwin"
    } else if cfg!(all(target_os = "macos", target_arch = "x86_64")) {
        panic!("Intel macOS is not supported")
    } else if cfg!(all(target_os = "linux", target_arch = "aarch64")) {
        "aarch64-unknown-linux-gnu"
    } else {
        "x86_64-unknown-linux-gnu"
    }
}
fn cargo_target_dir(repo: &Path) -> PathBuf {
    let root = std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| repo.join("target"));
    if root.is_absolute() {
        root
    } else {
        repo.join(root)
    }
}
fn binary_path(repo: &Path, release: bool, target: Option<&str>) -> PathBuf {
    let mut root = cargo_target_dir(repo);
    if let Some(target) = target {
        root.push(target);
    }
    root.push(if release { "release" } else { "debug" });
    root.join(if target.unwrap_or(host_target()).contains("windows") {
        "remnifold.exe"
    } else {
        "remnifold"
    })
}
fn run_command(command: &mut Command, stage: &str) -> Result<()> {
    if !command.status()?.success() {
        bail!("{stage} failed");
    }
    Ok(())
}
// `cargo xtask`（cargo run）が xtask へ渡す、パッケージ固有の環境変数。入れ子の cargo がそのまま引き継ぐと、
// ring などの build.rs（rerun-if-env-changed）の指紋が外側と入れ子で交互に変わり、ring から remnifold まで
// 毎回再ビルドされる。CARGO_HOME・CARGO_TARGET_DIR・設定系の CARGO_* は残す。
fn nested_cargo() -> Command {
    let mut command = Command::new(env!("CARGO"));
    for (key, _) in std::env::vars_os() {
        let upper = key.to_string_lossy().to_ascii_uppercase();
        if upper.starts_with("CARGO_PKG_")
            || [
                "CARGO_MANIFEST_DIR",
                "CARGO_MANIFEST_PATH",
                "CARGO_MANIFEST_LINKS",
                "CARGO_CRATE_NAME",
                "CARGO_BIN_NAME",
                "CARGO_PRIMARY_PACKAGE",
            ]
            .contains(&upper.as_str())
        {
            command.env_remove(key);
        }
    }
    command
}
fn build_native(
    repo: &Path,
    tools: &tools::Toolchain,
    target: Option<&str>,
    release: bool,
) -> Result<()> {
    let mut command = nested_cargo();
    command
        .args(["build", "--locked", "--package", "remnifold"])
        .env("REMNIFOLD_ESBUILD", &tools.esbuild)
        .current_dir(repo);
    if release {
        command.arg("--release");
    }
    if let Some(target) = target {
        command.args(["--target", target]);
    }
    run_command(&mut command, "native build")
}
// 検証出力の既定は OS の一時フォルダ。特定のドライブやフォルダ構成を前提にしない。
// Windows は canonicalize すると `\\?\` 付きになり後段のパス検査と相性が悪いため、temp_dir をそのまま使う。
fn default_work() -> Result<PathBuf> {
    let temp = std::env::temp_dir();
    Ok(if cfg!(windows) {
        temp
    } else {
        temp.canonicalize()?
    }
    .join("remnifold-validation"))
}
fn native_tests(repo: &Path, tools: &tools::Toolchain, work: &Path) -> Result<()> {
    let isolated = work.join(format!("n-{}", uuid::Uuid::new_v4().simple()));
    let temporary = isolated.join("t");
    fs::create_dir_all(&temporary)?;
    let mut command = nested_cargo();
    for (key, _) in std::env::vars_os() {
        let upper = key.to_string_lossy().to_ascii_uppercase();
        if ([
            "REMNIFOLD_",
            "KAGAYOI_MEMORY_",
            "SUPERMEMORY_",
            "CLOUDFLARE_MEMORY_",
        ]
        .iter()
        .any(|prefix| upper.starts_with(prefix))
            && upper != "REMNIFOLD_KEEP_TEST_STATE")
            || ["HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "NO_PROXY"].contains(&upper.as_str())
        {
            command.env_remove(key);
        }
    }
    command
        .args(["test", "--locked", "--workspace"])
        .env("REMNIFOLD_ESBUILD", &tools.esbuild)
        .env("REMNIFOLD_VALIDATION_DIR", &isolated)
        .env("CODEX_HOME", isolated.join("codex"))
        // テストが Remnifold 自身の設定フォルダ（OS 標準の場所）へ書かないよう隔離する。
        .env("REMNIFOLD_HOME", isolated.join("remnifold-home"))
        .env("NO_PROXY", "127.0.0.1,localhost,::1")
        .env("TEMP", &temporary)
        .env("TMP", &temporary)
        .env("TMPDIR", &temporary)
        .current_dir(repo);
    run_command(&mut command, "Rust tests")
}
fn source_commit(repo: &Path, options: &BTreeMap<String, String>) -> Result<String> {
    if let Some(commit) = options.get("--source-commit") {
        return Ok(commit.clone());
    }
    let result = Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(repo)
        .output()?;
    if !result.status.success() {
        bail!("Cannot resolve source commit; use --source-commit");
    }
    Ok(String::from_utf8(result.stdout)?.trim().to_string())
}
