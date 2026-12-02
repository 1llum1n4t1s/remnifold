//! Toolport ゲートウェイ経由で、この製品の MCP サーバーが既に提供されているかの判定。
//!
//! 3リポジトリでバイト単位で同一。正本は Edictora。編集は正本で行い複製する（複製先では局所的に編集しない）:
//! - `D:\Dev\Edictora\crates\edictora\src\install\toolport.rs`（正本）
//! - `D:\Dev\Remnifold\native\src\toolport.rs`
//! - `D:\Dev\Plumivox\src\toolport.rs`
//!
//! 製品の差は、呼び出し側が渡す [`Product`] だけ。依存は `std`・`serde_json`・`regex` だけで、`crate::` の
//! import も製品固有の補助関数も持たない。環境（OS・ホーム・`%APPDATA%`・環境変数・ファイルの存在確認と読み取り）は
//! [`Env`] で注入するので、テストはバイト列とパスだけで完結する（一時フォルダーを作らない）。
//! 判定は Windows・macOS・Linux で行う。パスは [`Env::os`] に従って Windows 形式（`\`・ドライブ・大文字小文字を
//! 区別しない）か Unix 形式（`/`・区別する）で扱い、実行する OS には依存しない。
//!
//! 判定の結果（[`Detection`]）:
//! - `Served` — クライアントが Toolport ゲートウェイにつながっていて、Toolport が、自分と同じ実体の実行ファイル
//!   （`detect` の `own_executable`。R13）でこの製品のサーバーを有効にして提供している。
//! - `ServedElsewhere` — 同じく Toolport が提供しているが、自分以外の実行ファイルを指している（別の場所のコピーなど）。
//!   呼び出し側は直接登録を省いたまま警告し、状態には別の理由（`toolport-foreign`）で記録して、起動のたびに判定し直す。
//! - `NotConnected` — クライアントの設定に、実在する Toolport ゲートウェイが無い（実行ファイルが消えた場合を含む）。
//! - `NotServed` — ゲートウェイにはつながっているが、この製品のサーバーは提供されていない（Toolport 側で無効化・削除された）。
//! - `Unknown(理由)` — 読めない・形が想定外・registry が見つからないなど、確かめられない。
//!
//! 判定ルール（番号はテストの名前の接頭辞 `r1_`〜`r13_` と対応する）:
//! - R1 対応外の OS（[`Os::Other`]）は何も読まず `Unknown("unsupported-os")`。R2 ホームを決められなければ `Unknown`
//!   （Windows は `USERPROFILE`、無ければ `HOME`。macOS・Linux は `HOME`。絶対パスだけ）。
//! - R3 ファイルは `fs::read` 相当（サイズ上限なし・リンクをたどる）。読めなければ `Unknown`、無ければ各段の「無い」扱い。
//! - R4 Claude Code は `<CLAUDE_CONFIG_DIR>/.claude.json`（絶対パスのときだけ。無ければ `<ホーム>/.claude.json`）の最上位
//!   `mcpServers`。ゲートウェイ候補でない項目は形を問わず無視する。
//! - R5 Codex は `<CODEX_HOME>/config.toml`（無ければ `<ホーム>/.codex/config.toml`）の `[mcp_servers.<名前>]` と
//!   `[mcp_servers.<名前>.env]` だけを読む。それ以外の `mcp_servers` 系、これらの節の中のドット付きキー・
//!   インラインテーブル・複数行の文字列/配列は `Unknown`。節の外の複数行文字列は正しく読み飛ばす。
//! - R6 ゲートウェイ候補は `command` のファイル名が `toolport-gateway[-…][.exe]`、または registry の
//!   `clientManagedEntries[<ID>].command` と正規化一致する項目。実在する絶対パスのものだけが有効。
//! - R7 registry の場所（ゲートウェイ env → プロセス env → OS ごとの設定フォルダーの `Toolport`。Windows は
//!   `%APPDATA%`、macOS は `<ホーム>/Library/Application Support`、Linux は絶対パスの `XDG_CONFIG_HOME`、無ければ
//!   `<ホーム>/.config`）。`CONDUIT_*` があれば `Unknown`。
//! - R8 registry は `version` が整数 3 で、`servers`・`profiles` が配列。R9 `clientScopes` は先に確かめる。
//! - R10 使われるプロファイルの集合。R11 サーバーの一致（stdio・`command` のファイル名・`args`・`enabled`・
//!   プロファイル）。R12 サーバーの `env` は読まず、結果にも含めない。
//! - R13 実体の一致。有効な候補を registry の順にすべて調べ、実行ファイルが無いものは「無い」と覚え、自分と同じ実体の
//!   ものがあればその場で `Served`、無ければ最初の別の実体を `ServedElsewhere`、次に「無い」を `NotConnected`、どれも
//!   無ければ `NotServed`。同じ実体かは、両側を `Files::canonical`（失敗した側は元の文字列）にして `Env::os` の規則で
//!   正規化して比べる。canonicalize の失敗を `Unknown` にしない（直接登録に進むと二重に起動するため）。
//!
//! `quarantine.json` は見ない。Toolport 側の設定には書かない。

// 製品によって使わない公開項目がある（`mod toolport;` の非公開モジュールとして取り込む製品でも、
// dead_code の警告でビルド・lint が落ちないようにする）
#![allow(dead_code)]

use std::cell::OnceCell;
use std::collections::BTreeMap;
use std::io;
use std::path::Path;
use std::sync::OnceLock;

use regex::Regex;
use serde_json::Value;

/// 製品ごとの差（呼び出し側が渡す）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Product {
    /// 実行ファイルの名前（拡張子なし、小文字）。例 `edictora`
    pub binary_stem: &'static str,
    /// MCP サーバーとして起動する引数。例 `mcp`、`--stdio`
    pub mode_arg: &'static str,
}

/// Toolport 側のクライアント ID
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClientId {
    ClaudeCode,
    Codex,
}

impl ClientId {
    /// registry とログで使う ID
    pub fn as_str(self) -> &'static str {
        match self {
            ClientId::ClaudeCode => "claude-code",
            ClientId::Codex => "codex",
        }
    }
}

/// 判定の結果
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Detection {
    /// Toolport が、自分と同じ実体の実行ファイルで提供している（サーバーの id と command だけ。env は含めない）
    Served { server_id: String, command: String },
    /// Toolport が、自分以外の実行ファイルで提供している（id と command だけ。env は含めない）
    ServedElsewhere { server_id: String, command: String },
    /// クライアントが Toolport ゲートウェイにつながっていない
    NotConnected,
    /// つながっているが、この製品のサーバーは提供されていない
    NotServed,
    /// 確かめられない（理由。秘密値は含めない）
    Unknown(String),
}

impl Detection {
    /// ログ用の種類名（`served` / `served-elsewhere` / `not-connected` / `not-served` / `unknown`）
    pub fn kind(&self) -> &'static str {
        match self {
            Detection::Served { .. } => "served",
            Detection::ServedElsewhere { .. } => "served-elsewhere",
            Detection::NotConnected => "not-connected",
            Detection::NotServed => "not-served",
            Detection::Unknown(_) => "unknown",
        }
    }
}

/// ファイルの存在確認と読み取り（パスは [`Env::os`] の形式の文字列）。テストは注入した内容を返す
pub trait Files {
    /// ファイルとして存在するか
    fn exists(&self, path: &str) -> bool;
    /// 全体を読む（サイズ上限なし、シンボリックリンクはたどる）
    fn read(&self, path: &str) -> io::Result<Vec<u8>>;
    /// リンク・別名・大小・8.3 短縮名をたどった実体のパス。解決できなければ None
    fn canonical(&self, path: &str) -> Option<String>;
}

/// 実際のファイルシステム
#[derive(Debug, Clone, Copy, Default)]
pub struct RealFiles;

impl Files for RealFiles {
    fn exists(&self, path: &str) -> bool {
        Path::new(path).is_file()
    }

    fn canonical(&self, path: &str) -> Option<String> {
        let resolved = std::fs::canonicalize(path).ok()?;
        let text = resolved.to_string_lossy();
        // Windows の拡張長パス接頭辞を取り除く（他 OS では現れない）
        Some(match text.strip_prefix(r"\\?\UNC\") {
            Some(rest) => format!(r"\\{rest}"),
            None => text.strip_prefix(r"\\?\").unwrap_or(&text).to_owned(),
        })
    }

    fn read(&self, path: &str) -> io::Result<Vec<u8>> {
        std::fs::read(path)
    }
}

/// 判定する OS（パスの形式と既定の場所を決める）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Os {
    Windows,
    MacOs,
    Linux,
    /// 対応外（何も読まず `Unknown("unsupported-os")`）
    Other,
}

impl Os {
    /// このプログラムを実行している OS
    pub fn current() -> Os {
        if cfg!(windows) {
            Os::Windows
        } else if cfg!(target_os = "macos") {
            Os::MacOs
        } else if cfg!(target_os = "linux") {
            Os::Linux
        } else {
            Os::Other
        }
    }
}

/// 判定に使う環境。テストは任意の値を渡す
pub struct Env {
    /// OS（[`Os::Other`] なら何も読まず `Unknown("unsupported-os")`）
    pub os: Os,
    /// ホームフォルダー（Windows は `USERPROFILE`、無ければ `HOME`。macOS・Linux は `HOME`）
    pub home: Option<String>,
    /// `%APPDATA%`（Windows だけが使う）
    pub appdata: Option<String>,
    /// 判定に関わるプロセスの環境変数（`CLAUDE_CONFIG_DIR`・`CODEX_HOME`・`XDG_CONFIG_HOME`・`TOOLPORT_*`・
    /// `CONDUIT_*`。設定されているものだけ。空文字も含む）
    pub vars: BTreeMap<String, String>,
    /// ファイルの存在確認と読み取り
    pub files: Box<dyn Files>,
}

/// [`Env::vars`] に取り込むプロセスの環境変数
const PROCESS_VARS: [&str; 9] = [
    "CLAUDE_CONFIG_DIR",
    "CODEX_HOME",
    "XDG_CONFIG_HOME",
    "TOOLPORT_REGISTRY",
    "TOOLPORT_DATA_DIR",
    "TOOLPORT_PROFILE",
    "CONDUIT_REGISTRY",
    "CONDUIT_DATA_DIR",
    "CONDUIT_PROFILE",
];

/// 引き継がれていたら registry の場所を決められなくする環境変数（Toolport の前身 Conduit のもの）
const CONDUIT_VARS: [&str; 3] = ["CONDUIT_REGISTRY", "CONDUIT_DATA_DIR", "CONDUIT_PROFILE"];

impl Env {
    /// 実際のプロセスの環境から作る（本番の呼び出し側だけが使う）
    pub fn process() -> Env {
        let var = |name: &str| std::env::var(name).ok().filter(|v| !v.is_empty());
        let os = Os::current();
        Env {
            os,
            home: if os == Os::Windows {
                var("USERPROFILE").or_else(|| var("HOME"))
            } else {
                var("HOME")
            },
            appdata: var("APPDATA"),
            vars: PROCESS_VARS
                .iter()
                .filter_map(|name| Some(((*name).to_string(), std::env::var(name).ok()?)))
                .collect(),
            files: Box::new(RealFiles),
        }
    }
}

// ---------------------------------------------------------------------------
// パス（`Env::os` の形式の文字列として扱う。実行する OS に依存しない）
// ---------------------------------------------------------------------------

fn is_absolute(os: Os, path: &str) -> bool {
    if os != Os::Windows {
        return path.starts_with('/');
    }
    let bytes = path.as_bytes();
    let drive = bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'\\' || bytes[2] == b'/');
    drive || path.starts_with("\\\\")
}

fn join(os: Os, dir: &str, name: &str) -> String {
    if os != Os::Windows {
        return format!("{}/{name}", dir.trim_end_matches('/'));
    }
    format!("{}\\{name}", dir.trim_end_matches(['\\', '/']))
}

/// パスの最後の要素（`/` と `\` の両方を区切りとみなす）
fn file_name_of(command: &str) -> &str {
    command.rsplit(['/', '\\']).next().unwrap_or(command)
}

fn gateway_name_regex() -> &'static Regex {
    static REGEX: OnceLock<Regex> = OnceLock::new();
    REGEX.get_or_init(|| {
        Regex::new(r"(?i)^toolport-gateway(-[0-9A-Za-z.+_-]+)?(\.exe)?$").expect("static pattern")
    })
}

/// 比較用（前後の空白と `"` を除く。Windows はさらに `/` を `\` に、小文字にする。Unix は大小を区別する）
fn normalize_command(os: Os, command: &str) -> String {
    let trimmed = command.trim_matches(|c: char| c.is_whitespace() || c == '"');
    if os != Os::Windows {
        return trimmed.to_owned();
    }
    trimmed.replace('/', "\\").to_lowercase()
}

fn existing_absolute_file(env: &Env, command: &str) -> bool {
    is_absolute(env.os, command) && env.files.exists(command)
}

/// 空文字は「無い」扱い
fn non_empty<'a>(map: &'a BTreeMap<String, String>, key: &str) -> Option<&'a str> {
    map.get(key).map(String::as_str).filter(|v| !v.is_empty())
}

fn json_from(bytes: &[u8]) -> Option<Value> {
    let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    serde_json::from_slice(bytes).ok()
}

// ---------------------------------------------------------------------------
// 判定
// ---------------------------------------------------------------------------

/// 判定する（設定ファイルと registry を `env` 経由で読む）。確かめられなければ `Unknown`。
/// `own_executable` は直接登録に使うのと同じ絶対パス（[`Env::os`] の形式）
pub fn detect(product: &Product, client: ClientId, env: &Env, own_executable: &str) -> Detection {
    detect_inner(product, client, env, own_executable).unwrap_or_else(Detection::Unknown)
}

/// registry の中でこの製品を指すサーバーの、Toolport のツール名の前置き（`id` の `[A-Za-z0-9_]` 以外を
/// `_` にしたもの）。判定は名前（`command` のファイル名）と `args` だけ。`enabled`・プロファイル・
/// 実行ファイルの実在は見ない。registry はプロセスの環境と既定の場所だけで解決し、読めなければ空
pub fn product_server_ids(product: &Product, env: &Env) -> Vec<String> {
    if env.os == Os::Other {
        return Vec::new();
    }
    let Ok(path) = resolve_registry_path(&BTreeMap::new(), env) else {
        return Vec::new();
    };
    let Ok(registry) = load_registry(env, &path) else {
        return Vec::new();
    };
    registry["servers"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|server| name_args_match(product, server))
        .map(|(id, _)| tool_prefix(id))
        .collect()
}

fn tool_prefix(id: &str) -> String {
    id.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

fn detect_inner(
    product: &Product,
    client: ClientId,
    env: &Env,
    own_executable: &str,
) -> Result<Detection, String> {
    if env.os == Os::Other {
        return Err("unsupported-os".to_string());
    }
    let home = env
        .home
        .as_deref()
        .filter(|home| is_absolute(env.os, home))
        .ok_or_else(|| "ホームフォルダーを決められません".to_string())?;
    let path = client_config_path(client, home, env);
    let bytes = match env.files.read(&path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Detection::NotConnected),
        Err(e) => return Err(format!("クライアントの設定を読めません（{}）", e.kind())),
    };
    let managed: OnceCell<Option<String>> = OnceCell::new();
    let is_candidate = |command: &str| {
        gateway_name_regex().is_match(file_name_of(command))
            || managed
                .get_or_init(|| managed_command(client, env))
                .as_deref()
                .is_some_and(|managed| normalize_command(env.os, command) == managed)
    };
    let candidates = match client {
        ClientId::ClaudeCode => claude_candidates(&bytes, &is_candidate)?,
        ClientId::Codex => {
            let text = std::str::from_utf8(&bytes)
                .map_err(|_| "Codex の設定が UTF-8 ではありません".to_string())?;
            codex_candidates(text, &is_candidate)?
        }
    };
    let Some(gateway) = effective_gateway(candidates, env)? else {
        return Ok(Detection::NotConnected);
    };
    let registry_path = resolve_registry_path(&gateway.env, env)?;
    let registry = load_registry(env, &registry_path)?;
    evaluate(
        product,
        client,
        &registry,
        &gateway.env,
        env,
        own_executable,
    )
}

fn client_config_path(client: ClientId, home: &str, env: &Env) -> String {
    let os = env.os;
    let absolute_var = |name: &str| non_empty(&env.vars, name).filter(|v| is_absolute(os, v));
    match client {
        ClientId::ClaudeCode => join(
            os,
            absolute_var("CLAUDE_CONFIG_DIR").unwrap_or(home),
            ".claude.json",
        ),
        ClientId::Codex => {
            let dir = absolute_var("CODEX_HOME")
                .map(str::to_owned)
                .unwrap_or_else(|| join(os, home, ".codex"));
            join(os, &dir, "config.toml")
        }
    }
}

/// registry（プロセスの環境と既定の場所）の `clientManagedEntries[<ID>].command`（正規化済み）
fn managed_command(client: ClientId, env: &Env) -> Option<String> {
    let path = resolve_registry_path(&BTreeMap::new(), env).ok()?;
    let registry = json_from(&env.files.read(&path).ok()?)?;
    let command = registry
        .get("clientManagedEntries")?
        .get(client.as_str())?
        .get("command")?
        .as_str()?;
    Some(normalize_command(env.os, command))
}

/// クライアント設定のゲートウェイ候補（env は呼び出し側が読む registry の場所の解決にだけ使う）
#[derive(Debug, PartialEq)]
struct Candidate {
    command: String,
    args: Vec<String>,
    env: BTreeMap<String, String>,
}

/// 候補のうち、実在する絶対パスのものを有効な候補とする（R6）。無ければ None
fn effective_gateway(candidates: Vec<Candidate>, env: &Env) -> Result<Option<Candidate>, String> {
    let mut valid: Vec<Candidate> = candidates
        .into_iter()
        .filter(|c| existing_absolute_file(env, &c.command))
        .collect();
    let Some(first) = valid.first() else {
        return Ok(None);
    };
    if valid.iter().any(|c| !c.args.is_empty()) {
        return Err("ゲートウェイに引数が指定されています".to_string());
    }
    if valid.iter().any(|c| c.env != first.env) {
        return Err("複数のゲートウェイ項目で env が食い違っています".to_string());
    }
    Ok(Some(valid.swap_remove(0)))
}

// ---------------------------------------------------------------------------
// Claude Code（.claude.json）
// ---------------------------------------------------------------------------

fn claude_candidates(
    bytes: &[u8],
    is_candidate: &dyn Fn(&str) -> bool,
) -> Result<Vec<Candidate>, String> {
    let value = json_from(bytes)
        .filter(Value::is_object)
        .ok_or_else(|| "Claude Code の設定の JSON が壊れています".to_string())?;
    let Some(servers) = value.get("mcpServers") else {
        return Ok(Vec::new());
    };
    let servers = servers
        .as_object()
        .ok_or_else(|| "mcpServers がオブジェクトではありません".to_string())?;
    let mut candidates = Vec::new();
    for entry in servers.values() {
        let Some(entry) = entry.as_object() else {
            continue;
        };
        let Some(command) = entry.get("command").and_then(Value::as_str) else {
            continue;
        };
        if !is_candidate(command) {
            continue;
        }
        match entry.get("type") {
            None => {}
            Some(Value::String(kind)) if kind == "stdio" => {}
            Some(Value::String(_)) => continue,
            Some(_) => return Err("ゲートウェイ項目の type が文字列ではありません".to_string()),
        }
        let args = match entry.get("args") {
            None => Vec::new(),
            Some(Value::Array(items)) => items
                .iter()
                .map(|v| v.as_str().map(str::to_owned))
                .collect::<Option<Vec<_>>>()
                .ok_or_else(|| {
                    "ゲートウェイ項目の args が文字列の配列ではありません".to_string()
                })?,
            Some(_) => {
                return Err("ゲートウェイ項目の args が文字列の配列ではありません".to_string());
            }
        };
        let env = match entry.get("env") {
            None => BTreeMap::new(),
            Some(Value::Object(map)) => map
                .iter()
                .map(|(k, v)| Some((k.clone(), v.as_str()?.to_owned())))
                .collect::<Option<_>>()
                .ok_or_else(|| "ゲートウェイ項目の env が文字列の組ではありません".to_string())?,
            Some(_) => return Err("ゲートウェイ項目の env が文字列の組ではありません".to_string()),
        };
        candidates.push(Candidate {
            command: command.to_owned(),
            args,
            env,
        });
    }
    Ok(candidates)
}

// ---------------------------------------------------------------------------
// Codex（config.toml。必要な形だけを読む。複数行の文字列・配列も位置を正しく進める）
// ---------------------------------------------------------------------------

const UNSUPPORTED_TOML: &str = "Codex の設定の mcp_servers に、対応していない書き方があります";

/// TOML の値（必要な形だけ）
#[derive(Debug, PartialEq)]
enum Val {
    Str(String),
    Bool(bool),
    /// 1 行の文字列だけの配列
    Strings(Vec<String>),
    /// それ以外（数値・入れ子の配列・複数行の文字列など）
    Other,
}

#[derive(Debug, PartialEq)]
enum Section {
    Root,
    Other,
    Server(String),
    ServerEnv(String),
}

#[derive(Default, Debug, PartialEq)]
struct RawServer {
    command: Option<String>,
    args: Option<Val>,
    enabled: Option<bool>,
    has_url: bool,
    env: BTreeMap<String, Val>,
}

fn codex_candidates(
    text: &str,
    is_candidate: &dyn Fn(&str) -> bool,
) -> Result<Vec<Candidate>, String> {
    let servers = scan_codex(text).map_err(|()| UNSUPPORTED_TOML.to_string())?;
    let mut candidates = Vec::new();
    for raw in servers.into_values() {
        let Some(command) = raw.command else {
            continue;
        };
        if raw.has_url || raw.enabled == Some(false) || !is_candidate(&command) {
            continue;
        }
        let args = match raw.args {
            None => Vec::new(),
            Some(Val::Strings(items)) => items,
            Some(_) => {
                return Err("ゲートウェイ項目の args が文字列の配列ではありません".to_string());
            }
        };
        let mut env = BTreeMap::new();
        for (key, value) in raw.env {
            let Val::Str(value) = value else {
                return Err("ゲートウェイ項目の env が文字列の組ではありません".to_string());
            };
            env.insert(key, value);
        }
        candidates.push(Candidate { command, args, env });
    }
    Ok(candidates)
}

fn is_bare_key_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || c == '-'
}

fn skip_inline_space(text: &str) -> &str {
    text.trim_start_matches([' ', '\t'])
}

/// 基本文字列（先頭の `"` の次から。1 行だけ）を読む。(値, 残り)
fn parse_basic_string(rest: &str) -> Option<(String, &str)> {
    let mut out = String::new();
    let mut chars = rest.char_indices();
    while let Some((i, c)) = chars.next() {
        match c {
            '"' => return Some((out, &rest[i + 1..])),
            '\n' => return None,
            '\\' => {
                let (_, e) = chars.next()?;
                match e {
                    '\\' => out.push('\\'),
                    '"' => out.push('"'),
                    'n' => out.push('\n'),
                    't' => out.push('\t'),
                    'r' => out.push('\r'),
                    'b' => out.push('\u{8}'),
                    'f' => out.push('\u{c}'),
                    'e' => out.push('\u{1b}'),
                    'u' | 'U' => {
                        let width = if e == 'u' { 4 } else { 8 };
                        let mut code = 0u32;
                        for _ in 0..width {
                            code = code.checked_mul(16)? + chars.next()?.1.to_digit(16)?;
                        }
                        out.push(char::from_u32(code)?);
                    }
                    _ => return None,
                }
            }
            _ => out.push(c),
        }
    }
    None
}

/// リテラル文字列（先頭の `'` の次から。1 行だけ）を読む。(値, 残り)
fn parse_literal_string(rest: &str) -> Option<(String, &str)> {
    let end = rest.find(['\'', '\n'])?;
    rest[end..]
        .starts_with('\'')
        .then(|| (rest[..end].to_owned(), &rest[end + 1..]))
}

fn parse_string(text: &str) -> Option<(String, &str)> {
    if let Some(rest) = text.strip_prefix('"') {
        parse_basic_string(rest)
    } else if let Some(rest) = text.strip_prefix('\'') {
        parse_literal_string(rest)
    } else {
        None
    }
}

/// ドット区切りのキー（裸のキー・引用符つきのキー）を読む。(キーの並び, 残り)
fn parse_key_path(text: &str) -> Option<(Vec<String>, &str)> {
    let mut keys = Vec::new();
    let mut rest = skip_inline_space(text);
    loop {
        let (key, after) = if rest.starts_with(['"', '\'']) {
            parse_string(rest)?
        } else {
            let end = rest
                .find(|c: char| !is_bare_key_char(c))
                .unwrap_or(rest.len());
            if end == 0 {
                return None;
            }
            (rest[..end].to_owned(), &rest[end..])
        };
        keys.push(key);
        rest = skip_inline_space(after);
        match rest.strip_prefix('.') {
            Some(next) => rest = skip_inline_space(next),
            None => return Some((keys, rest)),
        }
    }
}

fn only_comment_left(rest: &str) -> bool {
    let rest = rest.trim();
    rest.is_empty() || rest.starts_with('#')
}

/// テーブルの見出し行（`[...]`）を解釈する。`mcp_servers` に関わる対応外の形は Err
fn parse_header(line: &str) -> Result<Section, ()> {
    let array_table = line.starts_with("[[");
    let body = &line[if array_table { 2 } else { 1 }..];
    let parsed = parse_key_path(body).and_then(|(keys, rest)| {
        let rest = rest.strip_prefix(']')?;
        let rest = if array_table {
            rest.strip_prefix(']')?
        } else {
            rest
        };
        only_comment_left(rest).then_some(keys)
    });
    let Some(keys) = parsed else {
        return if line.contains("mcp_servers") {
            Err(())
        } else {
            Ok(Section::Other)
        };
    };
    if keys.first().map(String::as_str) != Some("mcp_servers") {
        return Ok(Section::Other);
    }
    match keys.as_slice() {
        [_, name] if !array_table => Ok(Section::Server(name.clone())),
        [_, name, env] if !array_table && env == "env" => Ok(Section::ServerEnv(name.clone())),
        _ => Err(()),
    }
}

/// 文字列全体を前から読む走査器（複数行の文字列・配列・インラインテーブルを閉じるまで進める）
struct Scanner<'a> {
    text: &'a str,
    pos: usize,
}

impl<'a> Scanner<'a> {
    fn rest(&self) -> &'a str {
        &self.text[self.pos..]
    }

    fn peek(&self) -> Option<char> {
        self.rest().chars().next()
    }

    fn bump(&mut self) {
        if let Some(c) = self.peek() {
            self.pos += c.len_utf8();
        }
    }

    fn set_rest(&mut self, rest: &str) {
        self.pos = self.text.len() - rest.len();
    }

    fn skip_inline_space(&mut self) {
        let rest = skip_inline_space(self.rest());
        self.set_rest(rest);
    }

    fn skip_comment(&mut self) {
        if self.peek() == Some('#') {
            let rest = self.rest();
            let end = rest.find('\n').unwrap_or(rest.len());
            self.pos += end;
        }
    }

    /// 空白・改行・コメントを読み飛ばす。改行を越えたら true
    fn skip_blank(&mut self) -> bool {
        let mut crossed = false;
        while let Some(c) = self.peek() {
            if c == '#' {
                self.skip_comment();
            } else if c.is_whitespace() {
                crossed |= c == '\n';
                self.bump();
            } else {
                break;
            }
        }
        crossed
    }

    fn take_line(&mut self) -> &'a str {
        let rest = self.rest();
        let end = rest.find('\n').unwrap_or(rest.len());
        self.pos += end;
        &rest[..end]
    }

    /// 複数行の文字列を閉じるまで読み飛ばす（開きの 3 連続の引用符の後から）
    fn skip_multiline_string(&mut self, quote: char) -> Result<(), ()> {
        let closing = quote.to_string().repeat(3);
        loop {
            let rest = self.rest();
            if rest.starts_with(&closing) {
                self.pos += 3;
                // 閉じの直前に引用符が 1〜2 個続く書き方（`""""`）
                for _ in 0..2 {
                    if self.peek() == Some(quote) {
                        self.bump();
                    }
                }
                return Ok(());
            }
            match self.peek() {
                None => return Err(()),
                Some('\\') if quote == '"' => {
                    self.bump();
                    self.bump();
                }
                Some(_) => self.bump(),
            }
        }
    }

    /// `{` の次からインラインテーブルを閉じるまで読み飛ばす
    fn skip_inline_table(&mut self) -> Result<(), ()> {
        let mut depth = 1usize;
        while depth > 0 {
            let rest = self.rest();
            match self.peek().ok_or(())? {
                '{' => {
                    depth += 1;
                    self.bump();
                }
                '}' => {
                    depth -= 1;
                    self.bump();
                }
                '#' => self.skip_comment(),
                quote @ ('"' | '\'') => {
                    if rest.starts_with(&quote.to_string().repeat(3)) {
                        self.pos += 3;
                        self.skip_multiline_string(quote)?;
                    } else {
                        let (_, after) = parse_string(rest).ok_or(())?;
                        self.set_rest(after);
                    }
                }
                _ => self.bump(),
            }
        }
        Ok(())
    }

    /// 値を読む。(値, 複数行の文字列・複数行の配列・インラインテーブルを含むか)
    fn read_value(&mut self) -> Result<(Val, bool), ()> {
        let rest = self.rest();
        for quote in ['"', '\''] {
            if rest.starts_with(&quote.to_string().repeat(3)) {
                self.pos += 3;
                self.skip_multiline_string(quote)?;
                return Ok((Val::Other, true));
            }
        }
        match self.peek().ok_or(())? {
            '"' | '\'' => {
                let (value, after) = parse_string(rest).ok_or(())?;
                self.set_rest(after);
                Ok((Val::Str(value), false))
            }
            '[' => {
                self.bump();
                self.read_array()
            }
            '{' => {
                self.bump();
                self.skip_inline_table()?;
                Ok((Val::Other, true))
            }
            _ => {
                let end = rest
                    .find(|c: char| c.is_whitespace() || matches!(c, '#' | ',' | ']' | '}'))
                    .unwrap_or(rest.len());
                let value = match &rest[..end] {
                    "" => return Err(()),
                    "true" => Val::Bool(true),
                    "false" => Val::Bool(false),
                    _ => Val::Other,
                };
                self.pos += end;
                Ok((value, false))
            }
        }
    }

    /// `[` の次から配列を閉じるまで読む
    fn read_array(&mut self) -> Result<(Val, bool), ()> {
        let mut items = Vec::new();
        let mut only_strings = true;
        let mut complex = false;
        loop {
            complex |= self.skip_blank();
            if self.peek() == Some(']') {
                self.bump();
                let value = if only_strings {
                    Val::Strings(items)
                } else {
                    Val::Other
                };
                return Ok((value, complex));
            }
            let (value, element_complex) = self.read_value()?;
            complex |= element_complex;
            match value {
                Val::Str(s) => items.push(s),
                _ => only_strings = false,
            }
            complex |= self.skip_blank();
            match self.peek() {
                Some(',') => self.bump(),
                Some(']') => {}
                _ => return Err(()),
            }
        }
    }

    fn end_of_statement(&mut self) -> Result<(), ()> {
        self.skip_inline_space();
        self.skip_comment();
        match self.peek() {
            None | Some('\n' | '\r') => Ok(()),
            Some(_) => Err(()),
        }
    }
}

/// `mcp_servers` に関わる節だけを集める。対応していない書き方は Err
fn scan_codex(text: &str) -> Result<BTreeMap<String, RawServer>, ()> {
    let mut scanner = Scanner {
        text: text.trim_start_matches('\u{feff}'),
        pos: 0,
    };
    let mut servers: BTreeMap<String, RawServer> = BTreeMap::new();
    let mut section = Section::Root;
    loop {
        scanner.skip_blank();
        if scanner.peek().is_none() {
            return Ok(servers);
        }
        if scanner.peek() == Some('[') {
            section = parse_header(scanner.take_line())?;
            continue;
        }
        let (keys, after) = parse_key_path(scanner.rest()).ok_or(())?;
        scanner.set_rest(after);
        let Some(after_equals) = scanner.rest().strip_prefix('=') else {
            return Err(());
        };
        scanner.set_rest(after_equals);
        scanner.skip_inline_space();
        let (value, complex) = scanner.read_value()?;
        scanner.end_of_statement()?;
        apply_assignment(&mut servers, &section, &keys, value, complex)?;
    }
}

fn apply_assignment(
    servers: &mut BTreeMap<String, RawServer>,
    section: &Section,
    keys: &[String],
    value: Val,
    complex: bool,
) -> Result<(), ()> {
    let (name, in_env) = match section {
        Section::Root => {
            return if keys.first().map(String::as_str) == Some("mcp_servers") {
                Err(())
            } else {
                Ok(())
            };
        }
        Section::Other => return Ok(()),
        Section::Server(name) => (name, false),
        Section::ServerEnv(name) => (name, true),
    };
    let [key] = keys else {
        return Err(());
    };
    if complex {
        return Err(());
    }
    let server = servers.entry(name.clone()).or_default();
    if in_env {
        server.env.insert(key.clone(), value);
        return Ok(());
    }
    match (key.as_str(), value) {
        ("command", Val::Str(s)) => server.command = Some(s),
        ("enabled", Val::Bool(b)) => server.enabled = Some(b),
        ("url", _) => server.has_url = true,
        ("args", value) => server.args = Some(value),
        _ => {}
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// registry
// ---------------------------------------------------------------------------

/// OS ごとの設定フォルダー（Toolport の `dirs::config_dir()` 相当）。決められなければ None。
/// Windows は `%APPDATA%`、macOS は `<ホーム>/Library/Application Support`、Linux は絶対パスの
/// `XDG_CONFIG_HOME`（無ければ `<ホーム>/.config`）
fn config_base(env: &Env) -> Option<String> {
    let os = env.os;
    let home = || env.home.as_deref().filter(|home| is_absolute(os, home));
    match os {
        Os::Windows => env
            .appdata
            .as_deref()
            .filter(|appdata| is_absolute(os, appdata))
            .map(str::to_owned),
        Os::MacOs => Some(join(
            os,
            &join(os, home()?, "Library"),
            "Application Support",
        )),
        Os::Linux => match non_empty(&env.vars, "XDG_CONFIG_HOME").filter(|v| is_absolute(os, v)) {
            Some(xdg) => Some(xdg.to_owned()),
            None => Some(join(os, home()?, ".config")),
        },
        Os::Other => None,
    }
}

/// registry.json の場所を決める（ゲートウェイ項目の env → プロセスの環境変数 → OS ごとの既定）。R7
fn resolve_registry_path(
    gateway_env: &BTreeMap<String, String>,
    env: &Env,
) -> Result<String, String> {
    let has_conduit =
        |map: &BTreeMap<String, String>| CONDUIT_VARS.iter().any(|name| map.contains_key(*name));
    if has_conduit(gateway_env) || has_conduit(&env.vars) {
        return Err("Toolport ではなく Conduit の環境変数があります".to_string());
    }
    let os = env.os;
    let located = |value: &str, is_dir: bool| {
        if is_dir {
            join(os, value, "registry.json")
        } else {
            value.to_owned()
        }
    };
    let candidates = [("TOOLPORT_REGISTRY", false), ("TOOLPORT_DATA_DIR", true)];
    for (key, is_dir) in candidates {
        if let Some(value) = non_empty(gateway_env, key) {
            return if is_absolute(os, value) {
                Ok(located(value, is_dir))
            } else {
                Err("ゲートウェイの env の Toolport の場所が相対パスです".to_string())
            };
        }
    }
    for (key, is_dir) in candidates {
        if let Some(value) = non_empty(&env.vars, key).filter(|v| is_absolute(os, v)) {
            return Ok(located(value, is_dir));
        }
    }
    let base = config_base(env)
        .ok_or_else(|| "Toolport の registry の既定の場所を決められません".to_string())?;
    let default = join(os, &join(os, &base, "Toolport"), "registry.json");
    if env.files.exists(&default) {
        Ok(default)
    } else if env
        .files
        .exists(&join(os, &join(os, &base, "Conduit"), "registry.json"))
    {
        Err("Toolport の registry が無く、Conduit の registry だけがあります".to_string())
    } else {
        Err("Toolport の registry が見つかりません".to_string())
    }
}

/// registry を読む（R8: `version` が整数 3、`servers`・`profiles` が配列）
fn load_registry(env: &Env, path: &str) -> Result<Value, String> {
    let bytes = env
        .files
        .read(path)
        .map_err(|e| format!("registry を読めません（{}）", e.kind()))?;
    let registry =
        json_from(&bytes).ok_or_else(|| "registry の JSON が壊れています".to_string())?;
    if registry.get("version").and_then(Value::as_i64) != Some(3) {
        return Err("registry の version が整数の 3 ではありません".to_string());
    }
    if !registry.get("servers").is_some_and(Value::is_array) {
        return Err("registry の servers が配列ではありません".to_string());
    }
    if !registry.get("profiles").is_some_and(Value::is_array) {
        return Err("registry の profiles が配列ではありません".to_string());
    }
    Ok(registry)
}

/// R9: `clientScopes` が無い、または `clientScopes[<ID>]` が無いか空文字のときだけ通す
fn check_client_scope(registry: &Value, client: ClientId) -> Result<(), String> {
    let Some(scopes) = registry.get("clientScopes") else {
        return Ok(());
    };
    let scopes = scopes
        .as_object()
        .ok_or_else(|| "clientScopes がオブジェクトではありません".to_string())?;
    match scopes.get(client.as_str()) {
        None => Ok(()),
        Some(Value::String(s)) if s.is_empty() => Ok(()),
        Some(_) => Err("クライアントに範囲（clientScopes）が設定されています".to_string()),
    }
}

/// 名前（`command` のファイル名）と `args` がこの製品を指すサーバーなら (id, command)
fn name_args_match<'a>(product: &Product, server: &'a Value) -> Option<(&'a str, &'a str)> {
    let command = server.get("command")?.as_str()?;
    let id = server.get("id")?.as_str()?;
    let lower = file_name_of(command).to_lowercase();
    let stem = lower.strip_suffix(".exe").unwrap_or(&lower);
    let args = server.get("args")?.as_array()?;
    let matches = stem == product.binary_stem
        && args.iter().all(Value::is_string)
        && args.iter().any(|a| a.as_str() == Some(product.mode_arg));
    matches.then_some((id, command))
}

fn find_profile<'a>(profiles: &'a [Value], key: &str) -> Option<&'a Value> {
    let by = |field: &str| {
        profiles
            .iter()
            .find(|p| p.get(field).and_then(Value::as_str) == Some(key))
    };
    by("id").or_else(|| by("name"))
}

/// R10: 使われるプロファイルの `enabledServerIds`（ゲートウェイの env → プロセスの `TOOLPORT_PROFILE`
/// があればそれだけ、なければ `activeProfileId` と `folderProfiles[].profile` の全部）
fn selected_enabled_ids<'a>(
    registry: &'a Value,
    gateway_env: &BTreeMap<String, String>,
    env: &Env,
) -> Result<Vec<Vec<&'a str>>, String> {
    let mut keys: Vec<String> = Vec::new();
    if let Some(key) =
        non_empty(gateway_env, "TOOLPORT_PROFILE").or(non_empty(&env.vars, "TOOLPORT_PROFILE"))
    {
        keys.push(key.to_owned());
    } else {
        match registry.get("activeProfileId") {
            None => {}
            Some(Value::String(active)) => {
                if !active.is_empty() {
                    keys.push(active.clone());
                }
            }
            Some(_) => return Err("activeProfileId が文字列ではありません".to_string()),
        }
        match registry.get("folderProfiles") {
            None => {}
            Some(Value::Array(items)) => {
                for item in items {
                    let key = item
                        .get("profile")
                        .and_then(Value::as_str)
                        .ok_or_else(|| "folderProfiles の profile を読めません".to_string())?;
                    keys.push(key.to_owned());
                }
            }
            Some(_) => return Err("folderProfiles が配列ではありません".to_string()),
        }
    }
    if keys.is_empty() {
        return Err("使われるプロファイルを決められません".to_string());
    }
    let profiles = registry["profiles"]
        .as_array()
        .map_or(&[][..], Vec::as_slice);
    keys.iter()
        .map(|key| {
            let profile = find_profile(profiles, key)
                .ok_or_else(|| "使われるプロファイルを registry で引けません".to_string())?;
            profile
                .get("enabledServerIds")
                .and_then(Value::as_array)
                .and_then(|ids| ids.iter().map(Value::as_str).collect::<Option<Vec<_>>>())
                .ok_or_else(|| "プロファイルの enabledServerIds を読めません".to_string())
        })
        .collect()
}

/// R11・R13: registry の内容から、この製品が提供されているかを決める
fn evaluate(
    product: &Product,
    client: ClientId,
    registry: &Value,
    gateway_env: &BTreeMap<String, String>,
    env: &Env,
    own_executable: &str,
) -> Result<Detection, String> {
    check_client_scope(registry, client)?;
    let named: Vec<(&str, &str)> = registry["servers"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|s| {
            s.get("transport").and_then(Value::as_str) == Some("stdio")
                && s.get("enabled") == Some(&Value::Bool(true))
        })
        .filter_map(|s| name_args_match(product, s))
        .collect();
    if named.is_empty() {
        return Ok(Detection::NotServed);
    }
    let enabled_sets = selected_enabled_ids(registry, gateway_env, env)?;
    let mut missing_executable = false;
    let mut elsewhere: Option<Detection> = None;
    for (id, command) in named {
        if !enabled_sets.iter().all(|ids| ids.contains(&id)) {
            continue;
        }
        if !existing_absolute_file(env, command) {
            missing_executable = true;
        } else if same_executable(env, own_executable, command) {
            // 自分と同じ実体があれば、並び順に関係なく Served（R13）
            return Ok(Detection::Served {
                server_id: id.to_owned(),
                command: command.to_owned(),
            });
        } else if elsewhere.is_none() {
            elsewhere = Some(Detection::ServedElsewhere {
                server_id: id.to_owned(),
                command: command.to_owned(),
            });
        }
    }
    // 別の実行ファイルで提供中 → 実行ファイルが無いだけ（直接登録に戻す側の解釈）→ 提供されていない
    Ok(elsewhere.unwrap_or(if missing_executable {
        Detection::NotConnected
    } else {
        Detection::NotServed
    }))
}

/// R13: 2 つの実行ファイルが同じ実体か。両側を `canonical`（失敗した側は元の文字列）にしてから、
/// `Env::os` の規則で正規化して比べる。canonicalize の失敗を `Unknown` にしない（直接登録に進んで二重に
/// 起動するため）
fn same_executable(env: &Env, own: &str, other: &str) -> bool {
    let resolve = |path: &str| {
        let canonical = env.files.canonical(path);
        normalize_command(env.os, canonical.as_deref().unwrap_or(path))
    };
    resolve(own) == resolve(other)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::collections::BTreeSet;

    const HOME: &str = r"C:\Users\u";
    const APPDATA: &str = r"C:\Users\u\AppData\Roaming";
    const CLAUDE_JSON: &str = r"C:\Users\u\.claude.json";
    const CODEX_TOML: &str = r"C:\Users\u\.codex\config.toml";
    const GATEWAY: &str = r"C:\tp\toolport-gateway.exe";
    const REGISTRY: &str = r"C:\data\registry.json";
    const DEFAULT_REGISTRY: &str = r"C:\Users\u\AppData\Roaming\Toolport\registry.json";
    const CONDUIT_REGISTRY_FILE: &str = r"C:\Users\u\AppData\Roaming\Conduit\registry.json";
    const PRODUCT_EXE: &str = r"C:\app\current\edictora.exe";
    const LINUX_HOME: &str = "/home/u";
    const MAC_HOME: &str = "/Users/u";
    const UNIX_GATEWAY: &str = "/opt/tp/toolport-gateway";
    const UNIX_PRODUCT_EXE: &str = "/opt/app/edictora";
    const UNIX_REGISTRY: &str = "/data/registry.json";
    const MAC_DEFAULT_REGISTRY: &str =
        "/Users/u/Library/Application Support/Toolport/registry.json";
    const LINUX_DEFAULT_REGISTRY: &str = "/home/u/.config/Toolport/registry.json";
    const PRODUCT: Product = Product {
        binary_stem: "edictora",
        mode_arg: "mcp",
    };

    // 失敗の理由（呼び出し側のログに出る文言。秘密値は含まない）
    const NO_HOME: &str = "ホームフォルダーを決められません";
    const CLAUDE_BROKEN: &str = "Claude Code の設定の JSON が壊れています";
    const SERVERS_NOT_OBJECT: &str = "mcpServers がオブジェクトではありません";
    const TYPE_NOT_STRING: &str = "ゲートウェイ項目の type が文字列ではありません";
    const ARGS_NOT_STRINGS: &str = "ゲートウェイ項目の args が文字列の配列ではありません";
    const ENV_NOT_STRINGS: &str = "ゲートウェイ項目の env が文字列の組ではありません";
    const CODEX_NOT_UTF8: &str = "Codex の設定が UTF-8 ではありません";
    const GATEWAY_HAS_ARGS: &str = "ゲートウェイに引数が指定されています";
    const ENV_MISMATCH: &str = "複数のゲートウェイ項目で env が食い違っています";
    const CONDUIT_VARS_FOUND: &str = "Toolport ではなく Conduit の環境変数があります";
    const RELATIVE_LOCATION: &str = "ゲートウェイの env の Toolport の場所が相対パスです";
    const NO_DEFAULT_LOCATION: &str = "Toolport の registry の既定の場所を決められません";
    const CONDUIT_ONLY: &str = "Toolport の registry が無く、Conduit の registry だけがあります";
    const NO_REGISTRY: &str = "Toolport の registry が見つかりません";
    const REGISTRY_UNREADABLE: &str = "registry を読めません（permission denied）";
    const REGISTRY_BROKEN: &str = "registry の JSON が壊れています";
    const BAD_VERSION: &str = "registry の version が整数の 3 ではありません";
    const BAD_SERVERS: &str = "registry の servers が配列ではありません";
    const BAD_PROFILES: &str = "registry の profiles が配列ではありません";
    const SCOPES_NOT_OBJECT: &str = "clientScopes がオブジェクトではありません";
    const SCOPED: &str = "クライアントに範囲（clientScopes）が設定されています";
    const ACTIVE_NOT_STRING: &str = "activeProfileId が文字列ではありません";
    const FOLDERS_NOT_ARRAY: &str = "folderProfiles が配列ではありません";
    const FOLDER_WITHOUT_PROFILE: &str = "folderProfiles の profile を読めません";
    const NO_PROFILE: &str = "使われるプロファイルを決められません";
    const PROFILE_NOT_FOUND: &str = "使われるプロファイルを registry で引けません";
    const BAD_ENABLED_IDS: &str = "プロファイルの enabledServerIds を読めません";

    fn key(path: &str) -> String {
        path.replace('/', "\\").to_lowercase()
    }

    /// OS ごとの照合用の鍵（Windows は大小を区別せず `/` を `\` に、Unix はそのまま）
    fn os_key(os: Os, path: &str) -> String {
        if os == Os::Windows {
            key(path)
        } else {
            path.to_string()
        }
    }

    struct FakeFiles {
        os: Os,
        files: BTreeMap<String, Vec<u8>>,
        unreadable: BTreeSet<String>,
        /// 別名の表（鍵は `os_key`）。値は実体のパス
        aliases: BTreeMap<String, String>,
        /// 存在しても canonicalize に失敗するパス（鍵は `os_key`）
        uncanonical: BTreeSet<String>,
    }

    impl Files for FakeFiles {
        fn exists(&self, path: &str) -> bool {
            self.files.contains_key(&os_key(self.os, path))
        }

        fn canonical(&self, path: &str) -> Option<String> {
            let k = os_key(self.os, path);
            if self.uncanonical.contains(&k) {
                return None;
            }
            match self.aliases.get(&k) {
                Some(real) => Some(real.clone()),
                None => self.exists(path).then(|| path.to_owned()),
            }
        }

        fn read(&self, path: &str) -> io::Result<Vec<u8>> {
            let k = os_key(self.os, path);
            if self.unreadable.contains(&k) {
                return Err(io::Error::new(io::ErrorKind::PermissionDenied, "denied"));
            }
            self.files
                .get(&k)
                .cloned()
                .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "missing"))
        }
    }

    struct PanicFiles;

    impl Files for PanicFiles {
        fn exists(&self, _: &str) -> bool {
            panic!("読んではいけない")
        }

        fn read(&self, _: &str) -> io::Result<Vec<u8>> {
            panic!("読んではいけない")
        }

        fn canonical(&self, _: &str) -> Option<String> {
            panic!("読んではいけない")
        }
    }

    fn registry() -> Value {
        json!({
            "version": 3,
            "activeProfileId": "p1",
            "profiles": [{"id": "p1", "name": "Default", "enabledServerIds": ["s1"]}],
            "servers": [{
                "id": "s1", "transport": "stdio", "command": PRODUCT_EXE,
                "args": ["mcp"], "enabled": true, "env": {"SECRET": "hunter2"}
            }]
        })
    }

    /// 標準の registry を `edit` で書き換えた値
    fn edited(edit: impl FnOnce(&mut Value)) -> Value {
        let mut value = registry();
        edit(&mut value);
        value
    }

    fn gateway_entry() -> Value {
        json!({"type": "stdio", "command": GATEWAY, "args": [],
               "env": {"TOOLPORT_REGISTRY": REGISTRY}})
    }

    const CODEX_GATEWAY: &str = "[mcp_servers.toolport]\ncommand = 'C:\\tp\\toolport-gateway.exe'\nargs = []\n[mcp_servers.toolport.env]\nTOOLPORT_REGISTRY = 'C:\\data\\registry.json'\n";

    struct World {
        files: BTreeMap<String, Vec<u8>>,
        unreadable: BTreeSet<String>,
        vars: BTreeMap<String, String>,
        home: Option<String>,
        os: Os,
        /// 自分の実行ファイル（`detect` に渡す）
        own: String,
        aliases: BTreeMap<String, String>,
        uncanonical: BTreeSet<String>,
    }

    impl World {
        /// Claude Code がゲートウェイにつながり、registry が製品を提供している標準の状態
        fn new() -> World {
            let mut world = World {
                files: BTreeMap::new(),
                unreadable: BTreeSet::new(),
                vars: BTreeMap::new(),
                home: Some(HOME.to_string()),
                os: Os::Windows,
                own: PRODUCT_EXE.to_string(),
                aliases: BTreeMap::new(),
                uncanonical: BTreeSet::new(),
            };
            world.put(GATEWAY, "");
            world.put(PRODUCT_EXE, "");
            world.put_json(
                CLAUDE_JSON,
                &json!({"mcpServers": {"toolport": gateway_entry()}}),
            );
            world.put_json(REGISTRY, &registry());
            world
        }

        /// macOS・Linux の標準の状態（Claude Code がゲートウェイにつながり、registry が製品を提供している）。
        /// ゲートウェイの env が registry を指すので、既定の場所には何も置かない
        fn unix(os: Os) -> World {
            let home = if os == Os::MacOs {
                MAC_HOME
            } else {
                LINUX_HOME
            };
            let mut world = World {
                files: BTreeMap::new(),
                unreadable: BTreeSet::new(),
                vars: BTreeMap::new(),
                home: Some(home.to_string()),
                os,
                own: UNIX_PRODUCT_EXE.to_string(),
                aliases: BTreeMap::new(),
                uncanonical: BTreeSet::new(),
            };
            world.put(UNIX_GATEWAY, "");
            world.put(UNIX_PRODUCT_EXE, "");
            world.put_json(
                &format!("{home}/.claude.json"),
                &json!({"mcpServers": {"toolport": {
                    "type": "stdio", "command": UNIX_GATEWAY, "args": [],
                    "env": {"TOOLPORT_REGISTRY": UNIX_REGISTRY}
                }}}),
            );
            let mut value = registry();
            value["servers"][0]["command"] = json!(UNIX_PRODUCT_EXE);
            world.put_json(UNIX_REGISTRY, &value);
            world
        }

        /// Unix の registry を書き換えて置く
        fn registry_unix(&mut self, edit: impl FnOnce(&mut Value)) {
            let mut value = registry();
            value["servers"][0]["command"] = json!(UNIX_PRODUCT_EXE);
            edit(&mut value);
            self.put_json(UNIX_REGISTRY, &value);
        }

        /// Unix の Claude Code の設定のゲートウェイ項目を `command` だけ差し替えて置く
        fn gateway_unix(&mut self, command: &str) {
            let home = self.home.clone().expect("home");
            self.put_json(
                &format!("{home}/.claude.json"),
                &json!({"mcpServers": {"toolport": {
                    "type": "stdio", "command": command, "args": [],
                    "env": {"TOOLPORT_REGISTRY": UNIX_REGISTRY}
                }}}),
            );
        }

        /// ゲートウェイの env を空にし、registry を既定の場所だけに置く
        fn unix_default_registry(&mut self, default_path: &str) {
            let home = self.home.clone().expect("home");
            self.put_json(
                &format!("{home}/.claude.json"),
                &json!({"mcpServers": {"toolport": {"command": UNIX_GATEWAY, "env": {}}}}),
            );
            self.remove(UNIX_REGISTRY);
            let mut value = registry();
            value["servers"][0]["command"] = json!(UNIX_PRODUCT_EXE);
            self.put_json(default_path, &value);
        }

        fn put(&mut self, path: &str, text: &str) {
            self.files
                .insert(os_key(self.os, path), text.as_bytes().to_vec());
        }

        fn put_json(&mut self, path: &str, value: &Value) {
            self.put(path, &value.to_string());
        }

        fn var(&mut self, name: &str, value: &str) {
            self.vars.insert(name.to_string(), value.to_string());
        }

        fn remove(&mut self, path: &str) {
            self.files.remove(&os_key(self.os, path));
        }

        fn env(&self) -> Env {
            Env {
                os: self.os,
                home: self.home.clone(),
                appdata: (self.os == Os::Windows).then(|| APPDATA.to_string()),
                vars: self.vars.clone(),
                files: Box::new(FakeFiles {
                    os: self.os,
                    files: self.files.clone(),
                    unreadable: self.unreadable.clone(),
                    aliases: self.aliases.clone(),
                    uncanonical: self.uncanonical.clone(),
                }),
            }
        }

        fn detect(&self) -> Detection {
            detect(&PRODUCT, ClientId::ClaudeCode, &self.env(), &self.own)
        }

        fn detect_codex(&self) -> Detection {
            detect(&PRODUCT, ClientId::Codex, &self.env(), &self.own)
        }

        /// registry を書き換えて置く
        fn registry(&mut self, edit: impl FnOnce(&mut Value)) {
            let mut value = registry();
            edit(&mut value);
            self.put_json(REGISTRY, &value);
        }

        /// ゲートウェイ項目を書き換えて置く
        fn gateway(&mut self, edit: impl FnOnce(&mut Value)) {
            let mut entry = gateway_entry();
            edit(&mut entry);
            self.put_json(CLAUDE_JSON, &json!({"mcpServers": {"toolport": entry}}));
        }

        fn codex(&mut self, toml: &str) {
            self.put(CODEX_TOML, toml);
        }
    }

    fn served() -> Detection {
        Detection::Served {
            server_id: "s1".to_string(),
            command: PRODUCT_EXE.to_string(),
        }
    }

    fn unix_served() -> Detection {
        Detection::Served {
            server_id: "s1".to_string(),
            command: UNIX_PRODUCT_EXE.to_string(),
        }
    }

    fn elsewhere(command: &str) -> Detection {
        Detection::ServedElsewhere {
            server_id: "s1".to_string(),
            command: command.to_string(),
        }
    }

    fn unknown(reason: &str) -> Detection {
        Detection::Unknown(reason.to_string())
    }

    fn cand(command: &str, args: &[&str], env: &[(&str, &str)]) -> Candidate {
        Candidate {
            command: command.to_string(),
            args: args.iter().map(|a| a.to_string()).collect(),
            env: env
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
        }
    }

    fn owned(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    /// 自分（PRODUCT_EXE）と他者の 2 つを有効にした registry を、`own_first` の順で置く
    fn two_servers(w: &mut World, other: &str, own_first: bool) {
        let own = json!({"id": "s1", "transport": "stdio", "command": PRODUCT_EXE, "args": ["mcp"], "enabled": true});
        let theirs = json!({"id": "s2", "transport": "stdio", "command": other, "args": ["mcp"], "enabled": true});
        w.registry(|r| {
            r["servers"] = if own_first {
                json!([own, theirs])
            } else {
                json!([theirs, own])
            };
            r["profiles"][0]["enabledServerIds"] = json!(["s1", "s2"]);
        });
    }

    // -----------------------------------------------------------------------
    // detect（クライアントの設定 → registry → 判定の全体。結果ごとに 1 つ、失敗の理由ごとに 1 つ）
    // -----------------------------------------------------------------------
    mod detect {
        use super::*;

        mod environment {
            use super::*;

            #[test]
            fn 標準の状態ではservedになる() {
                assert_eq!(World::new().detect(), served());
            }

            #[test]
            fn r1_対応外のosのclaude_codeは何も読まずunknown() {
                let env = Env {
                    os: Os::Other,
                    home: Some(HOME.to_string()),
                    appdata: None,
                    vars: BTreeMap::new(),
                    files: Box::new(PanicFiles),
                };
                assert_eq!(
                    detect(&PRODUCT, ClientId::ClaudeCode, &env, PRODUCT_EXE),
                    unknown("unsupported-os")
                );
            }

            #[test]
            fn r1_対応外のosのcodexは何も読まずunknown() {
                let env = Env {
                    os: Os::Other,
                    home: Some(HOME.to_string()),
                    appdata: None,
                    vars: BTreeMap::new(),
                    files: Box::new(PanicFiles),
                };
                assert_eq!(
                    detect(&PRODUCT, ClientId::Codex, &env, PRODUCT_EXE),
                    unknown("unsupported-os")
                );
            }

            #[test]
            fn r1_macosでも判定する() {
                assert_eq!(World::unix(Os::MacOs).detect(), unix_served());
            }

            #[test]
            fn r1_linuxでも判定する() {
                assert_eq!(World::unix(Os::Linux).detect(), unix_served());
            }

            #[test]
            fn r2_windowsでホームが無い() {
                let mut w = World::new();
                w.home = None;
                assert_eq!(w.detect(), unknown(NO_HOME));
            }

            #[test]
            fn r2_windowsでホームが相対パス() {
                let mut w = World::new();
                w.home = Some("relative".to_string());
                assert_eq!(w.detect(), unknown(NO_HOME));
            }

            #[test]
            fn r2_unixでホームが無い() {
                let mut w = World::unix(Os::Linux);
                w.home = None;
                assert_eq!(w.detect(), unknown(NO_HOME));
            }

            #[test]
            fn r2_unixでホームが相対パス() {
                let mut w = World::unix(Os::MacOs);
                w.home = Some("relative".to_string());
                assert_eq!(w.detect(), unknown(NO_HOME));
            }

            #[test]
            fn r2_unixでホームがwindows形式のパス() {
                let mut w = World::unix(Os::Linux);
                w.home = Some(HOME.to_string());
                assert_eq!(w.detect(), unknown(NO_HOME));
            }
        }

        mod client_config {
            use super::*;

            #[test]
            fn r3_設定を読めなければunknown() {
                let mut w = World::new();
                w.unreadable.insert(key(CLAUDE_JSON));
                assert_eq!(
                    w.detect(),
                    unknown("クライアントの設定を読めません（permission denied）")
                );
            }

            #[test]
            fn r3_設定が無ければnotconnected() {
                let mut w = World::new();
                w.remove(CLAUDE_JSON);
                assert_eq!(w.detect(), Detection::NotConnected);
            }

            #[test]
            fn r4_claude_config_dirの絶対パスを使う() {
                let mut w = World::new();
                w.put_json(
                    r"D:\cfg\.claude.json",
                    &json!({"mcpServers": {"toolport": gateway_entry()}}),
                );
                w.remove(CLAUDE_JSON);
                w.var("CLAUDE_CONFIG_DIR", r"D:\cfg");
                assert_eq!(w.detect(), served());
            }

            #[test]
            fn r4_claude_config_dirが無ければホームの設定を使う() {
                let mut w = World::new();
                w.put_json(
                    r"D:\cfg\.claude.json",
                    &json!({"mcpServers": {"toolport": {"command": r"C:\none\x.exe"}}}),
                );
                assert_eq!(w.detect(), served());
            }

            #[test]
            fn r4_claude_config_dirが相対パスなら無視する() {
                let mut w = World::new();
                w.put_json(
                    "cfg/.claude.json",
                    &json!({"mcpServers": {"toolport": {"command": r"C:\none\x.exe"}}}),
                );
                w.var("CLAUDE_CONFIG_DIR", "cfg");
                assert_eq!(w.detect(), served());
            }

            #[test]
            fn r4_unixでclaude_jsonが無い() {
                let mut w = World::unix(Os::Linux);
                w.remove("/home/u/.claude.json");
                assert_eq!(w.detect(), Detection::NotConnected);
            }

            #[test]
            fn r4_unixのclaude_config_dirは末尾の区切りがあっても使う() {
                let mut w = World::unix(Os::MacOs);
                w.put_json(
                    "/cfg/.claude.json",
                    &json!({"mcpServers": {"toolport": {
                        "command": UNIX_GATEWAY, "env": {"TOOLPORT_REGISTRY": UNIX_REGISTRY}
                    }}}),
                );
                w.remove("/Users/u/.claude.json");
                w.var("CLAUDE_CONFIG_DIR", "/cfg/");
                assert_eq!(w.detect(), unix_served());
            }

            #[test]
            fn r4_unixのclaude_config_dirが相対パスなら無視する() {
                let mut w = World::unix(Os::Linux);
                w.remove("/home/u/.claude.json");
                w.put_json(
                    "cfg/.claude.json",
                    &json!({"mcpServers": {"toolport": {"command": UNIX_GATEWAY}}}),
                );
                w.var("CLAUDE_CONFIG_DIR", "cfg");
                assert_eq!(w.detect(), Detection::NotConnected);
            }

            #[test]
            fn r4_unixのclaude_config_dirは大小を区別する() {
                let mut w = World::unix(Os::Linux);
                w.remove("/home/u/.claude.json");
                w.put_json(
                    "/cfg/.claude.json",
                    &json!({"mcpServers": {"toolport": {"command": UNIX_GATEWAY}}}),
                );
                w.var("CLAUDE_CONFIG_DIR", "/CFG");
                assert_eq!(w.detect(), Detection::NotConnected);
            }

            #[test]
            fn r4_ゲートウェイ候補でない項目は形が壊れていても無視する() {
                let mut w = World::new();
                w.put_json(
                    CLAUDE_JSON,
                    &json!({"mcpServers": {
                        "a": {"command": "node", "args": 5, "env": "x", "type": 7},
                        "c": "not an object",
                        "toolport": gateway_entry()
                    }}),
                );
                assert_eq!(w.detect(), served());
            }

            #[test]
            fn r4_ゲートウェイ候補の形が想定外ならunknown() {
                let mut w = World::new();
                w.gateway(|e| e["args"] = json!("x"));
                assert_eq!(w.detect(), unknown(ARGS_NOT_STRINGS));
            }

            #[test]
            fn r4_ゲートウェイ候補のenvの値が文字列でなければ値を含めずunknown() {
                let mut w = World::new();
                w.gateway(|e| e["env"] = json!({"TOOLPORT_REGISTRY": REGISTRY, "TOKEN": 1}));
                assert_eq!(w.detect(), unknown(ENV_NOT_STRINGS));
            }

            #[test]
            fn r4_設定のjsonが壊れていればunknown() {
                let mut w = World::new();
                w.put(CLAUDE_JSON, "{ broken");
                assert_eq!(w.detect(), unknown(CLAUDE_BROKEN));
            }

            #[test]
            fn r4_typeがstdio以外のゲートウェイはつながっていない() {
                let mut w = World::new();
                w.gateway(|e| e["type"] = json!("http"));
                assert_eq!(w.detect(), Detection::NotConnected);
            }

            #[test]
            fn r4_typeの無いゲートウェイはstdioとして扱う() {
                let mut w = World::new();
                w.put_json(
                    CLAUDE_JSON,
                    &json!({"mcpServers": {"toolport": {"command": GATEWAY, "env": {"TOOLPORT_REGISTRY": REGISTRY}}}}),
                );
                assert_eq!(w.detect(), served());
            }

            #[test]
            fn r5_codexのconfig_tomlを読む() {
                let mut w = World::new();
                w.codex(CODEX_GATEWAY);
                assert_eq!(w.detect_codex(), served());
            }

            #[test]
            fn r5_codex_homeの絶対パスを使う() {
                let mut w = World::new();
                w.put(r"D:\ch\config.toml", CODEX_GATEWAY);
                w.var("CODEX_HOME", r"D:\ch");
                assert_eq!(w.detect_codex(), served());
            }

            #[test]
            fn r5_codex_homeが相対パスなら無視する() {
                let mut w = World::new();
                w.put(r"ch\config.toml", CODEX_GATEWAY);
                w.var("CODEX_HOME", "ch");
                assert_eq!(w.detect_codex(), Detection::NotConnected);
            }

            #[test]
            fn r5_codexの設定が無ければnotconnected() {
                assert_eq!(World::new().detect_codex(), Detection::NotConnected);
            }

            #[test]
            fn r5_unixのcodexはホームの設定を読む() {
                let mut w = World::unix(Os::MacOs);
                w.put("/Users/u/.codex/config.toml", &unix_codex_toml());
                assert_eq!(w.detect_codex(), unix_served());
            }

            #[test]
            fn r5_unixのcodex_homeの絶対パスを使う() {
                let mut w = World::unix(Os::Linux);
                w.put("/codex/config.toml", &unix_codex_toml());
                w.var("CODEX_HOME", "/codex");
                assert_eq!(w.detect_codex(), unix_served());
            }

            #[test]
            fn r5_unixのcodex_homeが相対パスなら無視する() {
                let mut w = World::unix(Os::Linux);
                w.put("codex/config.toml", &unix_codex_toml());
                w.var("CODEX_HOME", "codex");
                assert_eq!(w.detect_codex(), Detection::NotConnected);
            }

            fn unix_codex_toml() -> String {
                format!(
                    "[mcp_servers.toolport]\ncommand = '{UNIX_GATEWAY}'\nargs = []\n[mcp_servers.toolport.env]\nTOOLPORT_REGISTRY = '{UNIX_REGISTRY}'\n"
                )
            }

            #[test]
            fn r5_codexの対応外の書き方はunknown() {
                let mut w = World::new();
                w.codex("[mcp_servers]\n");
                assert_eq!(
                    w.detect_codex(),
                    unknown("Codex の設定の mcp_servers に、対応していない書き方があります")
                );
            }

            #[test]
            fn r5_codexの設定がutf8でなければunknown() {
                let mut w = World::new();
                w.files.insert(key(CODEX_TOML), vec![0xFF, 0xFE, 0x00]);
                assert_eq!(w.detect_codex(), unknown(CODEX_NOT_UTF8));
            }

            #[test]
            fn r5_codexのenabledがfalseの項目は候補にしない() {
                let mut w = World::new();
                w.codex(&CODEX_GATEWAY.replace("args = []", "args = []\nenabled = false"));
                assert_eq!(w.detect_codex(), Detection::NotConnected);
            }
        }

        mod gateway_candidates {
            use super::*;

            fn served_with_gateway_named(name: &str) -> Detection {
                let path = format!(r"C:\tp\{name}");
                let mut w = World::new();
                w.put(&path, "");
                w.put_json(
                    CLAUDE_JSON,
                    &json!({"mcpServers": {"x": {"command": path, "env": {"TOOLPORT_REGISTRY": REGISTRY}}}}),
                );
                w.detect()
            }

            #[test]
            fn r6_名前が違う実行ファイルはつながっていない() {
                let mut w = World::new();
                w.put_json(
                    CLAUDE_JSON,
                    &json!({"mcpServers": {"x": {"command": r"C:\tp\other.exe", "env": {"TOOLPORT_REGISTRY": REGISTRY}}}}),
                );
                w.put(r"C:\tp\other.exe", "");
                assert_eq!(w.detect(), Detection::NotConnected);
            }

            #[test]
            fn r6_大文字で接尾辞つきの名前() {
                assert_eq!(
                    served_with_gateway_named("TOOLPORT-GATEWAY-1.2.3+x"),
                    served()
                );
            }

            #[test]
            fn r6_プラットフォームの接尾辞と大文字の拡張子つきの名前() {
                assert_eq!(
                    served_with_gateway_named("toolport-gateway-win_x64.EXE"),
                    served()
                );
            }

            #[test]
            fn r6_拡張子の無い名前() {
                assert_eq!(served_with_gateway_named("toolport-gateway"), served());
            }

            #[test]
            fn r6_実行ファイルが無ければつながっていない() {
                let mut w = World::new();
                w.remove(GATEWAY);
                assert_eq!(w.detect(), Detection::NotConnected);
            }

            #[test]
            fn r6_相対パスはつながっていない() {
                let mut w = World::new();
                w.gateway(|e| e["command"] = json!("toolport-gateway.exe"));
                assert_eq!(w.detect(), Detection::NotConnected);
            }

            #[test]
            fn r6_clientmanagedentriesと正規化一致する項目も候補() {
                let mut w = World::new();
                w.put(r"C:\Tools\My Gate.exe", "");
                w.put_json(
                    CLAUDE_JSON,
                    &json!({"mcpServers": {"x": {"command": "C:/tools/my gate.EXE", "env": {"TOOLPORT_REGISTRY": REGISTRY}}}}),
                );
                w.var("TOOLPORT_REGISTRY", REGISTRY);
                w.registry(|r| {
                    r["clientManagedEntries"] =
                        json!({"claude-code": {"command": r#" "C:\Tools\My Gate.exe" "#}})
                });
                assert_eq!(w.detect(), served());
            }

            #[test]
            fn r6_clientmanagedentriesが別のクライアントのものなら候補にしない() {
                let mut w = World::new();
                w.put(r"C:\Tools\My Gate.exe", "");
                w.put_json(
                    CLAUDE_JSON,
                    &json!({"mcpServers": {"x": {"command": r"C:\Tools\My Gate.exe", "env": {"TOOLPORT_REGISTRY": REGISTRY}}}}),
                );
                w.var("TOOLPORT_REGISTRY", REGISTRY);
                w.registry(|r| {
                    r["clientManagedEntries"] =
                        json!({"codex": {"command": r"C:\Tools\My Gate.exe"}})
                });
                assert_eq!(w.detect(), Detection::NotConnected);
            }

            #[test]
            fn r6_unixのゲートウェイ() {
                assert_eq!(
                    unix_with_gateway(Os::Linux, "/opt/tp/toolport-gateway"),
                    unix_served()
                );
            }

            #[test]
            fn r6_unixの接尾辞つきのゲートウェイ() {
                assert_eq!(
                    unix_with_gateway(Os::Linux, "/opt/tp/bin/toolport-gateway-1.2.3"),
                    unix_served()
                );
            }

            #[test]
            fn r6_macosのゲートウェイ() {
                assert_eq!(
                    unix_with_gateway(Os::MacOs, "/opt/tp/toolport-gateway"),
                    unix_served()
                );
            }

            #[test]
            fn r6_macosのアプリ内のヘルパー() {
                let helper = "/Applications/Toolport.app/Contents/Helpers/ToolportGateway.app/Contents/MacOS/toolport-gateway";
                assert_eq!(unix_with_gateway(Os::MacOs, helper), unix_served());
            }

            fn unix_with_gateway(os: Os, gateway: &str) -> Detection {
                let mut w = World::unix(os);
                w.put(gateway, "");
                w.gateway_unix(gateway);
                w.detect()
            }

            #[test]
            fn r6_unixでゲートウェイの実行ファイルが無い() {
                let mut w = World::unix(Os::Linux);
                w.remove(UNIX_GATEWAY);
                assert_eq!(w.detect(), Detection::NotConnected);
            }

            #[test]
            fn r6_unixで相対パスのゲートウェイ() {
                let mut w = World::unix(Os::Linux);
                w.gateway_unix("toolport-gateway");
                assert_eq!(w.detect(), Detection::NotConnected);
            }

            #[test]
            fn r6_unixでは名前の大小を区別する() {
                let mut w = World::unix(Os::Linux);
                w.gateway_unix("/opt/tp/Toolport-Gateway");
                assert_eq!(w.detect(), Detection::NotConnected);
            }

            fn unix_managed_world() -> World {
                let mut w = World::unix(Os::Linux);
                w.put("/opt/Tools/My Gate", "");
                w.put_json(
                    "/home/u/.claude.json",
                    &json!({"mcpServers": {"x": {"command": "/opt/Tools/My Gate", "env": {"TOOLPORT_REGISTRY": UNIX_REGISTRY}}}}),
                );
                w.var("TOOLPORT_REGISTRY", UNIX_REGISTRY);
                w
            }

            #[test]
            fn r6_unixのclientmanagedentriesは空白と引用符を除いて一致する() {
                let mut w = unix_managed_world();
                w.registry_unix(|r| {
                    r["clientManagedEntries"] =
                        json!({"claude-code": {"command": r#" "/opt/Tools/My Gate" "#}})
                });
                assert_eq!(w.detect(), unix_served());
            }

            #[test]
            fn r6_unixのclientmanagedentriesは大小を区別する() {
                let mut w = unix_managed_world();
                w.registry_unix(|r| {
                    r["clientManagedEntries"] =
                        json!({"claude-code": {"command": "/opt/tools/my gate"}})
                });
                assert_eq!(w.detect(), Detection::NotConnected);
            }

            #[test]
            fn r6_ゲートウェイにargsがあればunknown() {
                let mut w = World::new();
                w.gateway(|e| e["args"] = json!(["--x"]));
                assert_eq!(w.detect(), unknown(GATEWAY_HAS_ARGS));
            }

            #[test]
            fn r6_複数の候補でenvが食い違えばunknown() {
                let mut w = World::new();
                let a = json!({"command": GATEWAY, "env": {"TOOLPORT_REGISTRY": REGISTRY}});
                let b =
                    json!({"command": GATEWAY, "env": {"TOOLPORT_REGISTRY": REGISTRY, "X": "1"}});
                w.put_json(CLAUDE_JSON, &json!({"mcpServers": {"a": a, "b": b}}));
                assert_eq!(w.detect(), unknown(ENV_MISMATCH));
            }

            #[test]
            fn r6_複数の候補でenvが同じならserved() {
                let mut w = World::new();
                let a = json!({"command": GATEWAY, "env": {"TOOLPORT_REGISTRY": REGISTRY}});
                w.put_json(CLAUDE_JSON, &json!({"mcpServers": {"a": a, "b": a}}));
                assert_eq!(w.detect(), served());
            }

            #[test]
            fn r6_実在しない候補はargsがあっても数えない() {
                let mut w = World::new();
                let a = json!({"command": GATEWAY, "env": {"TOOLPORT_REGISTRY": REGISTRY}});
                w.put_json(
                    CLAUDE_JSON,
                    &json!({"mcpServers": {"a": a, "gone": {"command": r"C:\gone\toolport-gateway.exe", "args": ["x"]}}}),
                );
                assert_eq!(w.detect(), served());
            }
        }

        mod registry_location {
            use super::*;

            #[test]
            fn r7_windowsの既定の場所() {
                let mut w = World::new();
                w.gateway(|e| e["env"] = json!({}));
                w.put_json(DEFAULT_REGISTRY, &registry());
                assert_eq!(w.detect(), served());
            }

            #[test]
            fn r7_プロセスのenvのtoolport_data_dir() {
                let mut w = World::new();
                w.gateway(|e| e["env"] = json!({}));
                w.var("TOOLPORT_DATA_DIR", r"C:\data");
                assert_eq!(w.detect(), served());
            }

            #[test]
            fn r7_linuxの既定の場所は_config() {
                let mut w = World::unix(Os::Linux);
                w.unix_default_registry(LINUX_DEFAULT_REGISTRY);
                assert_eq!(w.detect(), unix_served());
            }

            #[test]
            fn r7_linuxのxdg_config_homeを優先する() {
                let mut w = World::unix(Os::Linux);
                w.unix_default_registry("/xdg/Toolport/registry.json");
                w.var("XDG_CONFIG_HOME", "/xdg");
                assert_eq!(w.detect(), unix_served());
            }

            #[test]
            fn r7_macosの既定の場所はapplication_support() {
                let mut w = World::unix(Os::MacOs);
                w.unix_default_registry(MAC_DEFAULT_REGISTRY);
                assert_eq!(w.detect(), unix_served());
            }

            #[test]
            fn r7_toolportの変数がどこにも無ければregistryが見つからずunknown() {
                let mut w = World::new();
                w.gateway(|e| e["env"] = json!({}));
                assert_eq!(w.detect(), unknown(NO_REGISTRY));
            }

            #[test]
            fn r7_conduitの環境変数があればunknown() {
                let mut w = World::new();
                w.var("CONDUIT_PROFILE", "x");
                assert_eq!(w.detect(), unknown(CONDUIT_VARS_FOUND));
            }

            #[test]
            fn r7_conduitの登録だけがあればunknown() {
                let mut w = World::new();
                w.gateway(|e| e["env"] = json!({}));
                w.put_json(CONDUIT_REGISTRY_FILE, &registry());
                assert_eq!(w.detect(), unknown(CONDUIT_ONLY));
            }

            #[test]
            fn r7_macosでconduitの登録だけがあればunknown() {
                let mut w = World::unix(Os::MacOs);
                w.unix_default_registry(
                    "/Users/u/Library/Application Support/Conduit/registry.json",
                );
                assert_eq!(w.detect(), unknown(CONDUIT_ONLY));
            }

            #[test]
            fn r7_linuxでconduitの登録だけがあればunknown() {
                let mut w = World::unix(Os::Linux);
                w.unix_default_registry("/home/u/.config/Conduit/registry.json");
                assert_eq!(w.detect(), unknown(CONDUIT_ONLY));
            }
        }

        mod registry_file {
            use super::*;

            #[test]
            fn r3_registryを読めなければunknown() {
                let mut w = World::new();
                w.unreadable.insert(key(REGISTRY));
                assert_eq!(w.detect(), unknown(REGISTRY_UNREADABLE));
            }

            #[test]
            fn r3_registryが無ければunknown() {
                let mut w = World::new();
                w.remove(REGISTRY);
                assert_eq!(
                    w.detect(),
                    unknown("registry を読めません（entity not found）")
                );
            }

            #[test]
            fn r3_utf8のbomつきでも読める() {
                let mut w = World::new();
                let mut bytes = vec![0xEF, 0xBB, 0xBF];
                bytes.extend_from_slice(registry().to_string().as_bytes());
                w.files.insert(key(REGISTRY), bytes);
                assert_eq!(w.detect(), served());
            }

            #[test]
            fn r8_versionが2ならunknown() {
                let mut w = World::new();
                w.registry(|r| r["version"] = json!(2));
                assert_eq!(w.detect(), unknown(BAD_VERSION));
            }

            #[test]
            fn r8_versionが文字列の3ならunknown() {
                let mut w = World::new();
                w.registry(|r| r["version"] = json!("3"));
                assert_eq!(w.detect(), unknown(BAD_VERSION));
            }

            #[test]
            fn r8_versionが小数の3ならunknown() {
                let mut w = World::new();
                w.registry(|r| r["version"] = json!(3.0));
                assert_eq!(w.detect(), unknown(BAD_VERSION));
            }

            #[test]
            fn r8_versionが無ければunknown() {
                let mut w = World::new();
                w.registry(|r| {
                    r.as_object_mut().unwrap().remove("version");
                });
                assert_eq!(w.detect(), unknown(BAD_VERSION));
            }

            #[test]
            fn r8_serversが配列でなければunknown() {
                let mut w = World::new();
                w.registry(|r| r["servers"] = json!({}));
                assert_eq!(w.detect(), unknown(BAD_SERVERS));
            }

            #[test]
            fn r8_profilesが配列でなければunknown() {
                let mut w = World::new();
                w.registry(|r| r["profiles"] = json!(null));
                assert_eq!(w.detect(), unknown(BAD_PROFILES));
            }

            #[test]
            fn r8_jsonが壊れていればunknown() {
                let mut w = World::new();
                w.put(REGISTRY, "{ broken");
                assert_eq!(w.detect(), unknown(REGISTRY_BROKEN));
            }
        }

        mod outcomes {
            use super::*;

            #[test]
            fn r9_自分のクライアントに範囲があればunknown() {
                let mut w = World::new();
                w.registry(|r| r["clientScopes"] = json!({"claude-code": "work"}));
                assert_eq!(w.detect(), unknown(SCOPED));
            }

            #[test]
            fn r10_toolport_profileをゲートウェイのenvで指せば使うプロファイルが変わる() {
                let mut w = World::new();
                w.registry(|r| {
                    r["profiles"] = json!([
                        {"id": "p1", "name": "A", "enabledServerIds": ["s1"]},
                        {"id": "p2", "name": "B", "enabledServerIds": []}
                    ]);
                });
                w.gateway(|e| {
                    e["env"] = json!({"TOOLPORT_REGISTRY": REGISTRY, "TOOLPORT_PROFILE": "p2"})
                });
                assert_eq!(w.detect(), Detection::NotServed);
            }

            #[test]
            fn r11_有効なサーバーが無ければnotserved() {
                let mut w = World::new();
                w.registry(|r| r["servers"][0]["enabled"] = json!(false));
                assert_eq!(w.detect(), Detection::NotServed);
            }

            #[test]
            fn r11_実行ファイルが無ければnotconnected() {
                let mut w = World::new();
                w.remove(PRODUCT_EXE);
                assert_eq!(w.detect(), Detection::NotConnected);
            }

            #[test]
            fn r11_別名だけのコマンドは実在しないのでnotconnected() {
                let mut w = World::new();
                w.registry(|r| r["servers"][0]["command"] = json!("edictora.exe"));
                assert_eq!(w.detect(), Detection::NotConnected);
            }

            #[test]
            fn r12_判定の結果に秘密値を含めない() {
                let shown = format!("{:?}", World::new().detect());
                assert_eq!(
                    (shown.contains("hunter2"), shown.contains("SECRET")),
                    (false, false)
                );
            }

            #[test]
            fn r12_サーバーのenvが壊れていても読まない() {
                let mut w = World::new();
                w.registry(|r| r["servers"][0]["env"] = json!(42));
                assert_eq!(w.detect(), served());
            }

            #[test]
            fn r13_大文字小文字と区切りだけが違えばserved() {
                let mut w = World::new();
                w.own = r"C:/APP/Current/EDICTORA.exe".to_string();
                assert_eq!(w.detect(), served());
            }

            #[test]
            fn r13_別のパスならservedelsewhere() {
                let mut w = World::new();
                w.own = r"C:\other\edictora.exe".to_string();
                assert_eq!(w.detect(), elsewhere(PRODUCT_EXE));
            }

            #[test]
            fn r13_codexでも別のパスならservedelsewhere() {
                let mut w = World::new();
                w.own = r"C:\other\edictora.exe".to_string();
                w.codex(CODEX_GATEWAY);
                assert_eq!(w.detect_codex(), elsewhere(PRODUCT_EXE));
            }

            #[test]
            fn r13_unixは大小を区別する() {
                let mut w = World::unix(Os::Linux);
                w.own = "/opt/app/Edictora".to_string();
                assert_eq!(
                    w.detect(),
                    Detection::ServedElsewhere {
                        server_id: "s1".to_string(),
                        command: UNIX_PRODUCT_EXE.to_string()
                    }
                );
            }

            #[test]
            fn r13_自分の実行ファイルが別名なら同じ実体としてserved() {
                let link = r"C:\link\edictora.exe";
                let mut w = World::new();
                w.put(link, "");
                w.own = link.to_string();
                w.aliases.insert(key(link), PRODUCT_EXE.to_string());
                assert_eq!(w.detect(), served());
            }

            #[test]
            fn r13_別名の実体を持たなければservedelsewhere() {
                let link = r"C:\link\edictora.exe";
                let mut w = World::new();
                w.put(link, "");
                w.own = link.to_string();
                assert_eq!(w.detect(), elsewhere(PRODUCT_EXE));
            }

            #[test]
            fn r13_registry側が別名でも同じ実体ならserved() {
                let link = r"C:\link\edictora.exe";
                let mut w = World::new();
                w.put(link, "");
                w.aliases.insert(key(PRODUCT_EXE), link.to_string());
                w.registry(|r| r["servers"][0]["command"] = json!(link));
                assert_eq!(
                    w.detect(),
                    Detection::Served {
                        server_id: "s1".to_string(),
                        command: link.to_string()
                    }
                );
            }

            #[test]
            fn r13_両側ともcanonicalizeに失敗したら字面で比べてserved() {
                let mut w = World::new();
                w.uncanonical.insert(key(PRODUCT_EXE));
                w.own = r"C:/App/Current/Edictora.exe".to_string();
                w.uncanonical.insert(key(&w.own));
                assert_eq!(w.detect(), served());
            }

            #[test]
            fn r13_canonicalizeに失敗しても字面が違えばunknownにせずservedelsewhere() {
                let mut w = World::new();
                w.uncanonical.insert(key(PRODUCT_EXE));
                w.own = r"C:\other\edictora.exe".to_string();
                w.uncanonical.insert(key(&w.own));
                assert_eq!(w.detect(), elsewhere(PRODUCT_EXE));
            }
        }
    }

    // -----------------------------------------------------------------------
    // product_server_ids
    // -----------------------------------------------------------------------
    mod product_server_ids {
        use super::*;

        fn world_with_servers() -> World {
            let mut w = World::new();
            w.var("TOOLPORT_REGISTRY", REGISTRY);
            w.registry(|r| {
                r["servers"] = json!([
                    {"id": "etw-mcp.v2", "transport": "stdio", "command": r"C:\gone\Edictora.exe", "args": ["mcp"], "enabled": false},
                    {"id": "other", "command": PRODUCT_EXE, "args": ["serve"]},
                    {"command": PRODUCT_EXE, "args": ["mcp"]}
                ]);
            });
            w
        }

        #[test]
        fn idの記号を下線にし_無効でも_実在しなくても返す() {
            let w = world_with_servers();
            assert_eq!(
                product_server_ids(&PRODUCT, &w.env()),
                vec!["etw_mcp_v2".to_string()]
            );
        }

        #[test]
        fn windowsの既定の場所の_registry() {
            let mut w = World::new();
            w.put_json(DEFAULT_REGISTRY, &registry());
            assert_eq!(
                product_server_ids(&PRODUCT, &w.env()),
                vec!["s1".to_string()]
            );
        }

        #[test]
        fn linuxの既定の場所の_registry() {
            let mut w = World::unix(Os::Linux);
            w.unix_default_registry(LINUX_DEFAULT_REGISTRY);
            assert_eq!(
                product_server_ids(&PRODUCT, &w.env()),
                vec!["s1".to_string()]
            );
        }

        #[test]
        fn macosの既定の場所の_registry() {
            let mut w = World::unix(Os::MacOs);
            w.unix_default_registry(MAC_DEFAULT_REGISTRY);
            assert_eq!(
                product_server_ids(&PRODUCT, &w.env()),
                vec!["s1".to_string()]
            );
        }

        #[test]
        fn 対応外のosは何も読まず空() {
            let env = Env {
                os: Os::Other,
                home: Some(HOME.to_string()),
                appdata: None,
                vars: BTreeMap::new(),
                files: Box::new(PanicFiles),
            };
            assert_eq!(product_server_ids(&PRODUCT, &env), Vec::<String>::new());
        }

        #[test]
        fn registryが壊れていれば空() {
            let mut w = world_with_servers();
            w.put(REGISTRY, "{ broken");
            assert_eq!(product_server_ids(&PRODUCT, &w.env()), Vec::<String>::new());
        }

        #[test]
        fn registryの形が違えば空() {
            let mut w = world_with_servers();
            w.registry(|r| r["version"] = json!(2));
            assert_eq!(product_server_ids(&PRODUCT, &w.env()), Vec::<String>::new());
        }

        #[test]
        fn conduitの環境変数があれば空() {
            let mut w = world_with_servers();
            w.var("CONDUIT_PROFILE", "x");
            assert_eq!(product_server_ids(&PRODUCT, &w.env()), Vec::<String>::new());
        }

        #[test]
        fn ホームを決められなければ既定の場所も決められず空() {
            let mut w = World::unix(Os::Linux);
            w.unix_default_registry(LINUX_DEFAULT_REGISTRY);
            w.home = None;
            assert_eq!(product_server_ids(&PRODUCT, &w.env()), Vec::<String>::new());
        }

        #[test]
        fn macosはxdg_config_homeを見ない() {
            let mut w = World::unix(Os::MacOs);
            w.unix_default_registry(MAC_DEFAULT_REGISTRY);
            w.put_json("/xdg/Toolport/registry.json", &json!({"version": 2}));
            w.var("XDG_CONFIG_HOME", "/xdg");
            assert_eq!(
                product_server_ids(&PRODUCT, &w.env()),
                vec!["s1".to_string()]
            );
        }

        #[test]
        fn macosはlinuxの既定の場所を読まない() {
            let mut w = World::unix(Os::MacOs);
            w.remove(UNIX_REGISTRY);
            w.put_json(LINUX_DEFAULT_REGISTRY, &registry());
            assert_eq!(product_server_ids(&PRODUCT, &w.env()), Vec::<String>::new());
        }
    }

    // -----------------------------------------------------------------------
    // claude_candidates（R4）
    // -----------------------------------------------------------------------
    mod claude_candidates {
        use super::*;

        fn read(value: &Value) -> Result<Vec<Candidate>, String> {
            read_text(&value.to_string())
        }

        fn read_text(text: &str) -> Result<Vec<Candidate>, String> {
            claude_candidates(text.as_bytes(), &|c: &str| c == GATEWAY)
        }

        #[test]
        fn 全部の項目がそろったstdioのゲートウェイ() {
            let value = json!({"mcpServers": {"toolport": {
                "type": "stdio", "command": GATEWAY, "args": ["a"], "env": {"K": "v"}
            }}});
            assert_eq!(read(&value), Ok(vec![cand(GATEWAY, &["a"], &[("K", "v")])]));
        }

        #[test]
        fn typeもargsもenvも無いゲートウェイ() {
            let value = json!({"mcpServers": {"toolport": {"command": GATEWAY}}});
            assert_eq!(read(&value), Ok(vec![cand(GATEWAY, &[], &[])]));
        }

        #[test]
        fn 空のmcp_servers() {
            assert_eq!(read(&json!({"mcpServers": {}})), Ok(vec![]));
        }

        #[test]
        fn mcp_serversの無い設定() {
            assert_eq!(read(&json!({})), Ok(vec![]));
        }

        #[test]
        fn utf8のbomつきの設定() {
            let value = json!({"mcpServers": {"toolport": {"command": GATEWAY}}});
            let mut bytes = vec![0xEF, 0xBB, 0xBF];
            bytes.extend_from_slice(value.to_string().as_bytes());
            assert_eq!(
                claude_candidates(&bytes, &|c: &str| c == GATEWAY),
                Ok(vec![cand(GATEWAY, &[], &[])])
            );
        }

        #[test]
        fn 壊れたjson() {
            assert_eq!(read_text("{ broken"), Err(CLAUDE_BROKEN.to_string()));
        }

        #[test]
        fn 最上位が配列() {
            assert_eq!(read(&json!([])), Err(CLAUDE_BROKEN.to_string()));
        }

        #[test]
        fn mcp_serversが配列() {
            assert_eq!(
                read(&json!({"mcpServers": []})),
                Err(SERVERS_NOT_OBJECT.to_string())
            );
        }

        #[test]
        fn 項目がオブジェクトでなければ読み飛ばす() {
            assert_eq!(
                read(&json!({"mcpServers": {"c": "not an object"}})),
                Ok(vec![])
            );
        }

        #[test]
        fn commandの無い項目は読み飛ばす() {
            let value = json!({"mcpServers": {"d": {"type": "http", "url": "https://x"}}});
            assert_eq!(read(&value), Ok(vec![]));
        }

        #[test]
        fn commandが文字列でない項目は読み飛ばす() {
            assert_eq!(
                read(&json!({"mcpServers": {"d": {"command": 5}}})),
                Ok(vec![])
            );
        }

        #[test]
        fn 候補でない項目は形が壊れていても読み飛ばす() {
            let value = json!({"mcpServers": {
                "a": {"command": "node", "args": 5, "env": "x", "type": 7},
                "b": {"command": "node", "args": [1], "env": {"K": 1}}
            }});
            assert_eq!(read(&value), Ok(vec![]));
        }

        #[test]
        fn typeがstdio以外の候補は読み飛ばす() {
            let value = json!({"mcpServers": {"a": {"command": GATEWAY, "type": "http"}}});
            assert_eq!(read(&value), Ok(vec![]));
        }

        #[test]
        fn typeが文字列でない候補() {
            let value = json!({"mcpServers": {"a": {"command": GATEWAY, "type": 7}}});
            assert_eq!(read(&value), Err(TYPE_NOT_STRING.to_string()));
        }

        #[test]
        fn argsが配列でない候補() {
            let value = json!({"mcpServers": {"a": {"command": GATEWAY, "args": "x"}}});
            assert_eq!(read(&value), Err(ARGS_NOT_STRINGS.to_string()));
        }

        #[test]
        fn argsに文字列でない要素がある候補() {
            let value = json!({"mcpServers": {"a": {"command": GATEWAY, "args": [1]}}});
            assert_eq!(read(&value), Err(ARGS_NOT_STRINGS.to_string()));
        }

        #[test]
        fn envがオブジェクトでない候補() {
            let value = json!({"mcpServers": {"a": {"command": GATEWAY, "env": []}}});
            assert_eq!(read(&value), Err(ENV_NOT_STRINGS.to_string()));
        }

        #[test]
        fn envに文字列でない値がある候補() {
            let value = json!({"mcpServers": {"a": {"command": GATEWAY, "env": {"K": 1}}}});
            assert_eq!(read(&value), Err(ENV_NOT_STRINGS.to_string()));
        }
    }

    // -----------------------------------------------------------------------
    // codex_candidates（R5。`[mcp_servers.<名前>]` と `.env` だけを読む）
    // -----------------------------------------------------------------------
    mod codex_candidates {
        use super::*;

        const SECTION: &str = "[mcp_servers.toolport]\ncommand = 'C:\\tp\\toolport-gateway.exe'\n";

        fn read(text: &str) -> Result<Vec<Candidate>, String> {
            codex_candidates(text, &|c: &str| c == GATEWAY)
        }

        fn unsupported() -> Result<Vec<Candidate>, String> {
            Err("Codex の設定の mcp_servers に、対応していない書き方があります".to_string())
        }

        fn gateway_candidate() -> Candidate {
            cand(GATEWAY, &[], &[("TOOLPORT_REGISTRY", REGISTRY)])
        }

        #[test]
        fn コマンドとargsとenvのそろったゲートウェイ() {
            assert_eq!(read(CODEX_GATEWAY), Ok(vec![gateway_candidate()]));
        }

        #[test]
        fn argsに文字列が並ぶゲートウェイ() {
            let text = format!("{SECTION}args = [\"a\", 'b']\n");
            assert_eq!(read(&text), Ok(vec![cand(GATEWAY, &["a", "b"], &[])]));
        }

        #[test]
        fn argsもenvも無いゲートウェイ() {
            assert_eq!(read(SECTION), Ok(vec![cand(GATEWAY, &[], &[])]));
        }

        #[test]
        fn 空のtoml() {
            assert_eq!(read(""), Ok(vec![]));
        }

        #[test]
        fn 先頭のbomを除く() {
            let text = format!("\u{feff}{CODEX_GATEWAY}");
            assert_eq!(read(&text), Ok(vec![gateway_candidate()]));
        }

        #[test]
        fn 見出しの中の空白と引用符つきの名前() {
            let text = "[ mcp_servers . \"my gate\" ]\ncommand = 'C:\\tp\\toolport-gateway.exe'\n";
            assert_eq!(read(text), Ok(vec![cand(GATEWAY, &[], &[])]));
        }

        #[test]
        fn 基本文字列のエスケープ() {
            let text = "[mcp_servers.t]\ncommand = \"C:\\\\tp\\\\toolport-gateway.exe\"\n";
            assert_eq!(read(text), Ok(vec![cand(GATEWAY, &[], &[])]));
        }

        #[test]
        fn 見出しと値の後ろのコメント() {
            let text = "# c\n[mcp_servers.t] # x\ncommand = 'C:\\tp\\toolport-gateway.exe' # y\nargs = [ ]\n";
            assert_eq!(read(text), Ok(vec![cand(GATEWAY, &[], &[])]));
        }

        #[test]
        fn コマンドの無い項目は読み飛ばす() {
            assert_eq!(read("[mcp_servers.t]\nargs = []\n"), Ok(vec![]));
        }

        #[test]
        fn 候補でない項目は形が壊れていても読み飛ばす() {
            let text =
                "[mcp_servers.other]\ncommand = 'node'\nargs = 3\n[mcp_servers.other.env]\nN = 5\n";
            assert_eq!(read(text), Ok(vec![]));
        }

        #[test]
        fn urlのある項目は読み飛ばす() {
            let text = format!("{SECTION}url = \"https://x\"\n");
            assert_eq!(read(&text), Ok(vec![]));
        }

        #[test]
        fn enabledがfalseの項目は読み飛ばす() {
            let text = format!("{SECTION}enabled = false\n");
            assert_eq!(read(&text), Ok(vec![]));
        }

        #[test]
        fn enabledがtrueの項目は候補にする() {
            let text = format!("{SECTION}enabled = true\n");
            assert_eq!(read(&text), Ok(vec![cand(GATEWAY, &[], &[])]));
        }

        #[test]
        fn argsが配列でない候補() {
            let text = format!("{SECTION}args = 3\n");
            assert_eq!(read(&text), Err(ARGS_NOT_STRINGS.to_string()));
        }

        #[test]
        fn argsに文字列でない要素がある候補() {
            let text = format!("{SECTION}args = [\"a\", 1]\n");
            assert_eq!(read(&text), Err(ARGS_NOT_STRINGS.to_string()));
        }

        #[test]
        fn envに文字列でない値がある候補() {
            let text = format!("{SECTION}[mcp_servers.toolport.env]\nN = 5\n");
            assert_eq!(read(&text), Err(ENV_NOT_STRINGS.to_string()));
        }

        #[test]
        fn mcp_serversだけの見出しは対応外() {
            assert_eq!(read("[mcp_servers]\n"), unsupported());
        }

        #[test]
        fn サーバーの下の別の表は対応外() {
            assert_eq!(
                read("[mcp_servers.toolport.tools.x]\napprove = true\n"),
                unsupported()
            );
        }

        #[test]
        fn 配列テーブルは対応外() {
            assert_eq!(read("[[mcp_servers.toolport]]\n"), unsupported());
        }

        #[test]
        fn ドット付きキーは対応外() {
            let text = format!("{SECTION}env.A = \"b\"\n");
            assert_eq!(read(&text), unsupported());
        }

        #[test]
        fn インラインテーブルは対応外() {
            let text = format!("{SECTION}env = {{ A = \"b\" }}\n");
            assert_eq!(read(&text), unsupported());
        }

        #[test]
        fn 複数行の文字列は対応外() {
            let text = format!("{SECTION}note = \"\"\"\nx\n\"\"\"\n");
            assert_eq!(read(&text), unsupported());
        }

        #[test]
        fn 複数行の配列は対応外() {
            let text = format!("{SECTION}args = [\n]\n");
            assert_eq!(read(&text), unsupported());
        }

        #[test]
        fn ルートのドット付きmcp_serversは対応外() {
            assert_eq!(read("mcp_servers.toolport.command = 'x'\n"), unsupported());
        }

        #[test]
        fn ルートのmcp_serversへの代入は対応外() {
            assert_eq!(read("mcp_servers = { }\n"), unsupported());
        }

        #[test]
        fn 閉じていないmcp_serversの見出しは対応外() {
            assert_eq!(read("[mcp_servers.toolport\ncommand = 1\n"), unsupported());
        }

        #[test]
        fn 等号の無い行は対応外() {
            assert_eq!(read("what is this\n"), unsupported());
        }

        #[test]
        fn 閉じられない複数行文字列は対応外() {
            assert_eq!(read("[p]\nnote = \"\"\"\nx\n"), unsupported());
        }

        #[test]
        fn 節の外の複数行の基本文字列は見出しに見える行を含めて読み飛ばす() {
            let text = format!(
                "[profile]\nnote = \"\"\"\n[mcp_servers.evil.tools.x]\nmcp_servers.a = 1\n\"\"\"\n{CODEX_GATEWAY}"
            );
            assert_eq!(read(&text), Ok(vec![gateway_candidate()]));
        }

        #[test]
        fn 節の外の複数行のリテラル文字列は読み飛ばす() {
            let text = format!("[profile]\nlit = '''\n[[mcp_servers.z]]\n'''\n{CODEX_GATEWAY}");
            assert_eq!(read(&text), Ok(vec![gateway_candidate()]));
        }

        #[test]
        fn 節の外の入れ子の配列と括弧を含む文字列は読み飛ばす() {
            let text = format!(
                "[profile]\nlist = [\n  [\"a\"],\n  \"[mcp_servers.q]\",\n]\n{CODEX_GATEWAY}"
            );
            assert_eq!(read(&text), Ok(vec![gateway_candidate()]));
        }

        #[test]
        fn 節の外のインラインテーブルは読み飛ばす() {
            let text = format!("[profile]\ninline = {{ a = \"\"\"x\"\"\" }}\n{CODEX_GATEWAY}");
            assert_eq!(read(&text), Ok(vec![gateway_candidate()]));
        }
    }

    // -----------------------------------------------------------------------
    // TOML の読み取りの部品（codex_candidates の分岐を 1 つずつ確かめる）
    // -----------------------------------------------------------------------
    mod toml_parts {
        use super::*;

        mod parse_basic_string {
            use super::*;

            #[test]
            fn 閉じの引用符までと残り() {
                assert_eq!(
                    parse_basic_string("abc\" rest"),
                    Some(("abc".to_string(), " rest"))
                );
            }

            #[test]
            fn マルチバイトの文字() {
                assert_eq!(
                    parse_basic_string("日本\"x"),
                    Some(("日本".to_string(), "x"))
                );
            }

            #[test]
            fn 円記号と引用符のエスケープ() {
                assert_eq!(
                    parse_basic_string("a\\\\b\\\"c\""),
                    Some(("a\\b\"c".to_string(), ""))
                );
            }

            #[test]
            fn 制御文字のエスケープ() {
                assert_eq!(
                    parse_basic_string("\\n\\t\\r\\b\\f\\e\""),
                    Some(("\n\t\r\u{8}\u{c}\u{1b}".to_string(), ""))
                );
            }

            #[test]
            fn 四桁のユニコード() {
                assert_eq!(parse_basic_string("\\u00e9\""), Some(("é".to_string(), "")));
            }

            #[test]
            fn 八桁のユニコード() {
                assert_eq!(
                    parse_basic_string("\\U0001F600\""),
                    Some(("😀".to_string(), ""))
                );
            }

            #[test]
            fn 桁が足りないユニコード() {
                assert_eq!(parse_basic_string("\\u12\""), None);
            }

            #[test]
            fn 十六進でないユニコード() {
                assert_eq!(parse_basic_string("\\u00zz\""), None);
            }

            #[test]
            fn サロゲートのユニコード() {
                assert_eq!(parse_basic_string("\\ud800\""), None);
            }

            #[test]
            fn 未知のエスケープ() {
                assert_eq!(parse_basic_string("\\q\""), None);
            }

            #[test]
            fn 末尾の円記号() {
                assert_eq!(parse_basic_string("abc\\"), None);
            }

            #[test]
            fn 閉じる前の改行() {
                assert_eq!(parse_basic_string("abc\n\""), None);
            }

            #[test]
            fn 閉じられていない文字列() {
                assert_eq!(parse_basic_string("abc"), None);
            }
        }

        mod parse_key_path {
            use super::*;

            #[test]
            fn 裸のキーと残り() {
                assert_eq!(
                    parse_key_path("a_b-c = 1"),
                    Some((vec!["a_b-c".to_string()], "= 1"))
                );
            }

            #[test]
            fn ドット区切り() {
                assert_eq!(
                    parse_key_path("a.b.c"),
                    Some((vec!["a".to_string(), "b".to_string(), "c".to_string()], ""))
                );
            }

            #[test]
            fn ドットの前後の空白と先頭の空白() {
                assert_eq!(
                    parse_key_path("  a . b ]"),
                    Some((vec!["a".to_string(), "b".to_string()], "]"))
                );
            }

            #[test]
            fn 引用符つきのキー() {
                assert_eq!(
                    parse_key_path("\"my gate\".'x y'"),
                    Some((vec!["my gate".to_string(), "x y".to_string()], ""))
                );
            }

            #[test]
            fn キーが空() {
                assert_eq!(parse_key_path("= 1"), None);
            }

            #[test]
            fn 末尾のドット() {
                assert_eq!(parse_key_path("a."), None);
            }

            #[test]
            fn 閉じていない引用符() {
                assert_eq!(parse_key_path("\"abc"), None);
            }

            #[test]
            fn 裸のキーに使えない文字で止まる() {
                assert_eq!(parse_key_path("a$b"), Some((vec!["a".to_string()], "$b")));
            }
        }

        mod parse_header {
            use super::*;

            #[test]
            fn サーバーの節() {
                assert_eq!(
                    parse_header("[mcp_servers.x]"),
                    Ok(Section::Server("x".to_string()))
                );
            }

            #[test]
            fn サーバーのenvの節() {
                assert_eq!(
                    parse_header("[mcp_servers.x.env]"),
                    Ok(Section::ServerEnv("x".to_string()))
                );
            }

            #[test]
            fn 引用符つきの名前と見出しの後ろのコメント() {
                assert_eq!(
                    parse_header("[ mcp_servers . \"my gate\" ] # c"),
                    Ok(Section::Server("my gate".to_string()))
                );
            }

            #[test]
            fn mcp_serversと関係ない表() {
                assert_eq!(parse_header("[profile.x]"), Ok(Section::Other));
            }

            #[test]
            fn mcp_serversと関係ない配列テーブル() {
                assert_eq!(parse_header("[[profile]]"), Ok(Section::Other));
            }

            #[test]
            fn mcp_serversと関係なく閉じていない見出し() {
                assert_eq!(parse_header("[profile"), Ok(Section::Other));
            }

            #[test]
            fn mcp_serversだけ() {
                assert_eq!(parse_header("[mcp_servers]"), Err(()));
            }

            #[test]
            fn サーバーのenv以外の子の表() {
                assert_eq!(parse_header("[mcp_servers.x.tools]"), Err(()));
            }

            #[test]
            fn サーバーの下の深い表() {
                assert_eq!(parse_header("[mcp_servers.x.env.y]"), Err(()));
            }

            #[test]
            fn mcp_serversの配列テーブル() {
                assert_eq!(parse_header("[[mcp_servers.x]]"), Err(()));
            }

            #[test]
            fn 閉じていないmcp_serversの見出し() {
                assert_eq!(parse_header("[mcp_servers.x"), Err(()));
            }

            #[test]
            fn 閉じの後ろにコメント以外がある() {
                assert_eq!(parse_header("[mcp_servers.x] y"), Err(()));
            }

            #[test]
            fn 閉じの括弧が多すぎる() {
                assert_eq!(parse_header("[mcp_servers.x]]"), Err(()));
            }
        }

        mod scanner {
            use super::*;

            /// 走査器を作って `run` を呼び、(戻り値, 残りの文字列) を返す
            fn scan<R>(text: &str, run: impl FnOnce(&mut Scanner) -> R) -> (R, String) {
                let mut scanner = Scanner { text, pos: 0 };
                let result = run(&mut scanner);
                (result, scanner.rest().to_string())
            }

            mod skip_multiline_string {
                use super::*;

                #[test]
                fn 閉じの直前までと残り() {
                    assert_eq!(
                        scan("abc\"\"\"rest", |s| s.skip_multiline_string('"')),
                        (Ok(()), "rest".to_string())
                    );
                }

                #[test]
                fn 閉じの直前の引用符一個も含める() {
                    assert_eq!(
                        scan("x\"\"\"\" tail", |s| s.skip_multiline_string('"')),
                        (Ok(()), " tail".to_string())
                    );
                }

                #[test]
                fn 閉じの直前の引用符二個まで含める() {
                    assert_eq!(
                        scan("x\"\"\"\"\"\"\" tail", |s| s.skip_multiline_string('"')),
                        (Ok(()), "\"\" tail".to_string())
                    );
                }

                #[test]
                fn 基本文字列はエスケープした引用符を飛ばす() {
                    assert_eq!(
                        scan("a\\\"\"\"b\"\"\"z", |s| s.skip_multiline_string('"')),
                        (Ok(()), "z".to_string())
                    );
                }

                #[test]
                fn リテラル文字列は円記号をエスケープにしない() {
                    assert_eq!(
                        scan("a\\'''z", |s| s.skip_multiline_string('\'')),
                        (Ok(()), "z".to_string())
                    );
                }

                #[test]
                fn 閉じられていない() {
                    assert_eq!(scan("abc", |s| s.skip_multiline_string('"')).0, Err(()));
                }

                #[test]
                fn 末尾の円記号で閉じられていない() {
                    assert_eq!(scan("abc\\", |s| s.skip_multiline_string('"')).0, Err(()));
                }
            }

            mod skip_inline_table {
                use super::*;

                #[test]
                fn 閉じの括弧までと残り() {
                    assert_eq!(
                        scan(" a = 1 } tail", |s| s.skip_inline_table()),
                        (Ok(()), " tail".to_string())
                    );
                }

                #[test]
                fn 入れ子のテーブルを数える() {
                    assert_eq!(
                        scan(" a = { b = {} } } tail", |s| s.skip_inline_table()),
                        (Ok(()), " tail".to_string())
                    );
                }

                #[test]
                fn 基本文字列の中の括弧は数えない() {
                    assert_eq!(
                        scan(" a = \"}\" } z", |s| s.skip_inline_table()),
                        (Ok(()), " z".to_string())
                    );
                }

                #[test]
                fn リテラル文字列の中の括弧は数えない() {
                    assert_eq!(
                        scan(" a = '}' } z", |s| s.skip_inline_table()),
                        (Ok(()), " z".to_string())
                    );
                }

                #[test]
                fn 複数行文字列の中の括弧は数えない() {
                    assert_eq!(
                        scan(" a = \"\"\"}\"\"\" } z", |s| s.skip_inline_table()),
                        (Ok(()), " z".to_string())
                    );
                }

                #[test]
                fn コメントの中の括弧は数えない() {
                    assert_eq!(
                        scan(" # }\n} z", |s| s.skip_inline_table()),
                        (Ok(()), " z".to_string())
                    );
                }

                #[test]
                fn 閉じられていない() {
                    assert_eq!(scan(" a = 1", |s| s.skip_inline_table()).0, Err(()));
                }

                #[test]
                fn 閉じられていない文字列を含む() {
                    assert_eq!(scan(" a = \"x", |s| s.skip_inline_table()).0, Err(()));
                }
            }

            mod read_value {
                use super::*;

                #[test]
                fn 基本文字列() {
                    assert_eq!(
                        scan("\"abc\" x", |s| s.read_value()),
                        (Ok((Val::Str("abc".to_string()), false)), " x".to_string())
                    );
                }

                #[test]
                fn リテラル文字列() {
                    assert_eq!(
                        scan("'a\\b' x", |s| s.read_value()),
                        (Ok((Val::Str("a\\b".to_string()), false)), " x".to_string())
                    );
                }

                #[test]
                fn trueの値() {
                    assert_eq!(
                        scan("true # c", |s| s.read_value()),
                        (Ok((Val::Bool(true), false)), " # c".to_string())
                    );
                }

                #[test]
                fn falseの値() {
                    assert_eq!(
                        scan("false", |s| s.read_value()),
                        (Ok((Val::Bool(false), false)), String::new())
                    );
                }

                #[test]
                fn 数値はその他() {
                    assert_eq!(
                        scan("42\n", |s| s.read_value()),
                        (Ok((Val::Other, false)), "\n".to_string())
                    );
                }

                #[test]
                fn 裸の値はカンマと括弧と注釈で止まる() {
                    assert_eq!(
                        scan("1,2", |s| s.read_value()),
                        (Ok((Val::Other, false)), ",2".to_string())
                    );
                }

                #[test]
                fn 複数行の基本文字列() {
                    assert_eq!(
                        scan("\"\"\"x\ny\"\"\" t", |s| s.read_value()),
                        (Ok((Val::Other, true)), " t".to_string())
                    );
                }

                #[test]
                fn 複数行のリテラル文字列() {
                    assert_eq!(
                        scan("'''x\ny''' t", |s| s.read_value()),
                        (Ok((Val::Other, true)), " t".to_string())
                    );
                }

                #[test]
                fn インラインテーブル() {
                    assert_eq!(
                        scan("{ a = 1 } t", |s| s.read_value()),
                        (Ok((Val::Other, true)), " t".to_string())
                    );
                }

                #[test]
                fn 配列() {
                    assert_eq!(
                        scan("[\"a\"] t", |s| s.read_value()),
                        (
                            Ok((Val::Strings(vec!["a".to_string()]), false)),
                            " t".to_string()
                        )
                    );
                }

                #[test]
                fn 値が無い() {
                    assert_eq!(scan("", |s| s.read_value()).0, Err(()));
                }

                #[test]
                fn 値の位置にカンマ() {
                    assert_eq!(scan(", x", |s| s.read_value()).0, Err(()));
                }

                #[test]
                fn 閉じられていない文字列() {
                    assert_eq!(scan("\"abc", |s| s.read_value()).0, Err(()));
                }

                #[test]
                fn 閉じられていない複数行文字列() {
                    assert_eq!(scan("\"\"\"abc", |s| s.read_value()).0, Err(()));
                }

                #[test]
                fn 閉じられていないインラインテーブル() {
                    assert_eq!(scan("{ a = 1", |s| s.read_value()).0, Err(()));
                }
            }

            mod read_array {
                use super::*;

                #[test]
                fn 空の配列() {
                    assert_eq!(
                        scan("] t", |s| s.read_array()),
                        (Ok((Val::Strings(vec![]), false)), " t".to_string())
                    );
                }

                #[test]
                fn 文字列の並び() {
                    assert_eq!(
                        scan("\"a\", 'b'] t", |s| s.read_array()),
                        (
                            Ok((Val::Strings(vec!["a".to_string(), "b".to_string()]), false)),
                            " t".to_string()
                        )
                    );
                }

                #[test]
                fn 末尾のカンマ() {
                    assert_eq!(
                        scan("\"a\",]", |s| s.read_array()),
                        (
                            Ok((Val::Strings(vec!["a".to_string()]), false)),
                            String::new()
                        )
                    );
                }

                #[test]
                fn 文字列以外の要素があればその他() {
                    assert_eq!(
                        scan("\"a\", 1]", |s| s.read_array()),
                        (Ok((Val::Other, false)), String::new())
                    );
                }

                #[test]
                fn 入れ子の配列はその他() {
                    assert_eq!(
                        scan("[\"a\"], \"b\"]", |s| s.read_array()),
                        (Ok((Val::Other, false)), String::new())
                    );
                }

                #[test]
                fn 改行をまたぐ配列は複数行() {
                    assert_eq!(
                        scan("\n\"a\"\n]", |s| s.read_array()),
                        (
                            Ok((Val::Strings(vec!["a".to_string()]), true)),
                            String::new()
                        )
                    );
                }

                #[test]
                fn コメント行を挟む配列は複数行() {
                    assert_eq!(
                        scan("\"a\", # c\n \"b\"]", |s| s.read_array()),
                        (
                            Ok((Val::Strings(vec!["a".to_string(), "b".to_string()]), true)),
                            String::new()
                        )
                    );
                }

                #[test]
                fn 要素が複数行の文字列なら複数行() {
                    assert_eq!(
                        scan("\"\"\"x\"\"\"]", |s| s.read_array()),
                        (Ok((Val::Other, true)), String::new())
                    );
                }

                #[test]
                fn 要素の間にカンマが無い() {
                    assert_eq!(scan("\"a\" \"b\"]", |s| s.read_array()).0, Err(()));
                }

                #[test]
                fn 閉じられていない配列() {
                    assert_eq!(scan("\"a\"", |s| s.read_array()).0, Err(()));
                }

                #[test]
                fn 要素が読めない() {
                    assert_eq!(scan("\"a", |s| s.read_array()).0, Err(()));
                }
            }
        }

        mod apply_assignment {
            use super::*;

            fn apply(
                section: Section,
                keys: &[&str],
                value: Val,
                complex: bool,
            ) -> (Result<(), ()>, BTreeMap<String, RawServer>) {
                let mut servers = BTreeMap::new();
                let keys: Vec<String> = keys.iter().map(|k| k.to_string()).collect();
                let result = apply_assignment(&mut servers, &section, &keys, value, complex);
                (result, servers)
            }

            fn server(name: &str) -> Section {
                Section::Server(name.to_string())
            }

            fn only(name: &str, raw: RawServer) -> BTreeMap<String, RawServer> {
                BTreeMap::from([(name.to_string(), raw)])
            }

            #[test]
            fn ルートのmcp_serversへの代入() {
                assert_eq!(
                    apply(Section::Root, &["mcp_servers", "x"], Val::Other, false),
                    (Err(()), BTreeMap::new())
                );
            }

            #[test]
            fn ルートの別のキー() {
                assert_eq!(
                    apply(Section::Root, &["model"], Val::Str("x".to_string()), false),
                    (Ok(()), BTreeMap::new())
                );
            }

            #[test]
            fn 関係ない節の代入は無視する() {
                assert_eq!(
                    apply(Section::Other, &["a", "b"], Val::Other, true),
                    (Ok(()), BTreeMap::new())
                );
            }

            #[test]
            fn commandの文字列() {
                let raw = RawServer {
                    command: Some("x".to_string()),
                    ..RawServer::default()
                };
                assert_eq!(
                    apply(server("s"), &["command"], Val::Str("x".to_string()), false),
                    (Ok(()), only("s", raw))
                );
            }

            #[test]
            fn commandが文字列でなければ記録しない() {
                assert_eq!(
                    apply(server("s"), &["command"], Val::Bool(true), false),
                    (Ok(()), only("s", RawServer::default()))
                );
            }

            #[test]
            fn enabledの真偽() {
                let raw = RawServer {
                    enabled: Some(false),
                    ..RawServer::default()
                };
                assert_eq!(
                    apply(server("s"), &["enabled"], Val::Bool(false), false),
                    (Ok(()), only("s", raw))
                );
            }

            #[test]
            fn enabledが真偽でなければ記録しない() {
                assert_eq!(
                    apply(server("s"), &["enabled"], Val::Str("no".to_string()), false),
                    (Ok(()), only("s", RawServer::default()))
                );
            }

            #[test]
            fn urlは値の形を問わず印をつける() {
                let raw = RawServer {
                    has_url: true,
                    ..RawServer::default()
                };
                assert_eq!(
                    apply(server("s"), &["url"], Val::Other, false),
                    (Ok(()), only("s", raw))
                );
            }

            #[test]
            fn argsは値をそのまま持つ() {
                let raw = RawServer {
                    args: Some(Val::Strings(vec!["a".to_string()])),
                    ..RawServer::default()
                };
                assert_eq!(
                    apply(
                        server("s"),
                        &["args"],
                        Val::Strings(vec!["a".to_string()]),
                        false
                    ),
                    (Ok(()), only("s", raw))
                );
            }

            #[test]
            fn 知らないキーは項目だけ作る() {
                assert_eq!(
                    apply(server("s"), &["note"], Val::Other, false),
                    (Ok(()), only("s", RawServer::default()))
                );
            }

            #[test]
            fn envの節の値() {
                let raw = RawServer {
                    env: BTreeMap::from([("K".to_string(), Val::Str("v".to_string()))]),
                    ..RawServer::default()
                };
                assert_eq!(
                    apply(
                        Section::ServerEnv("s".to_string()),
                        &["K"],
                        Val::Str("v".to_string()),
                        false
                    ),
                    (Ok(()), only("s", raw))
                );
            }

            #[test]
            fn ドット付きキーは対応外() {
                assert_eq!(
                    apply(server("s"), &["env", "A"], Val::Str("b".to_string()), false),
                    (Err(()), BTreeMap::new())
                );
            }

            #[test]
            fn 複数行の値は対応外() {
                assert_eq!(
                    apply(server("s"), &["note"], Val::Other, true),
                    (Err(()), BTreeMap::new())
                );
            }
        }
    }

    // -----------------------------------------------------------------------
    // resolve_registry_path（R7）
    // -----------------------------------------------------------------------
    mod resolve_registry_path {
        use super::*;

        fn resolve(w: &World, gateway_env: &[(&str, &str)]) -> Result<String, String> {
            resolve_registry_path(&owned(gateway_env), &w.env())
        }

        #[test]
        fn ゲートウェイのtoolport_registryはtoolport_data_dirより先() {
            assert_eq!(
                resolve(
                    &World::new(),
                    &[
                        ("TOOLPORT_REGISTRY", REGISTRY),
                        ("TOOLPORT_DATA_DIR", r"C:\other")
                    ]
                ),
                Ok(REGISTRY.to_string())
            );
        }

        #[test]
        fn ゲートウェイのdata_dirはregistry_jsonを足す() {
            assert_eq!(
                resolve(&World::new(), &[("TOOLPORT_DATA_DIR", r"C:\data")]),
                Ok(REGISTRY.to_string())
            );
        }

        #[test]
        fn ゲートウェイのdata_dirの末尾の区切りは重ねない() {
            assert_eq!(
                resolve(&World::new(), &[("TOOLPORT_DATA_DIR", r"C:\data\")]),
                Ok(REGISTRY.to_string())
            );
        }

        #[test]
        fn ゲートウェイの空のregistryはdata_dirへ進む() {
            assert_eq!(
                resolve(
                    &World::new(),
                    &[("TOOLPORT_REGISTRY", ""), ("TOOLPORT_DATA_DIR", r"C:\data")]
                ),
                Ok(REGISTRY.to_string())
            );
        }

        #[test]
        fn ゲートウェイは自分のプロセスのenvより先() {
            let mut w = World::new();
            w.var("TOOLPORT_REGISTRY", r"C:\nowhere\registry.json");
            assert_eq!(
                resolve(&w, &[("TOOLPORT_REGISTRY", REGISTRY)]),
                Ok(REGISTRY.to_string())
            );
        }

        #[test]
        fn ゲートウェイの相対パスのregistry() {
            assert_eq!(
                resolve(
                    &World::new(),
                    &[("TOOLPORT_REGISTRY", r"data\registry.json")]
                ),
                Err(RELATIVE_LOCATION.to_string())
            );
        }

        #[test]
        fn ゲートウェイの相対パスのdata_dir() {
            assert_eq!(
                resolve(&World::new(), &[("TOOLPORT_DATA_DIR", "data")]),
                Err(RELATIVE_LOCATION.to_string())
            );
        }

        #[test]
        fn プロセスのtoolport_registry() {
            let mut w = World::new();
            w.var("TOOLPORT_REGISTRY", r"C:\nowhere\registry.json");
            assert_eq!(
                resolve(&w, &[]),
                Ok(r"C:\nowhere\registry.json".to_string())
            );
        }

        #[test]
        fn プロセスのdata_dir() {
            let mut w = World::new();
            w.var("TOOLPORT_DATA_DIR", r"C:\data");
            assert_eq!(resolve(&w, &[]), Ok(REGISTRY.to_string()));
        }

        #[test]
        fn プロセスのtoolport_registryはdata_dirより先() {
            let mut w = World::new();
            w.var("TOOLPORT_REGISTRY", r"C:\a\registry.json");
            w.var("TOOLPORT_DATA_DIR", r"C:\b");
            assert_eq!(resolve(&w, &[]), Ok(r"C:\a\registry.json".to_string()));
        }

        #[test]
        fn プロセスの空文字と相対パスは次の段へ進む() {
            let mut w = World::new();
            w.put(DEFAULT_REGISTRY, "");
            w.var("TOOLPORT_REGISTRY", "");
            w.var("TOOLPORT_DATA_DIR", "relative");
            assert_eq!(resolve(&w, &[]), Ok(DEFAULT_REGISTRY.to_string()));
        }

        #[test]
        fn ゲートウェイのconduitの変数() {
            for name in CONDUIT_VARS {
                assert_eq!(
                    resolve(
                        &World::new(),
                        &[("TOOLPORT_REGISTRY", REGISTRY), (name, "")]
                    ),
                    Err(CONDUIT_VARS_FOUND.to_string()),
                    "{name}"
                );
            }
        }

        #[test]
        fn プロセスのconduitの変数() {
            for name in CONDUIT_VARS {
                let mut w = World::new();
                w.var(name, "x");
                assert_eq!(
                    resolve(&w, &[]),
                    Err(CONDUIT_VARS_FOUND.to_string()),
                    "{name}"
                );
            }
        }

        #[test]
        fn windowsの既定の場所() {
            let mut w = World::new();
            w.put(DEFAULT_REGISTRY, "");
            assert_eq!(resolve(&w, &[]), Ok(DEFAULT_REGISTRY.to_string()));
        }

        #[test]
        fn windowsで既定の場所に無くconduitだけある() {
            let mut w = World::new();
            w.put(CONDUIT_REGISTRY_FILE, "");
            assert_eq!(resolve(&w, &[]), Err(CONDUIT_ONLY.to_string()));
        }

        #[test]
        fn windowsでどこにも無い() {
            assert_eq!(resolve(&World::new(), &[]), Err(NO_REGISTRY.to_string()));
        }

        #[test]
        fn windowsでappdataが無い() {
            let mut env = World::new().env();
            env.appdata = None;
            assert_eq!(
                resolve_registry_path(&BTreeMap::new(), &env),
                Err(NO_DEFAULT_LOCATION.to_string())
            );
        }

        #[test]
        fn windowsでappdataが相対パス() {
            let mut env = World::new().env();
            env.appdata = Some("AppData".to_string());
            assert_eq!(
                resolve_registry_path(&BTreeMap::new(), &env),
                Err(NO_DEFAULT_LOCATION.to_string())
            );
        }

        #[test]
        fn macosの既定の場所() {
            let mut w = World::unix(Os::MacOs);
            w.put(MAC_DEFAULT_REGISTRY, "");
            assert_eq!(resolve(&w, &[]), Ok(MAC_DEFAULT_REGISTRY.to_string()));
        }

        #[test]
        fn macosはxdg_config_homeを見ない() {
            let mut w = World::unix(Os::MacOs);
            w.put(MAC_DEFAULT_REGISTRY, "");
            w.put("/xdg/Toolport/registry.json", "");
            w.var("XDG_CONFIG_HOME", "/xdg");
            assert_eq!(resolve(&w, &[]), Ok(MAC_DEFAULT_REGISTRY.to_string()));
        }

        #[test]
        fn macosでホームが無い() {
            let mut w = World::unix(Os::MacOs);
            w.home = None;
            assert_eq!(resolve(&w, &[]), Err(NO_DEFAULT_LOCATION.to_string()));
        }

        #[test]
        fn macosでconduitだけある() {
            let mut w = World::unix(Os::MacOs);
            w.put(
                "/Users/u/Library/Application Support/Conduit/registry.json",
                "",
            );
            assert_eq!(resolve(&w, &[]), Err(CONDUIT_ONLY.to_string()));
        }

        #[test]
        fn linuxの既定の場所は_config() {
            let mut w = World::unix(Os::Linux);
            w.put(LINUX_DEFAULT_REGISTRY, "");
            assert_eq!(resolve(&w, &[]), Ok(LINUX_DEFAULT_REGISTRY.to_string()));
        }

        #[test]
        fn linuxの絶対パスのxdg_config_homeを優先する() {
            let mut w = World::unix(Os::Linux);
            w.put(LINUX_DEFAULT_REGISTRY, "");
            w.put("/xdg/Toolport/registry.json", "");
            w.var("XDG_CONFIG_HOME", "/xdg");
            assert_eq!(
                resolve(&w, &[]),
                Ok("/xdg/Toolport/registry.json".to_string())
            );
        }

        #[test]
        fn linuxの相対パスのxdg_config_homeは無視する() {
            let mut w = World::unix(Os::Linux);
            w.put(LINUX_DEFAULT_REGISTRY, "");
            w.var("XDG_CONFIG_HOME", "xdg");
            assert_eq!(resolve(&w, &[]), Ok(LINUX_DEFAULT_REGISTRY.to_string()));
        }

        #[test]
        fn linuxの空のxdg_config_homeは無視する() {
            let mut w = World::unix(Os::Linux);
            w.put(LINUX_DEFAULT_REGISTRY, "");
            w.var("XDG_CONFIG_HOME", "");
            assert_eq!(resolve(&w, &[]), Ok(LINUX_DEFAULT_REGISTRY.to_string()));
        }

        #[test]
        fn linuxでxdgの場所に置いていなければ見つからない() {
            let mut w = World::unix(Os::Linux);
            w.put(LINUX_DEFAULT_REGISTRY, "");
            w.var("XDG_CONFIG_HOME", "/xdg");
            assert_eq!(resolve(&w, &[]), Err(NO_REGISTRY.to_string()));
        }

        #[test]
        fn linuxでホームが無く_xdgも無い() {
            let mut w = World::unix(Os::Linux);
            w.home = None;
            assert_eq!(resolve(&w, &[]), Err(NO_DEFAULT_LOCATION.to_string()));
        }

        #[test]
        fn linuxでconduitだけある() {
            let mut w = World::unix(Os::Linux);
            w.put("/home/u/.config/Conduit/registry.json", "");
            assert_eq!(resolve(&w, &[]), Err(CONDUIT_ONLY.to_string()));
        }

        #[test]
        fn 対応外のosは既定の場所を決められない() {
            let mut env = World::new().env();
            env.os = Os::Other;
            assert_eq!(
                resolve_registry_path(&BTreeMap::new(), &env),
                Err(NO_DEFAULT_LOCATION.to_string())
            );
        }
    }

    // -----------------------------------------------------------------------
    // selected_enabled_ids（R10）
    // -----------------------------------------------------------------------
    mod selected_enabled_ids {
        use super::*;

        fn selected(
            registry: &Value,
            gateway_env: &[(&str, &str)],
            vars: &[(&str, &str)],
        ) -> Result<Vec<Vec<String>>, String> {
            let mut w = World::new();
            for (name, value) in vars {
                w.var(name, value);
            }
            selected_enabled_ids(registry, &owned(gateway_env), &w.env()).map(|sets| {
                sets.into_iter()
                    .map(|ids| ids.into_iter().map(str::to_owned).collect())
                    .collect()
            })
        }

        fn two_profiles() -> Value {
            json!([
                {"id": "p1", "name": "A", "enabledServerIds": ["s1"]},
                {"id": "p2", "name": "B", "enabledServerIds": []}
            ])
        }

        fn sets(items: &[&[&str]]) -> Result<Vec<Vec<String>>, String> {
            Ok(items
                .iter()
                .map(|ids| ids.iter().map(|id| id.to_string()).collect())
                .collect())
        }

        #[test]
        fn activeprofileidのプロファイル() {
            assert_eq!(selected(&registry(), &[], &[]), sets(&[&["s1"]]));
        }

        #[test]
        fn activeprofileidはnameでも引ける() {
            let r = edited(|r| r["activeProfileId"] = json!("Default"));
            assert_eq!(selected(&r, &[], &[]), sets(&[&["s1"]]));
        }

        #[test]
        fn idの一致をnameの一致より先にする() {
            let r = edited(|r| {
                r["profiles"] = json!([
                    {"id": "x", "name": "p1", "enabledServerIds": ["by-name"]},
                    {"id": "p1", "name": "y", "enabledServerIds": ["by-id"]}
                ]);
            });
            assert_eq!(selected(&r, &[], &[]), sets(&[&["by-id"]]));
        }

        #[test]
        fn activeprofileidとfolderprofilesの全部を集める() {
            let r = edited(|r| {
                r["profiles"] = two_profiles();
                r["folderProfiles"] = json!([{"profile": "B"}]);
            });
            assert_eq!(selected(&r, &[], &[]), sets(&[&["s1"], &[]]));
        }

        #[test]
        fn activeprofileidが無くてもfolderprofilesだけで決まる() {
            let r = edited(|r| {
                r.as_object_mut().unwrap().remove("activeProfileId");
                r["folderProfiles"] = json!([{"profile": "p1"}]);
            });
            assert_eq!(selected(&r, &[], &[]), sets(&[&["s1"]]));
        }

        #[test]
        fn activeprofileidが空でもfolderprofilesだけで決まる() {
            let r = edited(|r| {
                r["activeProfileId"] = json!("");
                r["folderProfiles"] = json!([{"profile": "p1"}]);
            });
            assert_eq!(selected(&r, &[], &[]), sets(&[&["s1"]]));
        }

        #[test]
        fn プロセスのtoolport_profileだけを使う() {
            let r = edited(|r| {
                r["profiles"] = two_profiles();
                r["activeProfileId"] = json!("p2");
            });
            assert_eq!(
                selected(&r, &[], &[("TOOLPORT_PROFILE", "A")]),
                sets(&[&["s1"]])
            );
        }

        #[test]
        fn toolport_profileがあればfolderprofilesは見ない() {
            let r = edited(|r| {
                r["profiles"] = two_profiles();
                r["folderProfiles"] = json!([{"profile": "p2"}]);
            });
            assert_eq!(
                selected(&r, &[], &[("TOOLPORT_PROFILE", "p1")]),
                sets(&[&["s1"]])
            );
        }

        #[test]
        fn ゲートウェイのtoolport_profileはプロセスのenvより先() {
            let r = edited(|r| r["profiles"] = two_profiles());
            assert_eq!(
                selected(
                    &r,
                    &[("TOOLPORT_PROFILE", "p2")],
                    &[("TOOLPORT_PROFILE", "p1")]
                ),
                sets(&[&[]])
            );
        }

        #[test]
        fn ゲートウェイの空のtoolport_profileはプロセスのenvへ進む() {
            let r = edited(|r| r["profiles"] = two_profiles());
            assert_eq!(
                selected(
                    &r,
                    &[("TOOLPORT_PROFILE", "")],
                    &[("TOOLPORT_PROFILE", "p1")]
                ),
                sets(&[&["s1"]])
            );
        }

        #[test]
        fn どこにも指定が無い() {
            let r = edited(|r| {
                r.as_object_mut().unwrap().remove("activeProfileId");
            });
            assert_eq!(selected(&r, &[], &[]), Err(NO_PROFILE.to_string()));
        }

        #[test]
        fn activeprofileidが空だけ() {
            let r = edited(|r| r["activeProfileId"] = json!(""));
            assert_eq!(selected(&r, &[], &[]), Err(NO_PROFILE.to_string()));
        }

        #[test]
        fn activeprofileidが数値() {
            let r = edited(|r| r["activeProfileId"] = json!(5));
            assert_eq!(selected(&r, &[], &[]), Err(ACTIVE_NOT_STRING.to_string()));
        }

        #[test]
        fn activeprofileidがnull() {
            let r = edited(|r| r["activeProfileId"] = json!(null));
            assert_eq!(selected(&r, &[], &[]), Err(ACTIVE_NOT_STRING.to_string()));
        }

        #[test]
        fn folderprofilesが配列でない() {
            let r = edited(|r| r["folderProfiles"] = json!({}));
            assert_eq!(selected(&r, &[], &[]), Err(FOLDERS_NOT_ARRAY.to_string()));
        }

        #[test]
        fn folderprofilesの項目にprofileが無い() {
            let r = edited(|r| r["folderProfiles"] = json!([{"x": 1}]));
            assert_eq!(
                selected(&r, &[], &[]),
                Err(FOLDER_WITHOUT_PROFILE.to_string())
            );
        }

        #[test]
        fn activeprofileidのプロファイルを引けない() {
            let r = edited(|r| r["activeProfileId"] = json!("nope"));
            assert_eq!(selected(&r, &[], &[]), Err(PROFILE_NOT_FOUND.to_string()));
        }

        #[test]
        fn toolport_profileのプロファイルを引けない() {
            assert_eq!(
                selected(&registry(), &[], &[("TOOLPORT_PROFILE", "nope")]),
                Err(PROFILE_NOT_FOUND.to_string())
            );
        }

        #[test]
        fn enabledserveridsに文字列でない要素がある() {
            let r = edited(|r| r["profiles"][0]["enabledServerIds"] = json!([1]));
            assert_eq!(selected(&r, &[], &[]), Err(BAD_ENABLED_IDS.to_string()));
        }

        #[test]
        fn enabledserveridsが無い() {
            let r = edited(|r| {
                r["profiles"][0]
                    .as_object_mut()
                    .unwrap()
                    .remove("enabledServerIds");
            });
            assert_eq!(selected(&r, &[], &[]), Err(BAD_ENABLED_IDS.to_string()));
        }
    }

    // -----------------------------------------------------------------------
    // evaluate（R9・R11・R13・R12）
    // -----------------------------------------------------------------------
    mod evaluate {
        use super::*;

        fn eval(w: &World, registry: &Value) -> Result<Detection, String> {
            evaluate(
                &PRODUCT,
                ClientId::ClaudeCode,
                registry,
                &BTreeMap::new(),
                &w.env(),
                &w.own,
            )
        }

        fn registry_of(servers: Value, enabled_ids: Value) -> Value {
            edited(|r| {
                r["servers"] = servers;
                r["profiles"][0]["enabledServerIds"] = enabled_ids;
            })
        }

        fn server(id: &str, command: &str) -> Value {
            json!({"id": id, "transport": "stdio", "command": command, "args": ["mcp"], "enabled": true})
        }

        mod client_scopes {
            use super::*;

            #[test]
            fn clientscopesが無い() {
                assert_eq!(eval(&World::new(), &registry()), Ok(served()));
            }

            #[test]
            fn 別のクライアントの範囲は関係ない() {
                let r = edited(|r| r["clientScopes"] = json!({"codex": "x"}));
                assert_eq!(eval(&World::new(), &r), Ok(served()));
            }

            #[test]
            fn 自分のクライアントの範囲が空文字() {
                let r = edited(|r| r["clientScopes"] = json!({"claude-code": ""}));
                assert_eq!(eval(&World::new(), &r), Ok(served()));
            }

            #[test]
            fn 自分のクライアントに範囲がある() {
                let r = edited(|r| r["clientScopes"] = json!({"claude-code": "work"}));
                assert_eq!(eval(&World::new(), &r), Err(SCOPED.to_string()));
            }

            #[test]
            fn 自分のクライアントの範囲がnull() {
                let r = edited(|r| r["clientScopes"] = json!({"claude-code": null}));
                assert_eq!(eval(&World::new(), &r), Err(SCOPED.to_string()));
            }

            #[test]
            fn clientscopesが配列() {
                let r = edited(|r| r["clientScopes"] = json!([]));
                assert_eq!(eval(&World::new(), &r), Err(SCOPES_NOT_OBJECT.to_string()));
            }

            #[test]
            fn clientscopesがnull() {
                let r = edited(|r| r["clientScopes"] = json!(null));
                assert_eq!(eval(&World::new(), &r), Err(SCOPES_NOT_OBJECT.to_string()));
            }

            #[test]
            fn 一致するサーバーが無くても先に確かめる() {
                let r = edited(|r| {
                    r["clientScopes"] = json!({"claude-code": "work"});
                    r["servers"] = json!([]);
                });
                assert_eq!(eval(&World::new(), &r), Err(SCOPED.to_string()));
            }
        }

        mod server_match {
            use super::*;

            fn not_served(edit: impl FnOnce(&mut Value)) -> Result<Detection, String> {
                eval(&World::new(), &edited(edit))
            }

            #[test]
            fn サーバーが無い() {
                assert_eq!(
                    not_served(|r| r["servers"] = json!([])),
                    Ok(Detection::NotServed)
                );
            }

            #[test]
            fn enabledがfalse() {
                assert_eq!(
                    not_served(|r| r["servers"][0]["enabled"] = json!(false)),
                    Ok(Detection::NotServed)
                );
            }

            #[test]
            fn enabledが文字列のtrue() {
                assert_eq!(
                    not_served(|r| r["servers"][0]["enabled"] = json!("true")),
                    Ok(Detection::NotServed)
                );
            }

            #[test]
            fn transportがstdio以外() {
                assert_eq!(
                    not_served(|r| r["servers"][0]["transport"] = json!("http")),
                    Ok(Detection::NotServed)
                );
            }

            #[test]
            fn argsにmode_argが無い() {
                assert_eq!(
                    not_served(|r| r["servers"][0]["args"] = json!(["serve"])),
                    Ok(Detection::NotServed)
                );
            }

            #[test]
            fn argsに文字列でない要素がある() {
                assert_eq!(
                    not_served(|r| r["servers"][0]["args"] = json!(["mcp", 1])),
                    Ok(Detection::NotServed)
                );
            }

            #[test]
            fn 別の製品のコマンド() {
                assert_eq!(
                    not_served(|r| r["servers"][0]["command"] = json!(r"C:\app\current\other.exe")),
                    Ok(Detection::NotServed)
                );
            }

            #[test]
            fn 使われるプロファイルで有効でない() {
                assert_eq!(
                    not_served(|r| r["profiles"][0]["enabledServerIds"] = json!(["other"])),
                    Ok(Detection::NotServed)
                );
            }

            #[test]
            fn folderprofilesの全部で有効でなければnotserved() {
                let r = edited(|r| {
                    r["profiles"] = json!([
                        {"id": "p1", "name": "A", "enabledServerIds": ["s1"]},
                        {"id": "p2", "name": "B", "enabledServerIds": []}
                    ]);
                    r["folderProfiles"] = json!([{"profile": "B"}]);
                });
                assert_eq!(eval(&World::new(), &r), Ok(Detection::NotServed));
            }

            #[test]
            fn folderprofilesの全部で有効ならserved() {
                let r = edited(|r| r["folderProfiles"] = json!([{"profile": "p1"}]));
                assert_eq!(eval(&World::new(), &r), Ok(served()));
            }

            #[test]
            fn ファイル名は大小を区別せずexeを除き_argsのどこかにmode_argがある() {
                let mut w = World::new();
                w.put(r"C:\app\EDICTORA.EXE", "");
                w.own = r"C:\app\EDICTORA.EXE".to_string();
                let r = edited(|r| {
                    r["servers"][0]["command"] = json!(r"C:\app\EDICTORA.EXE");
                    r["servers"][0]["args"] = json!(["--x", "mcp"]);
                });
                assert_eq!(
                    eval(&w, &r),
                    Ok(Detection::Served {
                        server_id: "s1".to_string(),
                        command: r"C:\app\EDICTORA.EXE".to_string()
                    })
                );
            }

            #[test]
            fn 選ばれたプロファイルを引けなければエラーを返す() {
                let r = edited(|r| r["activeProfileId"] = json!("nope"));
                assert_eq!(eval(&World::new(), &r), Err(PROFILE_NOT_FOUND.to_string()));
            }
        }

        mod executables {
            use super::*;

            #[test]
            fn 実行ファイルが無ければnotconnected() {
                let mut w = World::new();
                w.remove(PRODUCT_EXE);
                assert_eq!(eval(&w, &registry()), Ok(Detection::NotConnected));
            }

            #[test]
            fn 絶対パスでないコマンドは実在しない扱い() {
                let r = edited(|r| r["servers"][0]["command"] = json!("edictora.exe"));
                assert_eq!(eval(&World::new(), &r), Ok(Detection::NotConnected));
            }

            #[test]
            fn 実在するサーバーが一つでもあればserved() {
                let r = registry_of(
                    json!([
                        server("gone", r"C:\gone\edictora.exe"),
                        server("s1", PRODUCT_EXE)
                    ]),
                    json!(["gone", "s1"]),
                );
                assert_eq!(eval(&World::new(), &r), Ok(served()));
            }

            #[test]
            fn 無効化されたものだけが実在しないならnotserved() {
                let r = edited(|r| {
                    r["servers"][0]["enabled"] = json!(false);
                    r["servers"][0]["command"] = json!(r"C:\gone\edictora.exe");
                });
                assert_eq!(eval(&World::new(), &r), Ok(Detection::NotServed));
            }

            #[test]
            fn サーバーのenvが壊れていても読まない() {
                let r = edited(|r| r["servers"][0]["env"] = json!(42));
                assert_eq!(eval(&World::new(), &r), Ok(served()));
            }
        }

        mod same_entity {
            use super::*;

            const OTHER: &str = r"C:\other\edictora.exe";

            fn two(own_first: bool) -> (World, Value) {
                let mut w = World::new();
                w.put(OTHER, "");
                let servers = if own_first {
                    json!([server("s1", PRODUCT_EXE), server("s2", OTHER)])
                } else {
                    json!([server("s2", OTHER), server("s1", PRODUCT_EXE)])
                };
                (w, registry_of(servers, json!(["s1", "s2"])))
            }

            #[test]
            fn 自分が先でも自分と同じ実体がservedになる() {
                let (w, r) = two(true);
                assert_eq!(eval(&w, &r), Ok(served()));
            }

            #[test]
            fn 他者が先でも自分と同じ実体がservedになる() {
                let (w, r) = two(false);
                assert_eq!(eval(&w, &r), Ok(served()));
            }

            #[test]
            fn 自分が無ければ自分のコピーが先ならそれがservedelsewhere() {
                let (mut w, r) = two(true);
                w.own = r"C:\nobody\edictora.exe".to_string();
                assert_eq!(eval(&w, &r), Ok(elsewhere(PRODUCT_EXE)));
            }

            #[test]
            fn 自分が無ければ他者が先ならそれがservedelsewhere() {
                let (mut w, r) = two(false);
                w.own = r"C:\nobody\edictora.exe".to_string();
                assert_eq!(
                    eval(&w, &r),
                    Ok(Detection::ServedElsewhere {
                        server_id: "s2".to_string(),
                        command: OTHER.to_string()
                    })
                );
            }

            #[test]
            fn 他者の実行ファイルだけが無ければ自分のコピーがservedelsewhere() {
                let (mut w, r) = two(true);
                w.own = r"C:\nobody\edictora.exe".to_string();
                w.remove(OTHER);
                assert_eq!(eval(&w, &r), Ok(elsewhere(PRODUCT_EXE)));
            }

            #[test]
            fn 実行ファイルがどれも無ければnotconnected() {
                let (mut w, r) = two(true);
                w.own = r"C:\nobody\edictora.exe".to_string();
                w.remove(OTHER);
                w.remove(PRODUCT_EXE);
                assert_eq!(eval(&w, &r), Ok(Detection::NotConnected));
            }

            #[test]
            fn 他者だけの実行ファイルが無くnotconnected() {
                let mut w = World::new();
                w.own = OTHER.to_string();
                w.remove(PRODUCT_EXE);
                assert_eq!(eval(&w, &registry()), Ok(Detection::NotConnected));
            }
        }
    }

    // -----------------------------------------------------------------------
    // two_servers を使う detect 越しの順序（自分と他者の並び）
    // -----------------------------------------------------------------------
    mod ordering_through_detect {
        use super::*;

        #[test]
        fn 自分と他者が両方有効なら自分が先でもserved() {
            let other = r"C:\other\edictora.exe";
            let mut w = World::new();
            w.put(other, "");
            two_servers(&mut w, other, true);
            assert_eq!(w.detect(), served());
        }

        #[test]
        fn 自分と他者が両方有効なら他者が先でもserved() {
            let other = r"C:\other\edictora.exe";
            let mut w = World::new();
            w.put(other, "");
            two_servers(&mut w, other, false);
            assert_eq!(w.detect(), served());
        }
    }

    // -----------------------------------------------------------------------
    // 小さな補助（cccc基準以下。既存のテストを残す）
    // -----------------------------------------------------------------------
    mod small_helpers {
        use super::*;

        #[test]
        fn 種類名() {
            assert_eq!(served().kind(), "served");
            assert_eq!(elsewhere(PRODUCT_EXE).kind(), "served-elsewhere");
            assert_eq!(Detection::NotConnected.kind(), "not-connected");
            assert_eq!(Detection::NotServed.kind(), "not-served");
            assert_eq!(Detection::Unknown(String::new()).kind(), "unknown");
        }

        #[test]
        fn パスの補助() {
            let w = Os::Windows;
            assert!(
                is_absolute(w, r"C:\a")
                    && is_absolute(w, "c:/a")
                    && is_absolute(w, r"\\host\share")
            );
            assert!(
                !is_absolute(w, "a")
                    && !is_absolute(w, r"\a")
                    && !is_absolute(w, "C:a")
                    && !is_absolute(w, "")
            );
            assert_eq!(join(w, r"C:\a\", "b"), r"C:\a\b");
            assert_eq!(join(w, "C:/", "b"), r"C:\b");
            assert_eq!(file_name_of(r"C:\a/b\c.exe"), "c.exe");
            assert_eq!(tool_prefix("a-b c_d9"), "a_b_c_d9");
            assert_eq!(normalize_command(w, r#" "C:/A/b.EXE" "#), r"c:\a\b.exe");
        }

        #[test]
        fn unixのパスの補助() {
            for os in [Os::MacOs, Os::Linux] {
                assert!(is_absolute(os, "/a") && is_absolute(os, "/"));
                assert!(
                    !is_absolute(os, "a")
                        && !is_absolute(os, "")
                        && !is_absolute(os, r"C:\a")
                        && !is_absolute(os, r"\\host\share")
                );
                assert_eq!(join(os, "/a/", "b"), "/a/b");
                assert_eq!(join(os, "/", "b"), "/b");
                assert_eq!(join(os, r"/a\", "b"), r"/a\/b");
                assert_eq!(
                    normalize_command(os, r#" "/A/b c" "#),
                    "/A/b c",
                    "空白と引用符を除くだけ"
                );
                assert_eq!(normalize_command(os, r"C:\A/b"), r"C:\A/b");
            }
        }
    }
}
