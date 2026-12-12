use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::{collections::HashSet, fs, process::Command, sync::OnceLock, time::Duration};

pub(crate) fn compile_regex(p: &str) -> regex::Regex {
    // JavaScript's word boundary is ASCII, including next to Japanese prose.
    regex::Regex::new(&p.replace(r"\b", r"(?-u:\b)")).expect("constant regex")
}
// 固定式だけを呼出し箇所ごとに共有し、動的な式は保持しない。
macro_rules! re {
    ($pattern:literal) => {{
        static PATTERN: std::sync::LazyLock<regex::Regex> =
            std::sync::LazyLock::new(|| $crate::common::compile_regex($pattern));
        &*PATTERN
    }};
}
pub(crate) use re;

#[derive(Clone)]
pub struct Config {
    pub base_url: String,
    pub api_key: String,
    pub raw: Value,
    /// Codex の会話記録（sessions）と旧来の設定・状態を読む場所。Remnifold の新しい書込み先ではない。
    pub codex_home: PathBuf,
    /// Remnifold 自身の設定・状態の置き場所（crate::paths を参照）。
    pub roots: crate::paths::Roots,
}

pub(crate) fn encode_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    bytes
        .iter()
        .flat_map(|byte| {
            [
                HEX[(byte >> 4) as usize] as char,
                HEX[(byte & 15) as usize] as char,
            ]
        })
        .collect()
}
pub fn sha256(value: impl AsRef<[u8]>) -> String {
    encode_hex(&Sha256::digest(value.as_ref()))
}
pub fn text(value: &Value) -> &str {
    value.as_str().unwrap_or("")
}
pub fn truncate_utf16(value: &str, limit: usize) -> String {
    let mut length = 0;
    value
        .chars()
        .take_while(|c| {
            length += c.len_utf16();
            length <= limit
        })
        .collect()
}
pub fn codex_home() -> PathBuf {
    std::env::var_os("CODEX_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home_dir().join(".codex"))
}
pub fn home_dir() -> PathBuf {
    std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
        .map(PathBuf::from)
        .unwrap_or_default()
}

use crate::paths::CONFIG_NAMES;
fn env_first(names: &[&str]) -> String {
    names
        .iter()
        .find_map(|name| std::env::var(name).ok().filter(|v| !v.trim().is_empty()))
        .unwrap_or_default()
        .trim()
        .to_owned()
}

pub fn normalize_endpoint(value: &str) -> Result<String> {
    let endpoint =
        url::Url::parse(value).map_err(|_| anyhow::anyhow!("Remnifold endpoint is invalid."))?;
    let host = endpoint
        .host_str()
        .unwrap_or("")
        .trim_matches(['[', ']'])
        .to_lowercase();
    let local = host == "localhost"
        || host.parse::<std::net::IpAddr>().is_ok_and(|ip| match ip {
            std::net::IpAddr::V4(ip) => ip.is_loopback(),
            std::net::IpAddr::V6(ip) => {
                ip.is_loopback() || ip.to_ipv4_mapped().is_some_and(|ip| ip.is_loopback())
            }
        });
    if host.is_empty()
        || !(endpoint.scheme() == "https" || (local && endpoint.scheme() == "http"))
        || !endpoint.username().is_empty()
        || endpoint.password().is_some()
        || endpoint.query().is_some()
        || endpoint.fragment().is_some()
        || host == "supermemory.ai"
        || host.ends_with(".supermemory.ai")
    {
        bail!("Refusing an unsupported Remnifold endpoint.");
    }
    Ok(endpoint.to_string().trim_end_matches('/').to_owned())
}

// 接続設定を読む。`home` は旧来の Codex home（--codex-home の明示指定）で、
// 新しい場所に設定が無いときの移行元と、Codex の会話記録の場所として使う。
pub fn load_config(home: Option<&Path>) -> Result<Config> {
    let home = home.map(Path::to_path_buf).unwrap_or_else(codex_home);
    let roots = crate::paths::Roots::current();
    let env_url = env_first(&[
        "REMNIFOLD_API_URL",
        "KAGAYOI_MEMORY_API_URL",
        "SUPERMEMORY_API_URL",
    ]);
    let env_key = env_first(&[
        "REMNIFOLD_API_KEY",
        "KAGAYOI_MEMORY_API_KEY",
        "SUPERMEMORY_CODEX_API_KEY",
        "CLOUDFLARE_MEMORY_API_KEY",
    ]);
    load_config_with(home, roots, &codex_home(), env_url, env_key)
}

// 環境（既定の Codex home・環境変数の接続値）を呼び出し側が決める形の load_config。
fn load_config_with(
    home: PathBuf,
    roots: crate::paths::Roots,
    default_codex_home: &Path,
    env_url: String,
    env_key: String,
) -> Result<Config> {
    let mut raw = json!({});
    // 移行元は既定の Codex home だけにする（--codex-home で明示した会話記録の場所からは移さない）。
    // 新旧どちらにも無い場合だけ、明示した場所の旧設定を（コピーせずに）読む。
    let explicit = || {
        CONFIG_NAMES
            .iter()
            .map(|name| home.join(name))
            .find(|path| path.exists())
    };
    if let Some(path) = crate::paths::config_file(&roots, default_codex_home)?.or_else(explicit) {
        match fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
            .filter(Value::is_object)
        {
            Some(value) => raw = value,
            None if !env_url.is_empty() && !env_key.is_empty() => (),
            None => {
                bail!("Remnifold configuration must contain valid JSON. Values are never printed.")
            }
        }
    }
    let base_url = if env_url.is_empty() {
        text(&raw["baseUrl"]).trim().to_owned()
    } else {
        env_url
    };
    let api_key = if env_key.is_empty() {
        text(&raw["apiKey"]).trim().to_owned()
    } else {
        env_key
    };
    if base_url.is_empty() || api_key.is_empty() {
        bail!(
            "Remnifold configuration requires baseUrl and apiKey (file values may be overridden by REMNIFOLD_API_URL and REMNIFOLD_API_KEY). Values are never printed."
        );
    }
    let base_url = normalize_endpoint(&base_url)?;
    raw["baseUrl"] = json!(base_url);
    raw["apiKey"] = json!(api_key);
    Ok(Config {
        base_url,
        api_key,
        raw,
        codex_home: home,
        roots,
    })
}

pub fn read_settings(config: &Config) -> Value {
    // 接続ファイルが壊れ環境変数で接続できる場合も、設定は旧ファイルから回復する。
    // 新しい場所を先に、旧来の Codex home を後に見る。
    let raw = CONFIG_NAMES
        .iter()
        .flat_map(|name| [config.roots.config.join(name), config.codex_home.join(name)])
        .find_map(|path| {
            fs::read(path)
                .ok()
                .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
                .filter(Value::is_object)
        })
        .unwrap_or_else(|| config.raw.clone());
    fn number(v: &Value, default: f64) -> f64 {
        let n = v
            .as_f64()
            .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
            .unwrap_or(default);
        if !n.is_finite() || n == 0.0 {
            default
        } else {
            n
        }
    }
    let memories = number(&raw["maxMemories"], 3.0).clamp(1.0, 5.0);
    let memories = if memories.fract() == 0.0 {
        json!(memories as u64)
    } else {
        json!(memories)
    };
    json!({
        "codexHome": config.codex_home.to_string_lossy(),
        "configHome": config.roots.config.to_string_lossy(),
        "recallMode": raw.get("recallMode").filter(|v| !v.is_null() && *v != "" && *v != false).cloned().unwrap_or(json!("off")),
        "mcpRegistration": raw.get("mcpRegistration").cloned().unwrap_or(Value::Null),
        "maxMemories": memories,
        "maxRecentTasks": raw["maxRecentTasks"].as_f64().filter(|n| n.is_finite() && n.fract()==0.0).map(|n| n.clamp(0.0,3.0) as i64).unwrap_or(2),
        "recallScope": if raw["recallScope"] == "all" { "all" } else { "session" },
        "minimumSimilarity": number(&raw["similarityThreshold"], 0.70).clamp(0.65,0.95),
        "projectContainerTag": raw["projectContainerTag"], "userContainerTag": raw["userContainerTag"],
        "readContainerTags": raw.get("readContainerTags").filter(|v| v.is_array()).cloned().unwrap_or(json!([])),
        "sharedContainerTags": raw.get("sharedContainerTags").filter(|v| v.is_array()).cloned().unwrap_or(json!([]))
    })
}

pub fn git(args: &[&str], cwd: &Path) -> String {
    Command::new("git")
        .args(args)
        .current_dir(cwd)
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
        .unwrap_or_default()
}

pub fn absolute_path(path: &Path) -> Result<PathBuf> {
    let full = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()?.join(path)
    };
    let mut normalized = PathBuf::new();
    for part in full.components() {
        match part {
            std::path::Component::CurDir => (),
            std::path::Component::ParentDir => {
                normalized.pop();
            }
            _ => normalized.push(part),
        }
    }
    Ok(normalized)
}

// `C:\repo`・`C:/repo` は scp 形式ではなくローカルのドライブパス。
fn is_windows_drive_path(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    bytes.len() >= 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' && matches!(bytes[2], b'\\' | b'/')
}

fn normalize_remote(raw: &str) -> String {
    normalize_remote_with(raw, cfg!(windows))
}

// ドライブパスの判定を入れる前の正規化（`C:\Repo` を `c/\repo` にしていた）。旧 containerTag の復元だけに使う。
fn normalize_remote_with(raw: &str, drive_paths_are_local: bool) -> String {
    let raw = raw.trim();
    if raw.is_empty() {
        return String::new();
    }
    let mut normalized = if raw.contains("://") {
        url::Url::parse(raw)
            .map(|u| {
                format!(
                    "{}{}/{}",
                    u.host_str().unwrap_or("").to_lowercase(),
                    u.port().map(|p| format!(":{p}")).unwrap_or_default(),
                    u.path().trim_start_matches('/')
                )
            })
            .unwrap_or_else(|_| raw.to_owned())
    } else if let Some((host, path)) = raw
        .split_once(':')
        .filter(|_| !(drive_paths_are_local && is_windows_drive_path(raw)))
    {
        format!(
            "{}/{}",
            host.rsplit('@').next().unwrap_or(host).to_lowercase(),
            path
        )
    } else {
        format!(
            "file:{}",
            absolute_path(Path::new(raw)).unwrap_or_default().display()
        )
    };
    normalized.truncate(normalized.find(['?', '#']).unwrap_or(normalized.len()));
    normalized = normalized.trim_end_matches('/').to_owned();
    if normalized.to_lowercase().ends_with(".git") {
        normalized.truncate(normalized.len() - 4);
    }
    while normalized.contains("//") {
        normalized = normalized.replace("//", "/");
    }
    normalized.to_lowercase()
}

// 作業ディレクトリが属するリポジトリの最上位。Git 管理外なら作業ディレクトリ自身の絶対パス。
fn project_root(cwd: &Path) -> Result<PathBuf> {
    let git_root = git(&["rev-parse", "--show-toplevel"], cwd);
    Ok(if git_root.is_empty() {
        absolute_path(cwd)?
    } else {
        PathBuf::from(git_root)
    })
}

pub fn get_project_context(cwd: &Path) -> Result<Value> {
    Ok(project_context_at(&project_root(cwd)?))
}

// 解決済みの最上位からプロジェクト名と containerTag を求める。
// 読み取り文脈でも同じ最上位を使うため、git の子プロセスを重ねて起動しないよう分けている。
fn project_context_at(root: &Path) -> Value {
    let remote = normalize_remote(&git(&["remote", "get-url", "origin"], root));
    project_context_for(root, remote)
}

// origin がドライブパス（`C:\Repo`）のリポジトリが、ドライブパスの判定を入れる前に使っていた containerTag。
// 識別が変わり過去の記憶を想起できなくなるのを避けるため、読み取りのタグにだけ加える。
// 判定の対象外（Windows 以外、ドライブパス以外、識別が変わらない）なら None。
fn legacy_container_tag(root: &Path, raw_origin: &str) -> Option<String> {
    let raw = raw_origin.trim();
    if !cfg!(windows) || !is_windows_drive_path(raw) {
        return None;
    }
    let legacy = project_context_for(root, normalize_remote_with(raw, false));
    legacy["containerTag"].as_str().map(str::to_owned)
}

// `remote` は normalize_remote 済みの origin（無ければ空）。git を起動しない判断だけの部分。
fn project_context_for(root: &Path, remote: String) -> Value {
    let name_source = if remote.is_empty() {
        root.to_string_lossy().into_owned()
    } else {
        remote.clone()
    };
    let basename = name_source.rsplit(['/', '\\']).next().unwrap_or("unknown");
    let without_suffix = if basename.to_lowercase().ends_with(".git") {
        &basename[..basename.len() - 4]
    } else {
        basename
    };
    let repo_name = if without_suffix.is_empty() {
        root.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("unknown")
    } else {
        without_suffix
    };
    let project = regex::Regex::new("[^a-z0-9]+")
        .unwrap()
        .replace_all(&repo_name.to_lowercase(), "_")
        .trim_matches('_')
        .chars()
        .take(72)
        .collect::<String>();
    let project = if project.is_empty() {
        "unknown"
    } else {
        &project
    };
    let renamed = matches!(
        remote.as_str(),
        "github.com/1llum1n4t1s/remnifold" | "github.com/1llum1n4t1s/kagayoi-memory"
    );
    let identity = if renamed {
        "github.com/1llum1n4t1s/cloudflare-supermemory".to_owned()
    } else if remote.is_empty() {
        format!("path:{}", root.display())
    } else {
        remote.clone()
    };
    let provenance = if renamed {
        "cloudflare_supermemory"
    } else {
        project
    };
    let display = if remote == "github.com/1llum1n4t1s/remnifold" {
        "kagayoi_memory"
    } else {
        project
    };
    json!({"projectName":display,"containerTag":format!("repo_{provenance}__{}",&sha256(identity)[..16])})
}

pub fn get_read_context(cwd: &Path, settings: &Value) -> Result<Value> {
    let root = project_root(cwd)?;
    let raw_origin = git(&["remote", "get-url", "origin"], &root);
    let mut project = project_context_for(&root, normalize_remote(&raw_origin));
    let legacy_tag = legacy_container_tag(&root, &raw_origin);
    let hash = &sha256(root.to_string_lossy().as_bytes())[..16];
    let mut identity = git(&["config", "user.email"], &root);
    if identity.is_empty() {
        identity = env_first(&["USER", "USERNAME"]);
    }
    if identity.is_empty() {
        identity = env_first(&["HOSTNAME", "COMPUTERNAME"]);
    }
    if identity.is_empty() {
        identity = Command::new("hostname")
            .output()
            .ok()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
            .unwrap_or_default();
    }
    let user_hash = &sha256(identity)[..16];
    let name = text(&project["projectName"]);
    let mut tags = vec![
        text(&project["containerTag"]).to_owned(),
        text(&settings["projectContainerTag"]).to_owned(),
        format!("user_project_{hash}"),
        format!("claudecode_project_{hash}"),
        format!("repo_{name}"),
        format!("codex_project_{hash}"),
        format!("opencode_project_{hash}"),
        format!("cursor_project_{hash}"),
    ];
    tags.extend(legacy_tag);
    tags.extend(
        settings["readContainerTags"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_owned),
    );
    let unique = |values: Vec<String>| {
        let mut seen = HashSet::new();
        values
            .into_iter()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty() && seen.insert(s.clone()))
            .collect::<Vec<_>>()
    };
    let tags = unique(tags);
    let mut shared = vec![
        text(&settings["userContainerTag"]).to_owned(),
        format!("codex_user_{user_hash}"),
        format!("opencode_user_{user_hash}"),
        format!("cursor_user_{user_hash}"),
    ];
    shared.extend(
        settings["sharedContainerTags"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_owned),
    );
    let shared: Vec<_> = unique(shared)
        .into_iter()
        .filter(|tag| !tags.contains(tag))
        .collect();
    let all = tags
        .iter()
        .chain(shared.iter())
        .cloned()
        .collect::<Vec<_>>();
    project["projectTags"] = json!(tags);
    project["sharedTags"] = json!(shared);
    project["readTags"] = json!(all);
    Ok(project)
}

#[derive(Debug)]
pub struct ApiError {
    pub status: Option<u16>,
    pub unsupported_global_search: bool,
    /// 応答の Retry-After（秒指定のみ）をミリ秒にしたもの。想起の再試行間隔の判断にだけ使う。
    pub retry_after_ms: Option<u64>,
}
impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.status {
            Some(status) => write!(f, "Remnifold API request failed (HTTP {status})"),
            None => write!(f, "Remnifold API request failed"),
        }
    }
}
impl std::error::Error for ApiError {}

pub fn api(
    config: &Config,
    path: &str,
    method: &str,
    body: Option<&Value>,
    timeout_ms: u64,
) -> Result<Value> {
    api_with_source(
        config,
        path,
        method,
        body,
        timeout_ms,
        "codex-kagayoi-memory",
    )
}
pub fn api_with_source(
    config: &Config,
    path: &str,
    method: &str,
    body: Option<&Value>,
    timeout_ms: u64,
    source: &str,
) -> Result<Value> {
    api_with_limit(config, path, method, body, timeout_ms, source, None)
}
pub fn api_bounded(config: &Config, path: &str, body: &Value, maximum_bytes: u64) -> Result<Value> {
    api_with_limit(
        config,
        path,
        "POST",
        Some(body),
        30_000,
        "codex-kagayoi-memory",
        Some(maximum_bytes),
    )
}
fn api_with_limit(
    config: &Config,
    path: &str,
    method: &str,
    body: Option<&Value>,
    timeout_ms: u64,
    source: &str,
    maximum_bytes: Option<u64>,
) -> Result<Value> {
    static CLIENT: OnceLock<reqwest::blocking::Client> = OnceLock::new();
    let client = CLIENT.get_or_init(|| {
        reqwest::blocking::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("HTTP client initialization")
    });
    if !path.starts_with('/') {
        bail!("Invalid memory API path.");
    }
    let url = format!("{}{path}", config.base_url);
    let method =
        reqwest::Method::from_bytes(method.as_bytes()).context("Invalid memory API method")?;
    let mut request = client
        .request(method, url)
        .bearer_auth(&config.api_key)
        .header("Content-Type", "application/json")
        .header("x-sm-source", source)
        .timeout(Duration::from_millis(timeout_ms.max(1)));
    if let Some(body) = body {
        request = request.json(body);
    }
    let response = request.send().map_err(|_| ApiError {
        status: None,
        unsupported_global_search: false,
        retry_after_ms: None,
    })?;
    let status = response.status();
    // Retry-After は秒数の形式だけを読む（日付形式や不正値は無視して None）。上限は1時間。
    let retry_after_ms = response
        .headers()
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse::<u64>().ok())
        .map(|s| s.min(3600) * 1000);
    if let Some(maximum) = maximum_bytes {
        use std::io::Read;
        if !status.is_success() {
            return Err(ApiError {
                status: Some(status.as_u16()),
                unsupported_global_search: false,
                retry_after_ms,
            }
            .into());
        }
        let mut bytes = Vec::new();
        response
            .take(maximum + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| anyhow::anyhow!("Memory API response could not be read."))?;
        if bytes.len() as u64 > maximum {
            bail!("Memory API response exceeds the size limit.");
        }
        return serde_json::from_slice(&bytes)
            .map_err(|_| anyhow::anyhow!("Memory API returned invalid JSON."));
    }
    if !status.is_success() {
        let detail = response.json::<Value>().unwrap_or(Value::Null);
        let detail = detail
            .pointer("/error/message")
            .or_else(|| detail.get("error"))
            .or_else(|| detail.get("message"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let unsupported = status.as_u16()==400 && regex::Regex::new("(?i)container.?tag.*required|all.?containers.*(?:unsupported|invalid|unknown)|unsupported.*all.?containers").unwrap().is_match(detail);
        return Err(ApiError {
            status: Some(status.as_u16()),
            unsupported_global_search: unsupported,
            retry_after_ms,
        }
        .into());
    }
    if status.as_u16() == 204 {
        Ok(Value::Null)
    } else {
        response
            .json::<Value>()
            .map_err(|_| anyhow::anyhow!("Memory API returned invalid JSON."))
    }
}

/// 同一ディレクトリの一時ファイルを置き換え、接続・既読JSONの形式を保つ。
pub fn atomic_write(path: &Path, bytes: &[u8], private: bool) -> Result<()> {
    use std::io::Write;
    let parent = path.parent().context("Missing state directory")?;
    fs::create_dir_all(parent)?;
    let temporary = parent.join(format!(
        ".remnifold-{}-{}.tmp",
        std::process::id(),
        uuid::Uuid::new_v4()
    ));
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        if private {
            options.mode(0o600);
        }
    }
    let _ = private;
    let mut output = options.open(&temporary)?;
    output.write_all(bytes)?;
    output.sync_all()?;
    drop(output);
    fs::rename(temporary, path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    macro_rules! endpoint_tests {
        ($($name:ident: $value:expr => $ok:expr;)*) => {$(
            #[test]
            fn $name() {
                assert_eq!(normalize_endpoint($value).is_ok(), $ok);
            }
        )*};
    }
    mod normalize_endpoint {
        use super::*;
        endpoint_tests! {
            localhost_with_a_trailing_slash_is_accepted: "http://localhost:4312/" => true;
            a_loopback_ipv4_address_is_accepted: "http://127.2.3.4:4312" => true;
            a_loopback_ipv6_address_is_accepted: "http://[::1]:4312" => true;
            an_https_host_with_a_path_is_accepted: "https://memory.example/api" => true;
            plain_http_to_a_remote_host_is_rejected: "http://example.com" => false;
            credentials_in_the_url_are_rejected: "https://a:secret@example.com" => false;
            a_query_string_is_rejected: "https://example.com/?key=secret" => false;
            the_supermemory_apex_is_rejected: "https://supermemory.ai" => false;
            a_supermemory_subdomain_is_rejected: "https://x.supermemory.ai" => false;
            a_file_url_is_rejected: "file:///test" => false;
            an_empty_fragment_is_rejected: "https://example.com/#" => false;
        }
    }
    mod truncate_utf16 {
        use super::*;
        #[test]
        fn a_limit_inside_a_surrogate_pair_drops_the_pair() {
            assert_eq!(truncate_utf16("a🦀b", 2), "a");
        }
        #[test]
        fn a_limit_after_a_surrogate_pair_keeps_the_pair() {
            assert_eq!(truncate_utf16("a🦀b", 3), "a🦀");
        }
    }
    mod legacy_remote_identity {
        use super::*;
        #[test]
        fn an_scp_remote_maps_to_the_legacy_identity() {
            assert_eq!(
                normalize_remote("git@github.com:1llum1n4t1s/Remnifold.git"),
                "github.com/1llum1n4t1s/remnifold"
            );
        }
        #[test]
        fn an_https_remote_with_credentials_and_a_query_maps_to_the_legacy_identity() {
            assert_eq!(
                normalize_remote(
                    "https://user:password@GitHub.com/1llum1n4t1s/Remnifold.git?token=hidden"
                ),
                "github.com/1llum1n4t1s/remnifold"
            );
        }
    }
    mod untracked_dot_git_folder {
        use super::*;
        fn context() -> (Value, PathBuf) {
            let parent =
                std::env::temp_dir().join(format!("remnifold-context-{}", uuid::Uuid::new_v4()));
            let folder = parent.join("project.GIT");
            fs::create_dir_all(&folder).unwrap();
            let context = get_project_context(&folder).unwrap();
            fs::remove_dir_all(&parent).unwrap();
            (context, folder)
        }
        #[test]
        fn the_project_name_drops_the_dot_git_suffix() {
            assert_eq!(context().0["projectName"], "project");
        }
        #[test]
        fn the_container_tag_comes_from_the_path() {
            let (context, folder) = context();
            assert_eq!(
                context["containerTag"],
                format!(
                    "repo_project__{}",
                    &sha256(format!("path:{}", folder.display()))[..16]
                )
            );
        }
    }
    mod legacy_settings {
        use super::*;
        fn settings() -> Value {
            let home =
                std::env::temp_dir().join(format!("remnifold-settings-{}", uuid::Uuid::new_v4()));
            fs::create_dir_all(&home).unwrap();
            fs::write(home.join("remnifold.json"), b"unfinished").unwrap();
            fs::write(
                home.join("supermemory.json"),
                br#"{"maxMemories":4.0,"maxRecentTasks":0.0,"recallMode":"off"}"#,
            )
            .unwrap();
            let config = Config {
                base_url: String::new(),
                api_key: String::new(),
                raw: json!({}),
                codex_home: home.clone(),
                roots: crate::paths::Roots {
                    config: home.join("unused-new-root"),
                    state: home.join("unused-new-root"),
                },
            };
            let settings = read_settings(&config);
            fs::remove_dir_all(&home).unwrap();
            settings
        }
        #[test]
        fn an_integral_float_max_memories_becomes_an_integer() {
            assert_eq!(settings()["maxMemories"].as_u64(), Some(4));
        }
        #[test]
        fn a_zero_float_max_recent_tasks_becomes_zero() {
            assert_eq!(settings()["maxRecentTasks"].as_u64(), Some(0));
        }
        #[test]
        fn the_recall_mode_is_kept() {
            assert_eq!(settings()["recallMode"], "off");
        }
    }

    fn message<T>(result: Result<T>) -> String {
        match result {
            Ok(_) => panic!("expected an error"),
            Err(error) => error.to_string(),
        }
    }

    mod ascii_word_boundaries {
        use super::*;
        #[test]
        fn a_boundary_next_to_japanese_prose() {
            assert!(compile_regex(r"\bfoo\b").is_match("日本語foo日本語"));
        }
        #[test]
        fn a_boundary_still_separates_ascii_words() {
            assert!(!compile_regex(r"\bfoo\b").is_match("foobar"));
        }
        #[test]
        fn a_boundary_at_the_ends_of_the_text() {
            assert!(compile_regex(r"\bfoo\b").is_match("foo"));
        }
        #[test]
        fn a_pattern_without_boundaries_is_unchanged() {
            assert!(compile_regex("a+b").is_match("xaab"));
        }
    }

    mod remote_identity {
        use super::*;
        #[test]
        fn an_empty_remote() {
            assert_eq!(normalize_remote(""), "");
        }
        #[test]
        fn a_blank_remote() {
            assert_eq!(normalize_remote(" \t "), "");
        }
        #[test]
        fn a_url_loses_credentials_keeps_the_port_and_lowercases() {
            assert_eq!(
                normalize_remote("https://user:pw@Example.COM:8443/Org/Repo.git"),
                "example.com:8443/org/repo"
            );
        }
        #[test]
        fn a_url_with_a_trailing_slash_and_no_suffix() {
            assert_eq!(
                normalize_remote("https://github.com/Org/Repo/"),
                "github.com/org/repo"
            );
        }
        #[test]
        fn an_ssh_url() {
            assert_eq!(
                normalize_remote("ssh://git@github.com/org/repo.git"),
                "github.com/org/repo"
            );
        }
        #[test]
        fn repeated_slashes_in_a_url_path() {
            assert_eq!(
                normalize_remote("https://github.com//org///repo"),
                "github.com/org/repo"
            );
        }
        #[test]
        fn an_uppercase_git_suffix() {
            assert_eq!(
                normalize_remote("https://h.example/a/B.GIT"),
                "h.example/a/b"
            );
        }
        #[test]
        fn a_scp_style_address_without_a_user() {
            assert_eq!(
                normalize_remote("Host.Example:Org/Repo"),
                "host.example/org/repo"
            );
        }
        #[test]
        fn a_scp_style_address_with_a_query() {
            assert_eq!(
                normalize_remote("git@host.example:org/repo.git?x=1"),
                "host.example/org/repo"
            );
        }
        #[test]
        fn a_scp_style_address_with_a_fragment() {
            assert_eq!(
                normalize_remote("git@host.example:org/repo#main"),
                "host.example/org/repo"
            );
        }
        #[test]
        fn a_relative_local_path_becomes_an_absolute_file_identity() {
            let identity = normalize_remote("sub/Repo.git").replace('\\', "/");
            assert_eq!(
                (
                    identity.starts_with("file:"),
                    identity.ends_with("/sub/repo")
                ),
                (true, true)
            );
        }
        #[cfg(windows)]
        #[test]
        fn a_backslash_drive_path_is_a_local_file_identity() {
            assert!(normalize_remote("C:\\Repo").starts_with("file:"));
        }
        #[cfg(windows)]
        #[test]
        fn a_slash_drive_path_is_a_local_file_identity() {
            assert!(normalize_remote("C:/Repo").starts_with("file:"));
        }
        #[cfg(windows)]
        #[test]
        fn a_lowercase_drive_path_with_a_git_suffix_is_a_local_file_identity() {
            assert!(normalize_remote("d:\\work\\Repo.git").starts_with("file:"));
        }
        #[cfg(not(windows))]
        #[test]
        fn a_drive_like_scp_address_stays_remote_off_windows() {
            assert_eq!(normalize_remote("h:/srv/repo.git"), "h/srv/repo");
        }
        #[cfg(not(windows))]
        #[test]
        fn a_drive_path_stays_remote_off_windows() {
            assert_eq!(normalize_remote("C:\\Repo"), "c/\\repo");
        }
        #[cfg(windows)]
        #[test]
        fn a_backslash_drive_path_keeps_its_drive_on_windows() {
            assert_eq!(normalize_remote("C:\\Repo"), "file:c:\\repo");
        }
        #[cfg(windows)]
        #[test]
        fn a_slash_drive_path_keeps_its_drive_on_windows() {
            assert_eq!(normalize_remote("C:/Repo"), "file:c:\\repo");
        }
        #[test]
        fn a_single_letter_host_scp_address_is_still_remote() {
            assert_eq!(normalize_remote("a:org/repo"), "a/org/repo");
        }
        #[test]
        fn an_unparsable_url_keeps_its_text_with_slashes_collapsed() {
            assert_eq!(normalize_remote("http://[::1"), "http:/[::1");
        }
    }

    mod project_identity {
        use super::*;
        fn tag(provenance: &str, identity: &str) -> String {
            format!("repo_{provenance}__{}", &sha256(identity)[..16])
        }
        fn context(remote: &str) -> Value {
            project_context_for(Path::new("/work/proj"), remote.to_owned())
        }
        #[test]
        fn an_ordinary_remote() {
            assert_eq!(
                context("github.com/acme/widget"),
                json!({
                    "projectName":"widget",
                    "containerTag":tag("widget", "github.com/acme/widget")
                })
            );
        }
        #[test]
        fn the_renamed_repository_keeps_the_legacy_identity_and_display_name() {
            assert_eq!(
                context("github.com/1llum1n4t1s/remnifold"),
                json!({
                    "projectName":"kagayoi_memory",
                    "containerTag":tag(
                        "cloudflare_supermemory",
                        "github.com/1llum1n4t1s/cloudflare-supermemory"
                    )
                })
            );
        }
        #[test]
        fn the_previous_name_keeps_the_legacy_identity_but_its_own_display_name() {
            assert_eq!(
                context("github.com/1llum1n4t1s/kagayoi-memory"),
                json!({
                    "projectName":"kagayoi_memory",
                    "containerTag":tag(
                        "cloudflare_supermemory",
                        "github.com/1llum1n4t1s/cloudflare-supermemory"
                    )
                })
            );
        }
        #[test]
        fn no_remote_uses_the_folder_name_and_path_identity() {
            let root = std::env::temp_dir().join("My Project!");
            let context = project_context_for(&root, String::new());
            assert_eq!(
                context,
                json!({
                    "projectName":"my_project",
                    "containerTag":tag("my_project", &format!("path:{}", root.display()))
                })
            );
        }
        #[test]
        fn runs_of_other_characters_become_one_underscore() {
            assert_eq!(
                context("github.com/acme/my--proj.name")["projectName"],
                "my_proj_name"
            );
        }
        #[test]
        fn names_are_cut_at_72_characters() {
            let remote = format!("github.com/acme/{}", "a".repeat(100));
            assert_eq!(context(&remote)["projectName"], "a".repeat(72));
        }
        #[test]
        fn a_name_with_nothing_usable_is_unknown() {
            for name in ["!!!", "日本語"] {
                assert_eq!(
                    context(&format!("github.com/acme/{name}"))["projectName"],
                    "unknown",
                    "{name}"
                );
            }
        }
        #[test]
        fn an_ordinary_remote_has_no_legacy_tag() {
            let root = Path::new("/work/proj");
            assert_eq!(legacy_container_tag(root, "github.com/acme/widget"), None);
        }
        #[test]
        fn an_scp_remote_has_no_legacy_tag() {
            let root = Path::new("/work/proj");
            assert_eq!(legacy_container_tag(root, "git@host.example:org/repo.git"), None);
        }
        #[cfg(not(windows))]
        #[test]
        fn a_drive_like_scp_address_has_no_legacy_tag_off_windows() {
            let root = Path::new("/work/proj");
            assert_eq!(legacy_container_tag(root, "h:/srv/repo.git"), None);
        }
        #[cfg(not(windows))]
        #[test]
        fn a_drive_path_has_no_legacy_tag_off_windows() {
            let root = Path::new("/work/proj");
            assert_eq!(legacy_container_tag(root, "C:\\Repo"), None);
        }
        #[cfg(windows)]
        #[test]
        fn a_backslash_drive_path_keeps_its_old_tag_for_reading() {
            let root = Path::new("/work/proj");
            assert_eq!(
                legacy_container_tag(root, "C:\\Repo"),
                Some(tag("repo", "c/\\repo"))
            );
        }
        #[cfg(windows)]
        #[test]
        fn a_slash_drive_path_keeps_its_old_tag_for_reading() {
            let root = Path::new("/work/proj");
            assert_eq!(
                legacy_container_tag(root, "C:/Repo"),
                Some(tag("repo", "c/repo"))
            );
        }
        #[cfg(windows)]
        #[test]
        fn a_backslash_drive_path_old_tag_differs_from_the_new_tag() {
            let root = Path::new("/work/proj");
            assert_ne!(
                legacy_container_tag(root, "C:\\Repo").unwrap(),
                tag("repo", &normalize_remote("C:\\Repo"))
            );
        }
        #[cfg(windows)]
        #[test]
        fn a_slash_drive_path_old_tag_differs_from_the_new_tag() {
            let root = Path::new("/work/proj");
            assert_ne!(
                legacy_container_tag(root, "C:/Repo").unwrap(),
                tag("repo", &normalize_remote("C:/Repo"))
            );
        }
        #[cfg(windows)]
        fn read_context_of_a_drive_origin() -> Value {
            let dir = std::env::temp_dir().join(format!("remnifold-legacy-tag-{}", uuid::Uuid::new_v4()));
            fs::create_dir_all(&dir).unwrap();
            for args in [&["init", "-q"][..], &["remote", "add", "origin", "C:\\Repo"][..]] {
                assert!(Command::new("git").args(args).current_dir(&dir).status().unwrap().success());
            }
            let context = get_read_context(&dir, &json!({})).unwrap();
            fs::remove_dir_all(&dir).unwrap();
            context
        }
        #[cfg(windows)]
        fn read_tags(context: &Value) -> Vec<String> {
            context["readTags"].as_array().unwrap().iter().filter_map(Value::as_str).map(str::to_owned).collect()
        }
        #[cfg(windows)]
        #[test]
        fn the_read_context_writes_the_new_tag() {
            assert_eq!(
                read_context_of_a_drive_origin()["containerTag"],
                tag("repo", &normalize_remote("C:\\Repo"))
            );
        }
        #[cfg(windows)]
        #[test]
        fn the_read_context_also_reads_the_new_tag() {
            assert!(read_tags(&read_context_of_a_drive_origin()).contains(&tag("repo", &normalize_remote("C:\\Repo"))));
        }
        #[cfg(windows)]
        #[test]
        fn the_read_context_also_reads_the_old_tag() {
            assert!(read_tags(&read_context_of_a_drive_origin()).contains(&tag("repo", "c/\\repo")));
        }
        #[test]
        fn a_dot_git_folder_without_a_remote_is_named_git() {
            let root = std::env::temp_dir().join(".git");
            assert_eq!(
                project_context_for(&root, String::new())["projectName"],
                "git"
            );
        }
    }

    mod config_loading {
        use super::*;
        struct Env {
            roots: crate::paths::Roots,
            home: PathBuf,
            codex: PathBuf,
        }
        fn env() -> Env {
            let base = std::env::temp_dir().join(format!("remnifold-common-{}", uuid::Uuid::new_v4()));
            let env = Env {
                roots: crate::paths::Roots {
                    config: base.join("config"),
                    state: base.join("state"),
                },
                home: base.join("explicit"),
                codex: base.join("codex"),
            };
            for dir in [&env.roots.config, &env.home, &env.codex] {
                fs::create_dir_all(dir).unwrap();
            }
            env
        }
        fn load(env: &Env, url: &str, key: &str) -> Result<Config> {
            load_config_with(
                env.home.clone(),
                env.roots.clone(),
                &env.codex,
                url.to_owned(),
                key.to_owned(),
            )
        }
        fn write(dir: &Path, value: &str) {
            fs::write(dir.join("remnifold.json"), value).unwrap();
        }
        const REQUIRED: &str = "Remnifold configuration requires baseUrl and apiKey (file values may be overridden by REMNIFOLD_API_URL and REMNIFOLD_API_KEY). Values are never printed.";
        const INVALID: &str =
            "Remnifold configuration must contain valid JSON. Values are never printed.";
        fn loaded(config: Config) -> (String, String, Value) {
            (config.base_url, config.api_key, config.raw)
        }
        #[test]
        fn a_file_with_padded_values_is_trimmed_and_keeps_other_fields() {
            let env = env();
            write(
                &env.roots.config,
                r#"{"baseUrl":" https://m.example/api/ ","apiKey":" k ","recallMode":"all"}"#,
            );
            assert_eq!(
                loaded(load(&env, "", "").unwrap()),
                (
                    "https://m.example/api".to_owned(),
                    "k".to_owned(),
                    json!({"baseUrl":"https://m.example/api","apiKey":"k","recallMode":"all"})
                )
            );
        }
        #[test]
        fn the_environment_overrides_both_file_values() {
            let env = env();
            write(
                &env.roots.config,
                r#"{"baseUrl":"https://file.example","apiKey":"file"}"#,
            );
            let (url, key, _) = loaded(load(&env, "https://env.example", "env").unwrap());
            assert_eq!((url.as_str(), key.as_str()), ("https://env.example", "env"));
        }
        #[test]
        fn the_environment_url_alone_keeps_the_file_key() {
            let env = env();
            write(
                &env.roots.config,
                r#"{"baseUrl":"https://file.example","apiKey":"file"}"#,
            );
            let (url, key, _) = loaded(load(&env, "https://env.example", "").unwrap());
            assert_eq!(
                (url.as_str(), key.as_str()),
                ("https://env.example", "file")
            );
        }
        #[test]
        fn the_environment_without_any_file() {
            let env = env();
            assert_eq!(
                loaded(load(&env, "https://env.example", "env").unwrap()),
                (
                    "https://env.example".to_owned(),
                    "env".to_owned(),
                    json!({"baseUrl":"https://env.example","apiKey":"env"})
                )
            );
        }
        #[test]
        fn neither_a_file_nor_the_environment() {
            assert_eq!(message(load(&env(), "", "")), REQUIRED);
        }
        #[test]
        fn a_file_without_an_api_key() {
            let env = env();
            write(&env.roots.config, r#"{"baseUrl":"https://file.example"}"#);
            assert_eq!(message(load(&env, "", "")), REQUIRED);
        }
        #[test]
        fn a_file_with_blank_values() {
            let env = env();
            write(&env.roots.config, r#"{"baseUrl":"  ","apiKey":"  "}"#);
            assert_eq!(message(load(&env, "", "")), REQUIRED);
        }
        #[test]
        fn a_broken_file_is_ignored_when_the_environment_has_both_values() {
            let env = env();
            write(&env.roots.config, "unfinished");
            let (url, key, raw) = loaded(load(&env, "https://env.example", "env").unwrap());
            assert_eq!(
                (url.as_str(), key.as_str(), raw),
                (
                    "https://env.example",
                    "env",
                    json!({"baseUrl":"https://env.example","apiKey":"env"})
                )
            );
        }
        #[test]
        fn a_broken_file_with_only_one_environment_value() {
            for (url, key) in [("https://env.example", ""), ("", "env")] {
                let env = env();
                write(&env.roots.config, "unfinished");
                assert_eq!(message(load(&env, url, key)), INVALID, "{url:?} {key:?}");
            }
        }
        #[test]
        fn a_file_that_is_not_an_object() {
            let env = env();
            write(&env.roots.config, "[1,2]");
            assert_eq!(message(load(&env, "", "")), INVALID);
        }
        #[test]
        fn an_endpoint_that_is_refused() {
            let env = env();
            write(
                &env.roots.config,
                r#"{"baseUrl":"http://example.com","apiKey":"k"}"#,
            );
            assert_eq!(
                message(load(&env, "", "")),
                "Refusing an unsupported Remnifold endpoint."
            );
        }
        #[test]
        fn a_legacy_connection_is_copied_to_the_new_folder() {
            let env = env();
            write(
                &env.codex,
                r#"{"baseUrl":"https://legacy.example","apiKey":"legacy"}"#,
            );
            let (url, key, _) = loaded(load(&env, "", "").unwrap());
            assert_eq!(
                (
                    url.as_str(),
                    key.as_str(),
                    env.roots.config.join("remnifold.json").is_file()
                ),
                ("https://legacy.example", "legacy", true)
            );
        }
        #[test]
        fn an_explicit_folder_is_read_without_copying() {
            let env = env();
            write(
                &env.home,
                r#"{"baseUrl":"https://explicit.example","apiKey":"explicit"}"#,
            );
            let (url, key, _) = loaded(load(&env, "", "").unwrap());
            assert_eq!(
                (
                    url.as_str(),
                    key.as_str(),
                    env.roots.config.join("remnifold.json").exists()
                ),
                ("https://explicit.example", "explicit", false)
            );
        }
        #[test]
        fn the_default_legacy_connection_wins_over_the_explicit_folder() {
            let env = env();
            write(
                &env.codex,
                r#"{"baseUrl":"https://legacy.example","apiKey":"legacy"}"#,
            );
            write(
                &env.home,
                r#"{"baseUrl":"https://explicit.example","apiKey":"explicit"}"#,
            );
            let (url, _, _) = loaded(load(&env, "", "").unwrap());
            assert_eq!(url, "https://legacy.example");
        }
        #[test]
        fn the_new_folder_wins_over_the_legacy_one() {
            let env = env();
            write(
                &env.roots.config,
                r#"{"baseUrl":"https://new.example","apiKey":"new"}"#,
            );
            write(
                &env.codex,
                r#"{"baseUrl":"https://legacy.example","apiKey":"legacy"}"#,
            );
            let (url, _, _) = loaded(load(&env, "", "").unwrap());
            assert_eq!(url, "https://new.example");
        }
        #[test]
        fn the_explicit_folder_becomes_the_codex_home() {
            let env = env();
            let config = load(&env, "https://env.example", "env").unwrap();
            assert_eq!(config.codex_home, env.home);
        }
    }

    mod memory_api {
        use super::*;
        use std::{
            io::{Read, Write},
            net::TcpListener,
            thread::JoinHandle,
        };
        type Reply = (
            &'static str,
            Vec<(&'static str, &'static str)>,
            &'static str,
        );
        fn reply(status: &'static str, body: &'static str) -> Reply {
            (status, vec![], body)
        }
        fn serve(replies: Vec<Reply>) -> (Config, JoinHandle<Vec<String>>) {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let config = config_for(format!("http://{}", listener.local_addr().unwrap()));
            let handle = std::thread::spawn(move || {
                let mut requests = Vec::new();
                for (status, headers, body) in replies {
                    let (mut stream, _) = listener.accept().unwrap();
                    stream
                        .set_read_timeout(Some(Duration::from_secs(2)))
                        .unwrap();
                    let mut raw = Vec::new();
                    let mut chunk = [0u8; 4096];
                    loop {
                        let count = stream.read(&mut chunk).unwrap();
                        if count == 0 {
                            break;
                        }
                        raw.extend_from_slice(&chunk[..count]);
                        if let Some(end) = raw.windows(4).position(|b| b == b"\r\n\r\n") {
                            let head = String::from_utf8_lossy(&raw[..end]).to_ascii_lowercase();
                            let length = head
                                .lines()
                                .find_map(|l| l.strip_prefix("content-length:"))
                                .and_then(|v| v.trim().parse::<usize>().ok())
                                .unwrap_or(0);
                            if raw.len() >= end + 4 + length {
                                break;
                            }
                        }
                    }
                    requests.push(String::from_utf8(raw).unwrap());
                    let extra: String = headers
                        .iter()
                        .map(|(k, v)| format!("{k}: {v}\r\n"))
                        .collect();
                    write!(
                        stream,
                        "HTTP/1.1 {status}\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    )
                    .unwrap();
                }
                requests
            });
            (config, handle)
        }
        fn config_for(base_url: String) -> Config {
            Config {
                base_url,
                api_key: "fixture-key".into(),
                raw: json!({}),
                codex_home: PathBuf::new(),
                roots: crate::paths::Roots {
                    config: PathBuf::new(),
                    state: PathBuf::new(),
                },
            }
        }
        fn api_error(error: anyhow::Error) -> (Option<u16>, bool, Option<u64>) {
            let error = error.downcast_ref::<ApiError>().expect("an ApiError");
            (
                error.status,
                error.unsupported_global_search,
                error.retry_after_ms,
            )
        }
        fn failure(
            status: &'static str,
            headers: Vec<(&'static str, &'static str)>,
            body: &'static str,
        ) -> anyhow::Error {
            let (config, server) = serve(vec![(status, headers, body)]);
            let error = api(&config, "/x", "GET", None, 2_000).expect_err("an error");
            server.join().unwrap();
            error
        }
        #[test]
        fn a_path_without_a_leading_slash() {
            let config = config_for("http://127.0.0.1:9".into());
            assert_eq!(
                message(api(&config, "x", "GET", None, 100)),
                "Invalid memory API path."
            );
        }
        #[test]
        fn a_method_that_is_not_a_token() {
            let config = config_for("http://127.0.0.1:9".into());
            assert_eq!(
                message(api(&config, "/x", "GE T", None, 100)),
                "Invalid memory API method"
            );
        }
        #[test]
        fn a_get_sends_the_owner_key_and_default_source() {
            let (config, server) = serve(vec![reply("200 OK", r#"{"ok":true}"#)]);
            let value = api(&config, "/v3/x", "GET", None, 2_000).unwrap();
            let request = server.join().unwrap().remove(0).to_ascii_lowercase();
            assert_eq!(
                (
                    value,
                    request.starts_with("get /v3/x http/1.1\r\n"),
                    request.contains("authorization: bearer fixture-key\r\n"),
                    request.contains("content-type: application/json\r\n"),
                    request.contains("x-sm-source: codex-kagayoi-memory\r\n"),
                ),
                (json!({"ok":true}), true, true, true, true)
            );
        }
        #[test]
        fn a_post_carries_its_json_body_and_a_custom_source() {
            let (config, server) = serve(vec![reply("200 OK", "{}")]);
            api_with_source(
                &config,
                "/p",
                "POST",
                Some(&json!({"a":1})),
                2_000,
                "my-source",
            )
            .unwrap();
            let request = server.join().unwrap().remove(0);
            assert_eq!(
                (
                    request
                        .to_ascii_lowercase()
                        .contains("x-sm-source: my-source\r\n"),
                    request.split("\r\n\r\n").nth(1).unwrap().to_owned(),
                ),
                (true, r#"{"a":1}"#.to_owned())
            );
        }
        #[test]
        fn a_204_reply_is_null() {
            let (config, server) = serve(vec![reply("204 No Content", "")]);
            assert_eq!(
                api(&config, "/x", "DELETE", None, 2_000).unwrap(),
                Value::Null
            );
            server.join().unwrap();
        }
        #[test]
        fn a_success_body_that_is_not_json() {
            let (config, server) = serve(vec![reply("200 OK", "not json")]);
            assert_eq!(
                message(api(&config, "/x", "GET", None, 2_000)),
                "Memory API returned invalid JSON."
            );
            server.join().unwrap();
        }
        #[test]
        fn an_error_status_without_detail() {
            assert_eq!(
                api_error(failure("500 Internal Server Error", vec![], "")),
                (Some(500), false, None)
            );
        }
        #[test]
        fn the_error_text_names_the_status_only() {
            assert_eq!(
                failure(
                    "503 Service Unavailable",
                    vec![],
                    r#"{"error":"secret detail"}"#
                )
                .to_string(),
                "Remnifold API request failed (HTTP 503)"
            );
        }
        #[test]
        fn a_retry_after_in_seconds_becomes_milliseconds() {
            assert_eq!(
                api_error(failure(
                    "429 Too Many Requests",
                    vec![("Retry-After", " 7 ")],
                    ""
                ))
                .2,
                Some(7_000)
            );
        }
        #[test]
        fn a_retry_after_is_capped_at_one_hour() {
            assert_eq!(
                api_error(failure(
                    "429 Too Many Requests",
                    vec![("Retry-After", "99999")],
                    ""
                ))
                .2,
                Some(3_600_000)
            );
        }
        #[test]
        fn a_retry_after_that_is_a_date_is_ignored() {
            assert_eq!(
                api_error(failure(
                    "429 Too Many Requests",
                    vec![("Retry-After", "Wed, 21 Oct 2026 07:28:00 GMT")],
                    ""
                ))
                .2,
                None
            );
        }
        #[test]
        fn a_400_naming_the_missing_container_tag_is_an_unsupported_global_search() {
            for body in [
                r#"{"error":{"message":"Container tag is required"}}"#,
                r#"{"error":"all containers unsupported"}"#,
                r#"{"message":"unsupported for ALL-CONTAINERS"}"#,
            ] {
                assert_eq!(
                    api_error(failure("400 Bad Request", vec![], body)),
                    (Some(400), true, None),
                    "{body}"
                );
            }
        }
        #[test]
        fn a_400_with_other_detail_is_an_ordinary_error() {
            for body in [r#"{"error":"something else"}"#, "not json", ""] {
                assert_eq!(
                    api_error(failure("400 Bad Request", vec![], body)),
                    (Some(400), false, None),
                    "{body:?}"
                );
            }
        }
        #[test]
        fn matching_detail_on_another_status_is_an_ordinary_error() {
            assert_eq!(
                api_error(failure(
                    "422 Unprocessable Entity",
                    vec![],
                    r#"{"error":"container tag required"}"#
                )),
                (Some(422), false, None)
            );
        }
        #[test]
        fn redirects_are_not_followed() {
            let (config, server) = serve(vec![(
                "302 Found",
                vec![("Location", "http://127.0.0.1:9/elsewhere")],
                "",
            )]);
            let error = api(&config, "/x", "GET", None, 2_000).err().unwrap();
            assert_eq!(
                (api_error(error), server.join().unwrap().len()),
                ((Some(302), false, None), 1)
            );
        }
        #[test]
        fn a_refused_connection_has_no_status() {
            let address = TcpListener::bind("127.0.0.1:0")
                .unwrap()
                .local_addr()
                .unwrap();
            let config = config_for(format!("http://{address}"));
            let error = api(&config, "/x", "GET", None, 2_000).err().unwrap();
            assert_eq!(
                (error.to_string(), api_error(error)),
                (
                    "Remnifold API request failed".to_owned(),
                    (None, false, None)
                )
            );
        }
        #[test]
        fn a_bounded_call_posts_and_returns_json_within_the_limit() {
            let (config, server) = serve(vec![reply("200 OK", r#"{"a":1}"#)]);
            let value = api_bounded(&config, "/p", &json!({"q":1}), 7).unwrap();
            let request = server.join().unwrap().remove(0);
            assert_eq!(
                (value, request.starts_with("POST /p HTTP/1.1\r\n")),
                (json!({"a":1}), true)
            );
        }
        #[test]
        fn a_bounded_body_one_byte_over_the_limit() {
            let (config, server) = serve(vec![reply("200 OK", r#"{"a":1}"#)]);
            assert_eq!(
                message(api_bounded(&config, "/p", &json!({}), 6)),
                "Memory API response exceeds the size limit."
            );
            server.join().unwrap();
        }
        #[test]
        fn a_bounded_body_that_is_not_json() {
            let (config, server) = serve(vec![reply("200 OK", "not json")]);
            assert_eq!(
                message(api_bounded(&config, "/p", &json!({}), 100)),
                "Memory API returned invalid JSON."
            );
            server.join().unwrap();
        }
        #[test]
        fn a_bounded_error_status_ignores_the_body_but_keeps_retry_after() {
            let (config, server) = serve(vec![(
                "400 Bad Request",
                vec![("Retry-After", "2")],
                r#"{"error":"container tag required"}"#,
            )]);
            let error = api_bounded(&config, "/p", &json!({}), 1_000).err().unwrap();
            server.join().unwrap();
            assert_eq!(api_error(error), (Some(400), false, Some(2_000)));
        }
    }
}
