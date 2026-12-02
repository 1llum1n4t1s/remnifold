//! Node/Wrangler-free Cloudflare provisioning. Remote changes require --apply.
use anyhow::{Result, anyhow, bail};
use reqwest::blocking::{Client, multipart};
use serde_json::{Value, json};
use std::{
    env, fs,
    io::{self, Read},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

const NAMES: [&str; 3] = ["remnifold", "kagayoi-memory", "cloudflare-supermemory"];
const CRONS: [&str; 2] = ["*/15 * * * *", "0 18 * * *"];
const API: &str = "https://api.cloudflare.com/client/v4";

#[derive(Default)]
struct Options {
    apply: bool,
    help: bool,
    token_stdin: bool,
    worker: Option<String>,
    database: Option<String>,
    vector: Option<String>,
    account: Option<String>,
    config: Option<PathBuf>,
    state: Option<PathBuf>,
    location: Option<String>,
    jurisdiction: Option<String>,
    key_env: String,
    base: Option<String>,
}
fn valid_name(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 63
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && s.as_bytes()[0] != b'-'
        && !s.ends_with('-')
}
fn identifier(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}
fn endpoint(s: &str) -> Result<String> {
    let u = url::Url::parse(s).map_err(|_| anyhow!("--base-url must be an absolute HTTPS URL."))?;
    if !u.username().is_empty()
        || u.password().is_some()
        || u.query().is_some()
        || u.fragment().is_some()
        || !(u.scheme() == "https"
            || (u.scheme() == "http" && matches!(u.host_str(), Some("localhost" | "127.0.0.1"))))
    {
        bail!(
            "--base-url must use HTTPS (HTTP is accepted only for localhost), without credentials, query or fragment."
        );
    }
    Ok(s.trim_end_matches('/').to_owned())
}
fn parse(args: &[String]) -> Result<Options> {
    let mut o = Options {
        key_env: "REMNIFOLD_API_KEY".into(),
        ..Default::default()
    };
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--apply" => o.apply = true,
            "--help" | "-h" => o.help = true,
            "--token-stdin" => o.token_stdin = true,
            flag => {
                let value = args
                    .get(i + 1)
                    .filter(|s| !s.starts_with("--"))
                    .ok_or_else(|| anyhow!("Missing option value. Use server-setup --help."))?
                    .clone();
                match flag {
                    "--worker-name" => o.worker = Some(value),
                    "--database-name" => o.database = Some(value),
                    "--vector-index-name" => o.vector = Some(value),
                    "--account-id" => o.account = Some(value),
                    "--config" => o.config = Some(value.into()),
                    "--state" => o.state = Some(value.into()),
                    "--location" => o.location = Some(value),
                    "--jurisdiction" => o.jurisdiction = Some(value),
                    "--api-key-env" => o.key_env = value,
                    "--base-url" => o.base = Some(endpoint(&value)?),
                    _ => bail!("Unknown server-setup option. Use server-setup --help."),
                }
                i += 1;
            }
        }
        i += 1;
    }
    for n in [&o.worker, &o.database, &o.vector].into_iter().flatten() {
        if !valid_name(n) {
            bail!("Resource names must contain 1-63 lowercase letters, digits, or hyphens.");
        }
    }
    if !o
        .key_env
        .bytes()
        .enumerate()
        .all(|(i, b)| b.is_ascii_alphabetic() || b == b'_' || (i > 0 && b.is_ascii_digit()))
        || o.key_env.is_empty()
    {
        bail!("--api-key-env must be a valid environment variable name.");
    }
    if o.location
        .as_deref()
        .is_some_and(|x| !["weur", "eeur", "apac", "oc", "wnam", "enam"].contains(&x))
    {
        bail!("Unsupported D1 location.");
    }
    if o.jurisdiction
        .as_deref()
        .is_some_and(|x| !["eu", "fedramp", "us"].contains(&x))
    {
        bail!("Unsupported D1 jurisdiction.");
    }
    if o.location.is_some() && o.jurisdiction.is_some() {
        bail!("Use either --location or --jurisdiction, not both.");
    }
    if o.account.as_deref().is_some_and(|x| !identifier(x)) {
        bail!("Invalid Cloudflare account ID.");
    }
    for p in [&o.config, &o.state].into_iter().flatten() {
        if !p.is_absolute() {
            bail!("Configuration and state paths must be absolute.");
        }
    }
    Ok(o)
}

/// The transport is internal: public CLI cannot redirect Cloudflare credentials.
trait Transport {
    fn api(&self, method: &str, path: &str, body: Option<Value>) -> Result<Value>;
    fn upload(&self, path: &str, metadata: Value) -> Result<()>;
    fn sql_upload(&self, url: &str, sql: &str) -> Result<()>;
    fn verify(&self, base: &str, key: Option<&str>) -> Result<()>;
}
struct Http {
    client: Client,
    token: String,
}
fn failure(stage: &str) -> anyhow::Error {
    anyhow!(
        "Server setup failed while {stage}. No credentials were printed; rerun the same command to resume."
    )
}
impl Transport for Http {
    fn api(&self, method: &str, path: &str, body: Option<Value>) -> Result<Value> {
        let mut r = self
            .client
            .request(
                method.parse().map_err(|_| failure("building request"))?,
                format!("{API}{path}"),
            )
            .bearer_auth(&self.token);
        if let Some(body) = body {
            r = r.json(&body);
        }
        let r = r.send().map_err(|_| failure("contacting Cloudflare API"))?;
        let status = r.status();
        let v: Value = r
            .json()
            .map_err(|_| failure("reading Cloudflare API response"))?;
        if !status.is_success() || v["success"] != true {
            return Err(failure("executing Cloudflare API request"));
        }
        Ok(v)
    }
    fn upload(&self, path: &str, metadata: Value) -> Result<()> {
        let form = multipart::Form::new()
            .part(
                "metadata",
                multipart::Part::text(metadata.to_string())
                    .mime_str("application/json")
                    .map_err(|_| failure("building Worker metadata"))?,
            )
            .part(
                "worker.js",
                multipart::Part::text(crate::embedded::WORKER_BUNDLE.to_owned())
                    .file_name("worker.js")
                    .mime_str("application/javascript+module")
                    .map_err(|_| failure("building Worker upload"))?,
            );
        let response = self
            .client
            .put(format!("{API}{path}"))
            .bearer_auth(&self.token)
            .multipart(form)
            .send()
            .map_err(|_| failure("uploading Worker"))?;
        let status = response.status();
        let v: Value = response
            .json()
            .map_err(|_| failure("reading Worker upload"))?;
        if !status.is_success() || v["success"] != true {
            return Err(failure("deploying Worker"));
        }
        Ok(())
    }
    fn sql_upload(&self, url: &str, sql: &str) -> Result<()> {
        let u = url::Url::parse(url).map_err(|_| failure("validating D1 upload URL"))?;
        if u.scheme() != "https"
            || !u.username().is_empty()
            || u.password().is_some()
            || !u
                .host_str()
                .is_some_and(|h| h.ends_with(".r2.cloudflarestorage.com"))
        {
            return Err(failure("validating D1 upload URL"));
        }
        // Presigned R2 upload receives SQL only, never the account token or owner key.
        let r = self
            .client
            .put(url)
            .body(sql.to_owned())
            .send()
            .map_err(|_| failure("uploading D1 migration"))?;
        if !r.status().is_success() {
            return Err(failure("uploading D1 migration"));
        }
        Ok(())
    }
    fn verify(&self, base: &str, key: Option<&str>) -> Result<()> {
        verify_endpoint(&self.client, base, key)
    }
}
fn list(t: &dyn Transport, path: &str) -> Result<Vec<Value>> {
    let mut rows = Vec::new();
    for page in 1..=1000 {
        let separator = if path.contains('?') { '&' } else { '?' };
        let v = t.api(
            "GET",
            &format!("{path}{separator}page={page}&per_page=100"),
            None,
        )?;
        let result = v["result"]
            .as_array()
            .ok_or_else(|| failure("reading resource list"))?;
        rows.extend(result.iter().cloned());
        if v.get("result_info").is_none()
            || v["result_info"]["total_pages"]
                .as_u64()
                .is_some_and(|n| page >= n)
            || (v["result_info"]["total_pages"].is_null() && result.len() < 100)
        {
            return Ok(rows);
        }
    }
    bail!("Cloudflare resource listing exceeded the page limit.")
}
fn binding<'a>(config: &'a Value, field: &str, name: &str) -> Option<&'a Value> {
    config[field]
        .as_array()?
        .iter()
        .find(|v| v["binding"] == name)
}
fn replace_binding(config: &mut Value, field: &str, name: &str, binding: Value) {
    let mut rows = config[field].as_array().cloned().unwrap_or_default();
    rows.retain(|v| v["binding"] != name);
    rows.push(binding);
    config[field] = json!(rows);
}
fn choose(explicit: &Option<String>, configured: Option<&str>, rows: &[Value]) -> Result<String> {
    let selected = explicit.as_deref().or(configured);
    if let Some(n) = selected {
        if !valid_name(n) {
            bail!("Existing configuration has an invalid resource name.");
        }
        return Ok(n.into());
    }
    Ok(NAMES
        .iter()
        .find(|n| rows.iter().any(|r| r["name"] == **n || r["id"] == **n))
        .unwrap_or(&NAMES[0])
        .to_string())
}
fn find<'a>(rows: &'a [Value], name: &str) -> Result<Option<&'a Value>> {
    let matches: Vec<_> = rows.iter().filter(|r| r["name"] == name).collect();
    if matches.len() > 1 {
        bail!("Multiple Cloudflare resources have the requested name.");
    }
    Ok(matches.first().copied())
}
fn vector_check(t: &dyn Transport, prefix: &str, name: &str) -> Result<()> {
    let v = t.api(
        "GET",
        &format!("{prefix}/vectorize/v2/indexes/{name}"),
        None,
    )?;
    if v["result"]["config"]["dimensions"] != 1024 || v["result"]["config"]["metric"] != "cosine" {
        bail!("Vectorize index must use 1024 dimensions and cosine metric.");
    }
    Ok(())
}
fn rediscover(t: &dyn Transport, path: &str, name: &str) -> Result<Value> {
    for attempt in 0..4 {
        if let Some(r) = find(&list(t, path)?, name)? {
            return Ok(r.clone());
        }
        if attempt < 3 {
            std::thread::sleep(Duration::from_millis(250 * (attempt + 1)));
        }
    }
    bail!("Created resource was not visible. Rerun the same command to resume.")
}
fn query(t: &dyn Transport, prefix: &str, id: &str, sql: &str) -> Result<Vec<Value>> {
    let v = t.api(
        "POST",
        &format!("{prefix}/d1/database/{id}/query"),
        Some(json!({"sql":sql,"params":[]})),
    )?;
    let results = v["result"]
        .as_array()
        .ok_or_else(|| failure("reading D1 query"))?;
    if results.is_empty() || results.iter().any(|x| x["success"] != true) {
        return Err(failure("executing D1 query"));
    }
    Ok(results
        .iter()
        .flat_map(|r| r["results"].as_array().into_iter().flatten().cloned())
        .collect())
}
#[cfg(test)]
fn migration_sql(t: &dyn Transport, prefix: &str, id: &str) -> Result<String> {
    migration_sql_table(t, prefix, id, "d1_migrations")
}
fn quoted_table(table: &str) -> Result<String> {
    if table.is_empty() || table.contains('\0') {
        bail!("Invalid migrations_table setting.");
    }
    Ok(format!("\"{}\"", table.replace('"', "\"\"")))
}
fn migration_sql_table(t: &dyn Transport, prefix: &str, id: &str, table: &str) -> Result<String> {
    let quoted = quoted_table(table)?;
    let exists = query(
        t,
        prefix,
        id,
        &format!(
            "SELECT name FROM sqlite_master WHERE type='table' AND name='{}' COLLATE NOCASE",
            table.replace('\'', "''")
        ),
    )?;
    let applied = if exists.is_empty() {
        Vec::new()
    } else {
        query(t, prefix, id, &format!("SELECT name FROM {quoted}"))?
    };
    let mut sql = String::new();
    for (name, body) in crate::embedded::MIGRATIONS {
        if applied.iter().any(|r| r["name"] == *name) {
            continue;
        }
        if sql.is_empty() {
            sql.push_str(&format!("CREATE TABLE IF NOT EXISTS {quoted} (id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT UNIQUE, applied_at TIMESTAMP DEFAULT CURRENT_TIMESTAMP NOT NULL);\n"));
        }
        sql.push_str(body);
        sql.push_str(&format!("\nINSERT INTO {quoted}(name) VALUES ('"));
        sql.push_str(&name.replace('\'', "''"));
        sql.push_str("');\n");
    }
    Ok(sql)
}
#[cfg(test)]
fn migrate(t: &dyn Transport, prefix: &str, id: &str) -> Result<()> {
    migrate_table(t, prefix, id, "d1_migrations")
}
fn migrate_table(t: &dyn Transport, prefix: &str, id: &str, table: &str) -> Result<()> {
    use md5::{Digest, Md5};
    let sql = migration_sql_table(t, prefix, id, table)?;
    if sql.is_empty() {
        return Ok(());
    }
    // D1's bulk-import service commits the whole SQL file atomically. Do not split
    // statements (triggers contain semicolons), or use REST query batch atomicity.
    let etag = crate::common::encode_hex(&Md5::digest(sql.as_bytes()));
    let path = format!("{prefix}/d1/database/{id}/import");
    let init = t.api("POST", &path, Some(json!({"action":"init","etag":etag})))?;
    let mut v = if let Some(url) = init["result"]["upload_url"].as_str() {
        let filename = init["result"]["filename"]
            .as_str()
            .ok_or_else(|| failure("initializing D1 import"))?;
        t.sql_upload(url, &sql)?;
        t.api(
            "POST",
            &path,
            Some(json!({"action":"ingest","etag":etag,"filename":filename})),
        )?
    } else {
        init
    };
    let started = Instant::now();
    loop {
        match v["result"]["status"].as_str() {
            Some("complete") if v["result"]["success"] == true => return Ok(()),
            Some("error") => return Err(failure("applying D1 migrations")),
            Some("active") | Some("queued") | Some("running") => (),
            _ => return Err(failure("reading D1 import status")),
        }
        if started.elapsed() > Duration::from_secs(120) {
            return Err(failure("waiting for D1 migrations (bounded timeout)"));
        }
        let bookmark = v["result"]["at_bookmark"]
            .as_str()
            .ok_or_else(|| failure("reading D1 import bookmark"))?
            .to_owned();
        std::thread::sleep(Duration::from_secs(1));
        v = t.api(
            "POST",
            &path,
            Some(json!({"action":"poll","current_bookmark":bookmark})),
        )?;
    }
}

#[cfg(test)]
fn metadata(config: &Value, id: &str, vector: &str, key: Option<&str>) -> Result<Value> {
    metadata_existing(config, id, vector, key, &json!({}))
}
fn metadata_existing(
    config: &Value,
    id: &str,
    vector: &str,
    key: Option<&str>,
    existing: &Value,
) -> Result<Value> {
    validate_config_fields(config)?;
    validate_binding_names(config, existing)?;
    if existing.get("assets").is_some_and(|v| !v.is_null()) || existing["has_assets"] == true {
        bail!("Existing Worker assets are unsupported; setup stopped before changes.");
    }
    let mut bindings = vec![
        json!({"name":"DB","type":"d1","id":id}),
        json!({"name":"MEMORY_VECTORS","type":"vectorize","index_name":vector}),
        json!({"name":"AI","type":"ai"}),
    ];
    for (field, primary) in [("d1_databases", "DB"), ("vectorize", "MEMORY_VECTORS")] {
        if let Some(rows) = config[field].as_array() {
            for row in rows {
                let name = row["binding"]
                    .as_str()
                    .ok_or_else(|| failure("reading additional bindings"))?;
                if name == primary {
                    continue;
                }
                let binding = if field == "d1_databases" {
                    if row["database_id"].as_str().is_none_or(|s| !identifier(s)) {
                        return Err(failure("validating additional D1 binding"));
                    }
                    json!({"name":name,"type":"d1","id":row["database_id"]})
                } else {
                    if row["index_name"].as_str().is_none_or(|s| !valid_name(s)) {
                        return Err(failure("validating additional Vectorize binding"));
                    }
                    json!({"name":name,"type":"vectorize","index_name":row["index_name"]})
                };
                bindings.push(binding);
            }
        }
    }
    for (field, kind, target, source) in [
        ("kv_namespaces", "kv_namespace", "namespace_id", "id"),
        ("r2_buckets", "r2_bucket", "bucket_name", "bucket_name"),
        ("services", "service", "service", "service"),
    ] {
        if let Some(rows) = config[field].as_array() {
            for row in rows {
                let name = row["binding"]
                    .as_str()
                    .ok_or_else(|| failure("reading configured binding"))?;
                if name.is_empty()
                    || reserved_binding(name)
                    || row[source].as_str().is_none_or(|s| s.is_empty())
                {
                    return Err(failure("validating configured binding"));
                }
                let mut b = json!({"name":name,"type":kind});
                b[target] = row[source].clone();
                for extra in ["environment", "entrypoint", "jurisdiction"] {
                    if let Some(v) = row.get(extra) {
                        b[extra] = v.clone();
                    }
                }
                bindings.push(b);
            }
        }
    }
    if let Some(rows) = config["queues"]["producers"].as_array() {
        for row in rows {
            if row["binding"]
                .as_str()
                .is_none_or(|s| s.is_empty() || reserved_binding(s))
                || row["queue"].as_str().is_none_or(str::is_empty)
            {
                return Err(failure("validating Queue producer binding"));
            }
            let mut binding =
                json!({"name":row["binding"],"type":"queue","queue_name":row["queue"]});
            if let Some(delay) = row.get("delivery_delay") {
                binding["delivery_delay"] = delay.clone();
            }
            bindings.push(binding);
        }
    }
    if let Some(vars) = config["vars"].as_object() {
        for (name, value) in vars {
            if reserved_binding(name) {
                bail!("Configuration vars must not contain binding or secret names.");
            }
            bindings.push(if value.is_string() {
                json!({"name":name,"type":"plain_text","text":value})
            } else {
                json!({"name":name,"type":"json","json":value})
            });
        }
    }
    if let Some(key) = key {
        bindings.push(json!({"name":"MEMORY_API_KEY","type":"secret_text","text":key}));
    }
    let mut merged = Vec::new();
    if let Some(remote) = existing["bindings"].as_array() {
        for binding in remote {
            let kind = binding["type"]
                .as_str()
                .ok_or_else(|| failure("reading existing binding"))?;
            if matches!(kind, "secret_text" | "secret_key") {
                continue;
            }
            if ![
                "plain_text",
                "json",
                "kv_namespace",
                "r2_bucket",
                "service",
                "d1",
                "vectorize",
                "ai",
                "queue",
            ]
            .contains(&kind)
            {
                bail!(
                    "Existing Worker has an unsupported binding type; setup stopped before changes."
                );
            }
            merged.push(binding.clone());
        }
    }
    for binding in bindings {
        merged.retain(|v| v["name"] != binding["name"]);
        merged.push(binding);
    }
    if !merged.iter().any(|b| b["name"] == "AI_ENRICHMENT_MODE") {
        merged.push(json!({"name":"AI_ENRICHMENT_MODE","type":"plain_text","text":"on"}));
    }
    let mut metadata = json!({"main_module":"worker.js","bindings":merged,"keep_bindings":["secret_text","secret_key"]});
    for field in [
        "compatibility_date",
        "compatibility_flags",
        "observability",
        "limits",
        "placement",
        "tail_consumers",
        "tags",
        "logpush",
        "usage_model",
    ] {
        if let Some(v) = config.get(field).or_else(|| existing.get(field)) {
            metadata[field] = v.clone();
        }
    }
    if metadata.get("compatibility_date").is_none() {
        metadata["compatibility_date"] = json!("2026-09-02");
    }
    if metadata.get("observability").is_none() {
        metadata["observability"] =
            json!({"enabled":true,"logs":{"enabled":true,"head_sampling_rate":1}});
    }
    Ok(metadata)
}
// Remnifold が管理するバインディング名と秘密名。設定の同名の項目は衝突として拒否する。
fn reserved_binding(name: &str) -> bool {
    matches!(name, "DB" | "MEMORY_VECTORS" | "AI" | "MEMORY_API_KEY")
}
fn validate_binding_names(config: &Value, existing: &Value) -> Result<()> {
    let mut names = std::collections::HashSet::new();
    for field in [
        "d1_databases",
        "vectorize",
        "kv_namespaces",
        "r2_buckets",
        "services",
    ] {
        if let Some(rows) = config[field].as_array() {
            for row in rows {
                let name = row["binding"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| failure("validating binding name"))?;
                let required = field == "d1_databases" && name == "DB"
                    || field == "vectorize" && name == "MEMORY_VECTORS";
                if reserved_binding(name) && !required || !names.insert(name.to_owned()) {
                    bail!(
                        "Configuration has a reserved or duplicate binding name; setup stopped before changes."
                    );
                }
            }
        }
    }
    if let Some(rows) = config["queues"]["producers"].as_array() {
        for row in rows {
            let name = row["binding"]
                .as_str()
                .filter(|s| !s.is_empty())
                .ok_or_else(|| failure("validating Queue binding name"))?;
            if reserved_binding(name) || !names.insert(name.to_owned()) {
                bail!(
                    "Configuration has a reserved or duplicate binding name; setup stopped before changes."
                );
            }
        }
    }
    if let Some(vars) = config["vars"].as_object() {
        for name in vars.keys() {
            if reserved_binding(name) || !names.insert(name.to_owned()) {
                bail!(
                    "Configuration vars conflict with a required or configured binding; setup stopped before changes."
                );
            }
        }
    }
    if config["ai"].get("binding").is_some_and(|v| v != "AI") {
        bail!("The required AI binding cannot be renamed.");
    }
    let mut remote_names = std::collections::HashSet::new();
    if let Some(rows) = existing["bindings"].as_array() {
        for binding in rows {
            let name = binding["name"]
                .as_str()
                .filter(|s| !s.is_empty())
                .ok_or_else(|| failure("validating existing binding name"))?;
            if !remote_names.insert(name) {
                bail!("Existing Worker has duplicate binding names; setup stopped before changes.");
            }
            let expected = match name {
                "DB" => Some("d1"),
                "MEMORY_VECTORS" => Some("vectorize"),
                "AI" => Some("ai"),
                "MEMORY_API_KEY" => Some("secret_text"),
                _ => None,
            };
            if expected.is_some_and(|kind| binding["type"] != kind) {
                bail!(
                    "Existing Worker has a conflicting required binding type; setup stopped before changes."
                );
            }
        }
    }
    Ok(())
}
fn validate_config_fields(config: &Value) -> Result<()> {
    let allowed = [
        "$schema",
        "name",
        "main",
        "account_id",
        "base_url",
        "base_url_source",
        "compatibility_date",
        "compatibility_flags",
        "workers_dev",
        "preview_urls",
        "triggers",
        "vars",
        "ai",
        "vectorize",
        "d1_databases",
        "observability",
        "secrets",
        "routes",
        "route",
        "kv_namespaces",
        "r2_buckets",
        "services",
        "queues",
        "limits",
        "placement",
        "tail_consumers",
        "tags",
        "logpush",
        "usage_model",
    ];
    for key in config
        .as_object()
        .ok_or_else(|| failure("reading configuration"))?
        .keys()
    {
        if !allowed.contains(&key.as_str()) {
            bail!(
                "Configuration contains an unsupported Worker setting; setup stopped before changes."
            );
        }
    }
    if config
        .get("base_url_source")
        .is_some_and(|v| v != "explicit" && v != "discovered")
    {
        bail!("Invalid base_url_source setting.");
    }
    for field in [
        "routes",
        "kv_namespaces",
        "r2_buckets",
        "services",
        "d1_databases",
        "vectorize",
        "compatibility_flags",
        "tail_consumers",
        "tags",
    ] {
        if config.get(field).is_some_and(|v| !v.is_array()) {
            return Err(failure("validating Worker configuration array"));
        }
    }
    for field in ["vars", "triggers", "queues", "ai"] {
        if config.get(field).is_some_and(|v| !v.is_object()) {
            return Err(failure("validating Worker configuration object"));
        }
    }
    for field in ["workers_dev", "preview_urls", "logpush"] {
        if config.get(field).is_some_and(|v| !v.is_boolean()) {
            return Err(failure("validating Worker configuration flag"));
        }
    }
    if let Some(crons) = config["triggers"].get("crons") {
        if !crons.is_array()
            || crons
                .as_array()
                .unwrap()
                .iter()
                .any(|v| v.as_str().is_none_or(str::is_empty))
        {
            return Err(failure("validating Worker cron configuration"));
        }
    }
    if config["queues"].get("consumers").is_some() {
        bail!("Queue consumer configuration is unsupported; setup stopped before changes.");
    }
    for (field, allowed) in [
        (
            "kv_namespaces",
            &["binding", "id", "preview_id", "remote"][..],
        ),
        (
            "r2_buckets",
            &[
                "binding",
                "bucket_name",
                "preview_bucket_name",
                "jurisdiction",
                "remote",
            ][..],
        ),
        (
            "services",
            &["binding", "service", "environment", "entrypoint"][..],
        ),
        (
            "d1_databases",
            &[
                "binding",
                "database_id",
                "database_name",
                "migrations_dir",
                "migrations_table",
                "preview_database_id",
                "remote",
            ][..],
        ),
        ("vectorize", &["binding", "index_name", "remote"][..]),
    ] {
        if let Some(rows) = config[field].as_array() {
            for row in rows {
                let fields = row
                    .as_object()
                    .ok_or_else(|| failure("validating binding configuration object"))?;
                if fields.keys().any(|key| !allowed.contains(&key.as_str())) {
                    bail!(
                        "Configured binding contains an unsupported setting; setup stopped before changes."
                    );
                }
            }
        }
    }
    for (object, allowed) in [
        (&config["triggers"], &["crons"][..]),
        (&config["queues"], &["producers"][..]),
        (&config["ai"], &["binding", "remote"][..]),
    ] {
        if object
            .as_object()
            .is_some_and(|o| o.keys().any(|key| !allowed.contains(&key.as_str())))
        {
            bail!(
                "Configuration contains an unsupported nested Worker setting; setup stopped before changes."
            );
        }
    }
    if let Some(rows) = config["queues"]["producers"].as_array() {
        for row in rows {
            if row.as_object().is_none_or(|o| {
                o.keys()
                    .any(|key| !["binding", "queue", "delivery_delay"].contains(&key.as_str()))
            }) {
                bail!(
                    "Queue producer contains an unsupported setting; setup stopped before changes."
                );
            }
        }
    }
    Ok(())
}
struct RouteChange {
    method: String,
    path: String,
    body: Value,
}
struct RoutePlan {
    changes: Vec<RouteChange>,
    public_endpoint: Option<String>,
}
fn plan_routes(
    t: &dyn Transport,
    prefix: &str,
    account: &str,
    worker: &str,
    config: &Value,
) -> Result<RoutePlan> {
    let mut configured = config["routes"].as_array().cloned().unwrap_or_default();
    if let Some(route) = config.get("route") {
        if !route.is_null() {
            configured.push(route.clone());
        }
    }
    if configured.is_empty() {
        return Ok(RoutePlan {
            changes: Vec::new(),
            public_endpoint: None,
        });
    }
    let mut changes = Vec::new();
    let mut zones: Option<Vec<Value>> = None;
    let mut domains: Option<Vec<Value>> = None;
    let mut zone_routes = std::collections::HashMap::<String, Vec<Value>>::new();
    let mut public_endpoint = None;
    for route in configured {
        if !route.is_string() {
            let object = route
                .as_object()
                .ok_or_else(|| anyhow!("Worker route must be a string or object."))?;
            if object.keys().any(|key| {
                ![
                    "pattern",
                    "zone_id",
                    "zone_name",
                    "custom_domain",
                    "enabled",
                    "previews_enabled",
                ]
                .contains(&key.as_str())
            }) {
                bail!(
                    "Worker route contains an unsupported setting; setup stopped before changes."
                );
            }
            for key in ["pattern", "zone_id", "zone_name"] {
                if object.get(key).is_some_and(|v| !v.is_string()) {
                    bail!("Worker route string field has an invalid type.");
                }
            }
            for key in ["custom_domain", "enabled", "previews_enabled"] {
                if object.get(key).is_some_and(|v| !v.is_boolean()) {
                    bail!("Worker route boolean field has an invalid type.");
                }
            }
        }
        let pattern = route
            .as_str()
            .or_else(|| route["pattern"].as_str())
            .ok_or_else(|| anyhow!("Worker route must have a pattern."))?;
        if pattern.is_empty()
            || pattern.chars().any(char::is_control)
            || pattern.contains(['?', '#', '@'])
        {
            bail!("Invalid Worker route pattern.");
        }
        let host = pattern
            .strip_prefix("https://")
            .or_else(|| pattern.strip_prefix("http://"))
            .unwrap_or(pattern)
            .split('/')
            .next()
            .unwrap_or("")
            .trim_start_matches("*.");
        if host.is_empty()
            || !host
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
        {
            bail!("Worker route hostname is invalid.");
        }
        let custom = route["custom_domain"] == true;
        if !custom && (route.get("enabled").is_some() || route.get("previews_enabled").is_some()) {
            bail!("Domain enable and preview settings require custom_domain: true.");
        }
        if custom && (pattern != host || pattern.contains('*')) {
            bail!("Custom domain patterns must be hostnames without wildcards, paths or schemes.");
        }
        let zone = if let Some(id) = route["zone_id"].as_str() {
            if !identifier(id) {
                bail!("Invalid route zone ID.");
            }
            id.to_owned()
        } else {
            if zones.is_none() {
                zones = Some(list(t, &format!("/zones?account.id={account}"))?);
            }
            let requested = route["zone_name"].as_str();
            let matches = zones
                .as_ref()
                .unwrap()
                .iter()
                .filter(|zone| {
                    zone["name"].as_str().is_some_and(|name| {
                        requested.map_or_else(
                            || host == name || host.ends_with(&format!(".{name}")),
                            |r| name == r,
                        )
                    })
                })
                .collect::<Vec<_>>();
            let zone = matches
                .iter()
                .max_by_key(|zone| zone["name"].as_str().unwrap_or("").len())
                .ok_or_else(|| {
                    anyhow!("No accessible Cloudflare zone matches the Worker route.")
                })?;
            let id = zone["id"]
                .as_str()
                .filter(|id| identifier(id))
                .ok_or_else(|| failure("reading route zone"))?;
            id.to_owned()
        };
        if custom {
            if domains.is_none() {
                domains = Some(list(t, &format!("{prefix}/workers/domains"))?);
            }
            let found = domains.as_ref().unwrap().iter().find(|d| {
                d["hostname"]
                    .as_str()
                    .is_some_and(|h| h.eq_ignore_ascii_case(host))
            });
            let enabled = route["enabled"]
                .as_bool()
                .or_else(|| found.and_then(|d| d["enabled"].as_bool()))
                .unwrap_or(true);
            let previews = route["previews_enabled"]
                .as_bool()
                .or_else(|| found.and_then(|d| d["previews_enabled"].as_bool()))
                .unwrap_or(false);
            if !enabled && !previews {
                bail!("Custom domain must enable hostname or preview routing.");
            }
            if enabled && public_endpoint.is_none() {
                public_endpoint = Some(format!("https://{host}"));
            }
            if let Some(found) = found {
                if found["service"] != worker
                    || found["environment"]
                        .as_str()
                        .is_some_and(|e| e != "production")
                {
                    bail!(
                        "Custom domain already belongs to a different Worker; setup stopped before changes."
                    );
                }
                if found["zone_id"] != zone {
                    bail!("Custom domain has a conflicting zone; setup stopped before changes.");
                }
                if found["enabled"].as_bool().unwrap_or(true) == enabled
                    && found["previews_enabled"].as_bool().unwrap_or(false) == previews
                {
                    continue;
                }
            }
            changes.push(RouteChange{method:"PUT".into(),path:format!("{prefix}/workers/domains"),body:json!({"hostname":host,"service":worker,"environment":"production","zone_id":zone,"enabled":enabled,"previews_enabled":previews})});
        } else {
            if !zone_routes.contains_key(&zone) {
                zone_routes.insert(
                    zone.clone(),
                    list(t, &format!("/zones/{zone}/workers/routes"))?,
                );
            }
            if let Some(found) = zone_routes[&zone].iter().find(|r| r["pattern"] == pattern) {
                if found["script"] != worker {
                    bail!(
                        "Worker route already belongs to a different Worker; setup stopped before changes."
                    );
                }
                continue;
            }
            changes.push(RouteChange {
                method: "POST".into(),
                path: format!("/zones/{zone}/workers/routes"),
                body: json!({"pattern":pattern,"script":worker}),
            });
        }
    }
    Ok(RoutePlan {
        changes,
        public_endpoint,
    })
}
fn jsonc_options() -> jsonc_parser::ParseOptions {
    jsonc_parser::ParseOptions {
        allow_comments: true,
        allow_trailing_commas: true,
        allow_loose_object_property_names: false,
        allow_missing_commas: false,
        allow_single_quoted_strings: false,
        allow_hexadecimal_numbers: false,
        allow_unary_plus_numbers: false,
        allow_bare_decimal_point_numbers: false,
        allow_non_finite_numbers: false,
        allow_extended_string_escapes: false,
    }
}
fn read_config(path: &Path) -> Result<Value> {
    let text = fs::read_to_string(path).map_err(|_| failure("reading configuration"))?;
    let v: Value =
        jsonc_parser::parse_to_serde_value(text.trim_start_matches('\u{feff}'), &jsonc_options())
            .map_err(|_| failure("parsing JSONC configuration"))?;
    if !v.is_object() {
        bail!("Configuration must be a JSON object.");
    }
    Ok(v)
}
fn state_path(o: &Options) -> Result<PathBuf> {
    if let Some(p) = &o.state {
        return Ok(p.clone());
    }
    // 既定は Remnifold 自身の設定フォルダ（crate::paths）。旧来の Codex home にだけある状態は一度だけ移す。
    crate::paths::server_state_file(
        &crate::paths::Roots::current(),
        &crate::common::codex_home(),
        o.apply,
    )
}
fn validate_state(path: &Path) -> Result<()> {
    // State is user-owned, never the plugin source or cache. Reject links before writing.
    let absolute = path.is_absolute();
    if !absolute {
        bail!("Server state path must be absolute.");
    }
    if path.components().any(|c| {
        matches!(
            c,
            std::path::Component::ParentDir | std::path::Component::CurDir
        )
    }) {
        bail!("Server state path must not contain parent or current-directory components.");
    }
    let within_repo = runtime_roots(None)?.iter().any(|root| within(path, root));
    if within_repo
        || path.components().any(|c| {
            c.as_os_str().to_str().is_some_and(|s| {
                matches!(s.to_ascii_lowercase().as_str(), "plugins" | "marketplaces")
            })
        })
    {
        bail!("Server state must be outside the repository and plugin directories.");
    }
    for p in path.ancestors() {
        if let Ok(m) = fs::symlink_metadata(p) {
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt;
                if m.file_attributes() & 0x400 != 0 {
                    bail!("Server state path has a linked ancestor.");
                }
            }
            if m.file_type().is_symlink() {
                bail!("Server state path has a linked ancestor.");
            }
        }
    }
    Ok(())
}
fn within(path: &Path, root: &Path) -> bool {
    if cfg!(windows) {
        let p = path
            .to_string_lossy()
            .to_ascii_lowercase()
            .replace('/', "\\");
        let r = root
            .to_string_lossy()
            .to_ascii_lowercase()
            .replace('/', "\\");
        p == r || p.starts_with(&format!("{}\\", r.trim_end_matches('\\')))
    } else {
        path.starts_with(root)
    }
}
fn marked_root(path: &Path) -> bool {
    path.join(".git").exists()
        || path.join(".codex-plugin/plugin.json").exists()
        || (path.join("native/Cargo.toml").is_file() && path.join("server").is_dir())
}
fn runtime_roots(input: Option<&Path>) -> Result<Vec<PathBuf>> {
    let mut roots = Vec::new();
    let cwd = env::current_dir().map_err(|_| failure("resolving current directory"))?;
    let mut starts = vec![cwd];
    if let Ok(exe) = env::current_exe() {
        if let Some(p) = exe.parent() {
            starts.push(p.to_path_buf());
        }
    }
    if let Some(input) = input {
        if let Some(p) = input.parent() {
            starts.push(p.to_path_buf());
        }
        if let Ok(resolved) = fs::canonicalize(input) {
            if let Some(p) = resolved.parent() {
                starts.push(p.to_path_buf());
            }
        }
    }
    for start in starts {
        for ancestor in start.ancestors() {
            if marked_root(ancestor) && !roots.iter().any(|r| r == ancestor) {
                roots.push(ancestor.to_path_buf());
            }
        }
    }
    Ok(roots)
}
fn same_input(input: &Path, state: &Path) -> Result<bool> {
    let input = crate::common::absolute_path(input)?;
    let state = crate::common::absolute_path(state)?;
    if within(&input, &state) && within(&state, &input) {
        return Ok(true);
    }
    if input.exists() && state.exists() {
        return same_file::is_same_file(&input, &state)
            .map_err(|_| failure("checking configuration identity"));
    }
    Ok(false)
}
fn validate_output(o: &Options, state: &Path) -> Result<()> {
    validate_state(state)?;
    if let Some(input) = &o.config {
        if same_input(input, state)? {
            bail!("--config is read-only and must not identify the --state file.");
        }
        if runtime_roots(Some(input))?
            .iter()
            .any(|root| within(state, root))
        {
            bail!("Server state must be outside the runtime repository and plugin roots.");
        }
    }
    Ok(())
}
fn discover_config() -> Result<Option<PathBuf>> {
    for root in runtime_roots(None)? {
        let path = root.join("server/wrangler.jsonc");
        if path.is_file() {
            return Ok(Some(path));
        }
    }
    Ok(None)
}
fn load_setup_config(o: &mut Options, state: &Path, discovered: Option<PathBuf>) -> Result<Value> {
    if o.config.is_none() && !state.exists() {
        o.config = discovered;
    }
    if let Some(input) = &o.config {
        read_config(input)
    } else if state.exists() {
        read_config(state)
    } else {
        Ok(json!({}))
    }
}
fn explicit_base_url(o: &Options, config: &Value) -> Result<Option<String>> {
    if let Some(base) = o.base.as_deref() {
        return Ok(Some(endpoint(base)?));
    }
    let Some(base) = config["base_url"].as_str() else {
        return Ok(None);
    };
    let base = endpoint(base)?;
    if let (Some(previous), Some(current)) = (config["name"].as_str(), o.worker.as_deref()) {
        if previous != current
            && url::Url::parse(&base)
                .ok()
                .and_then(|u| {
                    u.host_str().map(|host| {
                        host.ends_with(".workers.dev") && host.starts_with(&format!("{previous}."))
                    })
                })
                .unwrap_or(false)
        {
            return Ok(None);
        }
    }
    match config["base_url_source"].as_str() {
        Some("explicit") => return Ok(Some(base)),
        Some("discovered") => return Ok(None),
        _ => (),
    }
    // Old resume files did not record provenance. workers.dev and configured
    // custom domains can be rediscovered. An explicitly supplied input file, or
    // an external endpoint without configured routes, remains authoritative.
    if o.config.is_some() {
        return Ok(Some(base));
    }
    let routed = config["routes"]
        .as_array()
        .into_iter()
        .flatten()
        .chain(config.get("route"))
        .any(|r| r["custom_domain"] == true);
    let workers_dev = url::Url::parse(&base)
        .ok()
        .and_then(|u| u.host_str().map(|h| h.ends_with(".workers.dev")))
        .unwrap_or(false);
    if routed || workers_dev {
        Ok(None)
    } else {
        Ok(Some(base))
    }
}
fn write_state(path: &Path, config: &Value) -> Result<()> {
    validate_state(path)?;
    let parent = path
        .parent()
        .ok_or_else(|| failure("resolving server state"))?;
    fs::create_dir_all(parent).map_err(|_| failure("creating external state directory"))?;
    let mut public = config.clone();
    public.as_object_mut().unwrap().remove("secrets");
    if public["vars"].get("MEMORY_API_KEY").is_some() {
        bail!("Configuration must not store MEMORY_API_KEY in vars.");
    }
    crate::common::atomic_write(
        path,
        format!("{}\n", serde_json::to_string_pretty(&public)?).as_bytes(),
        true,
    )
    .map_err(|_| failure("saving external server state"))
}

fn execute(
    t: &dyn Transport,
    o: &Options,
    mut config: Value,
    state: &Path,
    key: Option<&str>,
) -> Result<()> {
    validate_output(o, state)?;
    validate_config_fields(&config)?;
    let explicit_base = explicit_base_url(o, &config)?;
    let account = if let Some(a) = o.account.as_deref().or(config["account_id"].as_str()) {
        a.to_owned()
    } else {
        let accounts = list(t, "/accounts")?;
        if accounts.len() != 1 {
            bail!("Specify --account-id when the token can access zero or multiple accounts.");
        }
        accounts[0]["id"]
            .as_str()
            .ok_or_else(|| failure("selecting account"))?
            .into()
    };
    if !identifier(&account) {
        bail!("Invalid Cloudflare account ID.");
    }
    let prefix = format!("/accounts/{account}");
    let dbpath = format!("{prefix}/d1/database");
    let vpath = format!("{prefix}/vectorize/v2/indexes");
    let databases = list(t, &dbpath)?;
    let vectors = list(t, &vpath)?;
    let workers = list(t, &format!("{prefix}/workers/scripts"))?;
    let old_db = binding(&config, "d1_databases", "DB");
    let migration_table = if let Some(value) = old_db.and_then(|db| db.get("migrations_table")) {
        value
            .as_str()
            .ok_or_else(|| anyhow!("migrations_table must be a nonempty string."))?
    } else {
        "d1_migrations"
    }
    .to_owned();
    quoted_table(&migration_table)?;
    let mut primary_db = old_db.cloned().unwrap_or(json!({}));
    let old_vector = binding(&config, "vectorize", "MEMORY_VECTORS");
    let worker = choose(&o.worker, config["name"].as_str(), &workers)?;
    let database = choose(
        &o.database,
        old_db.and_then(|v| v["database_name"].as_str()),
        &databases,
    )?;
    let vector = choose(
        &o.vector,
        old_vector.and_then(|v| v["index_name"].as_str()),
        &vectors,
    )?;
    let mut db = find(&databases, &database)?.cloned();
    let v = find(&vectors, &vector)?;
    if o.database.is_none()
        && let Some(old) = old_db
    {
        if db.is_none()
            || old["database_id"]
                .as_str()
                .is_some_and(|id| db.as_ref().unwrap()["uuid"] != id)
        {
            bail!("Configured D1 database is missing or has a conflicting ID.");
        }
    }
    if o.vector.is_none() && old_vector.is_some() && v.is_none() {
        bail!("Configured Vectorize index is missing.");
    }
    if v.is_some() {
        vector_check(t, &prefix, &vector)?;
    }
    let workerpath = format!("{prefix}/workers/scripts/{worker}");
    let worker_exists = workers
        .iter()
        .any(|w| w["id"] == worker || w["name"] == worker);
    let has_key = if worker_exists {
        t.api("GET", &format!("{workerpath}/secrets"), None)?["result"]
            .as_array()
            .ok_or_else(|| failure("reading Worker secrets"))?
            .iter()
            .any(|s| s["name"] == "MEMORY_API_KEY")
    } else {
        false
    };
    let existing = if worker_exists {
        t.api("GET", &format!("{workerpath}/settings"), None)?["result"].clone()
    } else {
        json!({})
    };
    if worker_exists {
        let domain = t.api("GET", &format!("{workerpath}/subdomain"), None)?;
        if !domain["result"]["enabled"].is_boolean()
            || !domain["result"]["previews_enabled"].is_boolean()
        {
            return Err(failure("reading existing Worker subdomain settings"));
        }
        if config.get("workers_dev").is_none() {
            config["workers_dev"] = domain["result"]["enabled"].clone();
        }
        if config.get("preview_urls").is_none() {
            config["preview_urls"] = domain["result"]["previews_enabled"].clone();
        }
        let schedules = t.api("GET", &format!("{workerpath}/schedules"), None)?;
        let remote = schedules["result"]["schedules"]
            .as_array()
            .or_else(|| schedules["result"].as_array())
            .ok_or_else(|| failure("reading existing schedules"))?;
        let mut crons = config["triggers"]["crons"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        for schedule in remote {
            if let Some(cron) = schedule["cron"].as_str() {
                if !crons.contains(&json!(cron)) {
                    crons.push(json!(cron));
                }
            }
        }
        config["triggers"] = json!({"crons":crons});
    }
    let route_changes = plan_routes(t, &prefix, &account, &worker, &config)?;
    metadata_existing(&config, "pending", &vector, key, &existing)?;
    println!(
        "Mode: {}\nCloudflare authentication: ready\nD1: {}\nVectorize: {}\nWorker: {}\nMEMORY_API_KEY: {}",
        if o.apply {
            "apply"
        } else {
            "dry run (read-only; pass --apply to make changes)"
        },
        if db.is_some() { "reuse" } else { "create" },
        if v.is_some() { "reuse" } else { "create" },
        worker,
        if key.is_some() {
            "supplied (hidden)"
        } else if has_key {
            "preserve existing"
        } else {
            "required before apply"
        }
    );
    if !o.apply {
        return Ok(());
    }
    if key.is_none() && !has_key {
        bail!(
            "MEMORY_API_KEY is not available on the Worker. Supply it using --api-key-env before applying."
        );
    }
    // Validate configuration and state location before any remote mutation.
    validate_state(state)?;
    config["account_id"] = json!(account);
    config["name"] = json!(worker);
    write_state(state, &config)?;
    if db.is_none() {
        let mut body = json!({"name":database});
        if let Some(l) = &o.location {
            body["primary_location_hint"] = json!(l);
        }
        if let Some(j) = &o.jurisdiction {
            body["jurisdiction"] = json!(j);
        }
        // A failed response may follow successful creation. Rediscovery resolves it safely.
        let created = t.api("POST", &dbpath, Some(body));
        db = Some(rediscover(t, &dbpath, &database).map_err(|_| {
            created
                .err()
                .unwrap_or_else(|| failure("discovering created D1 database"))
        })?);
    }
    let id = db.as_ref().unwrap()["uuid"]
        .as_str()
        .ok_or_else(|| failure("reading D1 ID"))?
        .to_owned();
    if !identifier(&id) {
        bail!("Invalid D1 ID.");
    }
    primary_db["binding"] = json!("DB");
    primary_db["database_name"] = json!(database);
    primary_db["database_id"] = json!(id);
    primary_db["migrations_dir"] = json!("migrations");
    replace_binding(&mut config, "d1_databases", "DB", primary_db);
    // Persist D1 immediately so a later Vectorize failure resumes the same database.
    write_state(state, &config)?;
    if v.is_none() {
        let created = t.api(
            "POST",
            &vpath,
            Some(json!({"name":vector,"config":{"dimensions":1024,"metric":"cosine"}})),
        );
        rediscover(t, &vpath, &vector).map_err(|_| {
            created
                .err()
                .unwrap_or_else(|| failure("discovering created Vectorize index"))
        })?;
    }
    vector_check(t, &prefix, &vector)?;
    replace_binding(
        &mut config,
        "vectorize",
        "MEMORY_VECTORS",
        json!({"binding":"MEMORY_VECTORS","index_name":vector}),
    );
    write_state(state, &config)?;
    migrate_table(t, &prefix, &id, &migration_table)?;
    println!("D1 migrations: applied");
    // Upload sets the supplied secret together with the first real Worker, avoiding
    // an unauthenticated placeholder deployment. Existing unknown secrets survive.
    t.upload(
        &workerpath,
        metadata_existing(&config, &id, &vector, key, &existing)?,
    )?;
    for change in route_changes.changes {
        t.api(&change.method, &change.path, Some(change.body))?;
    }
    t.api("POST",&format!("{workerpath}/subdomain"),Some(json!({"enabled":config["workers_dev"]!=false,"previews_enabled":config["preview_urls"]==true})))?;
    let mut crons = config["triggers"]["crons"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    for cron in CRONS {
        if !crons.contains(&json!(cron)) {
            crons.push(json!(cron));
        }
    }
    t.api(
        "PUT",
        &format!("{workerpath}/schedules"),
        Some(Value::Array(
            crons.iter().map(|c| json!({"cron":c})).collect(),
        )),
    )?;
    config["triggers"] = json!({"crons":crons});
    let base = if let Some(base) = &explicit_base {
        Some(base.clone())
    } else if let Some(base) = route_changes.public_endpoint {
        Some(endpoint(&base)?)
    } else if config["workers_dev"] != false {
        let sub = t.api("GET", &format!("{prefix}/workers/subdomain"), None)?;
        let s = sub["result"]["subdomain"]
            .as_str()
            .ok_or_else(|| failure("reading workers.dev subdomain"))?;
        if !valid_name(s) {
            bail!("Invalid workers.dev subdomain.");
        }
        Some(format!("https://{worker}.{s}.workers.dev"))
    } else {
        None
    };
    config["base_url_source"] = json!(if explicit_base.is_some() {
        "explicit"
    } else {
        "discovered"
    });
    if let Some(base) = &base {
        config["base_url"] = json!(base);
    } else {
        config.as_object_mut().unwrap().remove("base_url");
    }
    write_state(state, &config)?;
    if let Some(base) = base {
        t.verify(&base, key)?;
        println!(
            "Deployment health: ready{}",
            if key.is_some() {
                "; authenticated session and MCP: ready"
            } else {
                "; authenticated checks withheld (owner key not supplied)"
            }
        );
    } else {
        println!(
            "Deployment complete; endpoint verification withheld: supply --base-url for the existing custom domain."
        );
    }
    Ok(())
}

fn verify_endpoint(client: &Client, base: &str, key: Option<&str>) -> Result<()> {
    let health = client
        .get(format!("{base}/health"))
        .send()
        .map_err(|_| failure("verifying deployment health"))?;
    if !health.status().is_success() {
        return Err(failure("verifying deployment health"));
    }
    health
        .bytes()
        .map_err(|_| failure("reading deployment health"))?;
    let Some(key) = key else {
        return Ok(());
    };
    let session = client
        .get(format!("{base}/v3/session"))
        .bearer_auth(key)
        .send()
        .map_err(|_| failure("verifying authenticated session"))?;
    if !session.status().is_success() {
        bail!("Authenticated session verification failed.");
    }
    session
        .bytes()
        .map_err(|_| failure("reading authenticated session"))?;
    let rpc = |id: u64, method: &str, params: Value, version: Option<&str>| -> Result<Value> {
        let mut r = client
            .post(format!("{base}/mcp"))
            .bearer_auth(key)
            .header("Accept", "application/json, text/event-stream")
            .json(&json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}));
        if let Some(version) = version {
            r = r.header("MCP-Protocol-Version", version);
        }
        let r = r.send().map_err(|_| failure("verifying remote MCP"))?;
        let status = r.status();
        let v: Value = r.json().map_err(|_| failure("verifying remote MCP"))?;
        if !status.is_success()
            || v["jsonrpc"] != "2.0"
            || v["id"] != id
            || v.get("error").is_some()
            || !v["result"].is_object()
        {
            bail!("Remote MCP verification failed.");
        }
        Ok(v["result"].clone())
    };
    let init = rpc(
        1,
        "initialize",
        json!({"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"remnifold-setup","version":"1"}}),
        None,
    )?;
    let version = init["protocolVersion"]
        .as_str()
        .filter(|s| ["2025-03-26", "2025-06-18", "2025-11-25"].contains(s))
        .ok_or_else(|| anyhow!("Remote MCP initialize verification failed."))?;
    let tools = rpc(2, "tools/list", json!({}), Some(version))?;
    if !["search_memory", "getDocument", "add_memory"]
        .iter()
        .all(|n| {
            tools["tools"]
                .as_array()
                .is_some_and(|ts| ts.iter().any(|t| t["name"] == *n))
        })
    {
        bail!("Remote MCP tool discovery verification failed.");
    }
    Ok(())
}
pub fn run(args: &[String]) -> Result<()> {
    let mut o = parse(args)?;
    if o.help {
        print!("{}", crate::locale::tr("server_setup.help"));
        return Ok(());
    }
    let state = state_path(&o)?;
    let discovered = if o.config.is_none() && !state.exists() {
        discover_config()?
    } else {
        None
    };
    let config = load_setup_config(&mut o, &state, discovered)?;
    let token = if o.token_stdin {
        let mut token = String::new();
        io::stdin()
            .take(65537)
            .read_to_string(&mut token)
            .map_err(|_| failure("reading Cloudflare token"))?;
        token.trim().to_owned()
    } else {
        env::var("CLOUDFLARE_API_TOKEN").unwrap_or_default()
    };
    if token.is_empty() || token.len() > 65536 || token.chars().any(char::is_control) {
        bail!(
            "Supply CLOUDFLARE_API_TOKEN or --token-stdin (Cloudflare API token, not Wrangler OAuth)."
        );
    }
    let key = env::var(&o.key_env)
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    let client = Client::builder()
        .timeout(Duration::from_secs(15))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|_| failure("initializing HTTP client"))?;
    execute(&Http { client, token }, &o, config, &state, key.as_deref())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    struct Fixture {
        calls: RefCell<Vec<(String, String, Option<Value>)>>,
        db: RefCell<bool>,
        vector: RefCell<bool>,
        existing: bool,
        worker_name: String,
        remote_settings: RefCell<Value>,
        remote_subdomain: RefCell<Value>,
        remote_crons: RefCell<Vec<Value>>,
        domains: RefCell<Vec<Value>>,
        routes: RefCell<Vec<Value>>,
        owner_key: RefCell<String>,
        upload_failure: bool,
        import_resume: u8,
        dims: u64,
        create_failure: bool,
        imported: RefCell<String>,
        applied: bool,
        ledger_name: String,
    }
    impl Fixture {
        fn new() -> Self {
            Self {
                calls: RefCell::new(vec![]),
                db: RefCell::new(false),
                vector: RefCell::new(false),
                existing: false,
                worker_name: "remnifold".into(),
                remote_settings: RefCell::new(json!({"bindings":[]})),
                remote_subdomain: RefCell::new(json!({"enabled":true,"previews_enabled":false})),
                remote_crons: RefCell::new(vec![]),
                domains: RefCell::new(vec![]),
                routes: RefCell::new(vec![]),
                owner_key: RefCell::new("fixture-old-key".into()),
                upload_failure: false,
                import_resume: 0,
                dims: 1024,
                create_failure: false,
                imported: RefCell::new(String::new()),
                applied: false,
                ledger_name: "d1_migrations".into(),
            }
        }
    }
    impl Transport for Fixture {
        fn api(&self, m: &str, p: &str, b: Option<Value>) -> Result<Value> {
            self.calls
                .borrow_mut()
                .push((m.into(), p.into(), b.clone()));
            let path = p.split('?').next().unwrap();
            let body = b.unwrap_or(Value::Null);
            let r = if path == "/accounts" {
                json!([{"id":"account"}])
            } else if path == "/zones" {
                json!([{"id":"zone-id","name":"example.test"}])
            } else if path.ends_with("/workers/domains") {
                if m == "PUT" {
                    self.domains
                        .borrow_mut()
                        .retain(|d| d["hostname"] != body["hostname"]);
                    self.domains.borrow_mut().push(body.clone());
                }
                json!(*self.domains.borrow())
            } else if path.ends_with("/workers/routes") {
                if m == "POST" {
                    self.routes.borrow_mut().push(body.clone());
                }
                json!(*self.routes.borrow())
            } else if path.ends_with("/settings") {
                self.remote_settings.borrow().clone()
            } else if path.ends_with("/d1/database") {
                if m == "POST" {
                    *self.db.borrow_mut() = true;
                    if self.create_failure {
                        return Err(failure("creating D1"));
                    }
                }
                if *self.db.borrow() {
                    json!([{"name":"remnifold","uuid":"database-id"}])
                } else {
                    json!([])
                }
            } else if path.ends_with("/vectorize/v2/indexes") {
                if m == "POST" {
                    *self.vector.borrow_mut() = true;
                }
                if *self.vector.borrow() {
                    json!([{"name":"remnifold"}])
                } else {
                    json!([])
                }
            } else if path.ends_with("/vectorize/v2/indexes/remnifold") {
                json!({"config":{"dimensions":self.dims,"metric":"cosine"}})
            } else if path.ends_with("/workers/scripts") {
                if self.existing {
                    json!([{"id":self.worker_name}])
                } else {
                    json!([])
                }
            } else if path.ends_with("/secrets") {
                if m == "PUT" {
                    *self.owner_key.borrow_mut() = body["text"].as_str().unwrap().into();
                }
                json!([{"name":"MEMORY_API_KEY"}])
            } else if path.ends_with("/query") {
                let sql = body["sql"].as_str().unwrap();
                let rows = if sql.contains("sqlite_master") && self.applied {
                    json!([{"name":self.ledger_name}])
                } else if sql
                    == format!(
                        "SELECT name FROM {}",
                        quoted_table(&self.ledger_name).unwrap()
                    )
                {
                    json!(
                        crate::embedded::MIGRATIONS
                            .iter()
                            .map(|(name, _)| json!({"name":name}))
                            .collect::<Vec<_>>()
                    )
                } else {
                    json!([])
                };
                json!([{"success":true,"results":rows}])
            } else if path.ends_with("/import") {
                if body["action"] == "init" {
                    match self.import_resume {
                        1 => json!({"status":"active","at_bookmark":"bookmark"}),
                        2 => json!({"status":"complete","success":true}),
                        _ => {
                            json!({"filename":"fixture.sql","upload_url":"https://fixture.r2.cloudflarestorage.com/sql"})
                        }
                    }
                } else {
                    json!({"status":"complete","success":true})
                }
            } else if path.ends_with("/workers/subdomain") {
                json!({"subdomain":"fixture"})
            } else if path.ends_with("/schedules") {
                if m == "PUT" {
                    *self.remote_crons.borrow_mut() = body.as_array().unwrap().clone();
                }
                json!({"schedules":*self.remote_crons.borrow()})
            } else if path.ends_with("/subdomain") {
                if m == "POST" {
                    *self.remote_subdomain.borrow_mut() = body;
                }
                self.remote_subdomain.borrow().clone()
            } else {
                panic!("unexpected fixture request {m} {p}")
            };
            Ok(json!({"success":true,"result":r}))
        }
        fn upload(&self, path: &str, body: Value) -> Result<()> {
            if self.upload_failure {
                return Err(failure("uploading Worker fixture"));
            }
            if let Some(key) = body["bindings"]
                .as_array()
                .unwrap()
                .iter()
                .find(|b| b["name"] == "MEMORY_API_KEY")
                .and_then(|b| b["text"].as_str())
            {
                *self.owner_key.borrow_mut() = key.into();
            }
            let mut stored = body.clone();
            if let Some(previous) = self.remote_settings.borrow()["bindings"].as_array() {
                for binding in previous {
                    if body["keep_bindings"]
                        .as_array()
                        .is_some_and(|types| types.contains(&binding["type"]))
                        && !stored["bindings"]
                            .as_array()
                            .unwrap()
                            .iter()
                            .any(|b| b["name"] == binding["name"])
                    {
                        stored["bindings"]
                            .as_array_mut()
                            .unwrap()
                            .push(binding.clone());
                    }
                }
            }
            *self.remote_settings.borrow_mut() = stored;
            self.calls
                .borrow_mut()
                .push(("UPLOAD".into(), path.into(), Some(body)));
            Ok(())
        }
        fn sql_upload(&self, _: &str, sql: &str) -> Result<()> {
            *self.imported.borrow_mut() = sql.into();
            Ok(())
        }
        fn verify(&self, base: &str, key: Option<&str>) -> Result<()> {
            self.calls.borrow_mut().push((
                "VERIFY".into(),
                base.into(),
                Some(json!({"key_supplied":key.is_some()})),
            ));
            Ok(())
        }
    }
    fn args(xs: &[&str]) -> Vec<String> {
        xs.iter().map(|x| x.to_string()).collect()
    }
    fn state() -> PathBuf {
        env::temp_dir()
            .join(format!("remnifold-provision-{}", uuid::Uuid::new_v4()))
            .join("config.json")
    }
    #[test]
    fn argument_boundaries() {
        for a in [
            args(&["--worker-name", "Bad name"]),
            args(&["--location", "apac", "--jurisdiction", "eu"]),
            args(&["--base-url", "http://example.com"]),
            args(&["--base-url", "https://user:secret@example.com"]),
            args(&["--config", "relative.json"]),
            args(&["--api-key-env", "BAD-NAME"]),
            args(&["--profile", "legacy"]),
        ] {
            assert!(parse(&a).is_err());
        }
        assert!(parse(&args(&["--base-url", "http://localhost:9000"])).is_ok());
    }
    #[test]
    fn dry_run_is_read_only() {
        let f = Fixture::new();
        let p = state();
        execute(&f, &parse(&[]).unwrap(), json!({}), &p, None).unwrap();
        assert!(!p.exists());
        assert!(f.calls.borrow().iter().all(|(m, _, _)| m == "GET"));
    }
    #[test]
    fn missing_owner_key_rejects_before_creating() {
        let f = Fixture::new();
        assert!(
            execute(
                &f,
                &parse(&args(&["--apply"])).unwrap(),
                json!({}),
                &state(),
                None
            )
            .is_err()
        );
        assert!(f.calls.borrow().iter().all(|(m, _, _)| m == "GET"));
    }
    #[test]
    fn conflicting_database_id_rejects() {
        let f = Fixture::new();
        *f.db.borrow_mut() = true;
        let c = json!({"d1_databases":[{"binding":"DB","database_name":"remnifold","database_id":"wrong"}]});
        assert!(
            execute(&f, &parse(&[]).unwrap(), c, &state(), None)
                .unwrap_err()
                .to_string()
                .contains("conflicting")
        );
    }
    #[test]
    fn missing_configured_vector_rejects() {
        let f = Fixture::new();
        let c = json!({"vectorize":[{"binding":"MEMORY_VECTORS","index_name":"remnifold"}]});
        assert!(execute(&f, &parse(&[]).unwrap(), c, &state(), None).is_err());
    }
    #[test]
    fn incompatible_vector_rejects() {
        let mut f = Fixture::new();
        *f.vector.borrow_mut() = true;
        f.dims = 768;
        assert!(
            execute(&f, &parse(&[]).unwrap(), json!({}), &state(), None)
                .unwrap_err()
                .to_string()
                .contains("1024")
        );
    }
    #[test]
    fn legacy_priority_and_explicit_names() {
        let rows = vec![
            json!({"name":"cloudflare-supermemory"}),
            json!({"name":"kagayoi-memory"}),
        ];
        assert_eq!(choose(&None, None, &rows).unwrap(), "kagayoi-memory");
        assert_eq!(choose(&None, Some("custom"), &rows).unwrap(), "custom");
        assert_eq!(
            choose(&Some("explicit".into()), Some("custom"), &rows).unwrap(),
            "explicit"
        );
    }
    #[test]
    fn create_response_failure_recovers_by_discovery() {
        let mut f = Fixture::new();
        f.create_failure = true;
        let p = state();
        execute(
            &f,
            &parse(&args(&["--apply"])).unwrap(),
            json!({}),
            &p,
            Some("owner-secret"),
        )
        .unwrap();
        assert!(p.exists());
        assert!(!fs::read_to_string(&p).unwrap().contains("owner-secret"));
    }
    #[test]
    fn apply_sets_bindings_crons_and_verifies() {
        let f = Fixture::new();
        execute(
            &f,
            &parse(&args(&["--apply"])).unwrap(),
            json!({"triggers":{"crons":["0 1 * * *"]},"vars":{"CUSTOM":"preserved"}}),
            &state(),
            Some("owner-secret"),
        )
        .unwrap();
        let calls = f.calls.borrow();
        let upload = calls
            .iter()
            .find(|(m, _, _)| m == "UPLOAD")
            .unwrap()
            .2
            .as_ref()
            .unwrap();
        assert!(
            upload["bindings"]
                .as_array()
                .unwrap()
                .iter()
                .any(|v| v["name"] == "MEMORY_API_KEY" && v["text"] == "owner-secret")
        );
        assert!(
            upload["bindings"]
                .as_array()
                .unwrap()
                .iter()
                .any(|v| v["name"] == "CUSTOM")
        );
        let cron = calls
            .iter()
            .find(|(_, p, _)| p.ends_with("/schedules"))
            .unwrap()
            .2
            .as_ref()
            .unwrap();
        assert_eq!(cron.as_array().unwrap().len(), 3);
        assert!(calls.iter().any(|(m, _, _)| m == "VERIFY"));
    }
    #[test]
    fn existing_secret_is_preserved_without_key() {
        let mut f = Fixture::new();
        f.existing = true;
        execute(
            &f,
            &parse(&args(&["--apply"])).unwrap(),
            json!({}),
            &state(),
            None,
        )
        .unwrap();
        let calls = f.calls.borrow();
        let upload = calls
            .iter()
            .find(|(m, _, _)| m == "UPLOAD")
            .unwrap()
            .2
            .as_ref()
            .unwrap();
        assert_eq!(
            upload["keep_bindings"],
            json!(["secret_text", "secret_key"])
        );
        assert!(
            !upload["bindings"]
                .as_array()
                .unwrap()
                .iter()
                .any(|b| b["name"] == "MEMORY_API_KEY")
        );
        assert!(
            calls
                .iter()
                .any(|(m, _, b)| m == "VERIFY" && b.as_ref().unwrap()["key_supplied"] == false)
        );
    }
    #[test]
    fn legacy_workers_are_reused_without_resupplying_owner_key() {
        for name in ["kagayoi-memory", "cloudflare-supermemory"] {
            let mut f = Fixture::new();
            f.existing = true;
            f.worker_name = name.into();
            let path = state();
            execute(
                &f,
                &parse(&args(&["--apply"])).unwrap(),
                json!({}),
                &path,
                None,
            )
            .unwrap();
            let calls = f.calls.borrow();
            let upload = calls
                .iter()
                .find(|(method, _, _)| method == "UPLOAD")
                .unwrap();
            assert!(upload.1.ends_with(&format!("/scripts/{name}")));
            assert!(
                !calls
                    .iter()
                    .any(|(_, path, _)| path.contains("/scripts/remnifold"))
            );
            assert_eq!(read_config(&path).unwrap()["name"], name);
        }
    }
    #[test]
    fn migration_ledger_prevents_reapplication() {
        let mut f = Fixture::new();
        f.applied = true;
        assert!(
            migration_sql(&f, "/accounts/account", "database-id")
                .unwrap()
                .is_empty()
        );
        migrate(&f, "/accounts/account", "database-id").unwrap();
        assert!(
            !f.calls
                .borrow()
                .iter()
                .any(|(_, p, _)| p.ends_with("/import"))
        );
    }
    #[test]
    fn migration_sql_is_one_import_including_triggers_and_ledger() {
        let f = Fixture::new();
        migrate(&f, "/accounts/account", "database-id").unwrap();
        let sql = f.imported.borrow();
        assert!(sql.contains("CREATE TRIGGER"));
        for (name, body) in crate::embedded::MIGRATIONS {
            assert!(sql.contains(body));
            assert!(sql.contains(&format!("VALUES ('{name}')")));
        }
        let db = rusqlite::Connection::open_in_memory().unwrap();
        db.execute_batch(&sql).unwrap();
        let n: i64 = db
            .query_row("SELECT count(*) FROM d1_migrations", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, crate::embedded::MIGRATIONS.len() as i64);
    }
    #[test]
    fn vars_cannot_expose_owner_key() {
        assert!(
            metadata(
                &json!({"vars":{"MEMORY_API_KEY":"secret"}}),
                "id",
                "index",
                None
            )
            .is_err()
        );
    }
    #[test]
    fn existing_remote_bindings_settings_crons_and_subdomain_survive_upload() {
        let mut f = Fixture::new();
        f.existing = true;
        *f.remote_settings.borrow_mut() = json!({"compatibility_date":"2026-08-01","compatibility_flags":["nodejs_compat"],"limits":{"cpu_ms":50},"bindings":[{"name":"CACHE","type":"kv_namespace","namespace_id":"kv-id"},{"name":"BUCKET","type":"r2_bucket","bucket_name":"uploads"},{"name":"SERVICE","type":"service","service":"other-worker"},{"name":"QUEUE","type":"queue","queue_name":"jobs"},{"name":"OTHER_DB","type":"d1","id":"other-id"},{"name":"AI_ENRICHMENT_MODE","type":"plain_text","text":"off"},{"name":"OTHER_SECRET","type":"secret_text"},{"name":"KEY","type":"secret_key"}]});
        *f.remote_subdomain.borrow_mut() = json!({"enabled":false,"previews_enabled":true});
        *f.remote_crons.borrow_mut() = vec![json!({"cron":"0 9 * * *"})];
        execute(
            &f,
            &parse(&args(&["--apply"])).unwrap(),
            json!({"kv_namespaces":[{"binding":"CACHE","id":"replacement"}]}),
            &state(),
            None,
        )
        .unwrap();
        let uploaded = f.remote_settings.borrow();
        let bindings = uploaded["bindings"].as_array().unwrap();
        for name in [
            "CACHE",
            "BUCKET",
            "SERVICE",
            "QUEUE",
            "OTHER_DB",
            "AI_ENRICHMENT_MODE",
            "OTHER_SECRET",
            "KEY",
        ] {
            assert!(bindings.iter().any(|b| b["name"] == name));
        }
        assert_eq!(
            bindings.iter().find(|b| b["name"] == "CACHE").unwrap()["namespace_id"],
            "replacement"
        );
        assert_eq!(
            bindings
                .iter()
                .find(|b| b["name"] == "AI_ENRICHMENT_MODE")
                .unwrap()["text"],
            "off"
        );
        assert_eq!(
            uploaded["keep_bindings"],
            json!(["secret_text", "secret_key"])
        );
        assert_eq!(uploaded["compatibility_flags"], json!(["nodejs_compat"]));
        assert_eq!(uploaded["compatibility_date"], "2026-08-01");
        assert_eq!(uploaded["limits"]["cpu_ms"], 50);
        assert_eq!(f.remote_subdomain.borrow()["enabled"], false);
        assert_eq!(f.remote_subdomain.borrow()["previews_enabled"], true);
        assert!(
            f.remote_crons
                .borrow()
                .iter()
                .any(|c| c["cron"] == "0 9 * * *")
        );
        assert_eq!(f.owner_key.borrow().as_str(), "fixture-old-key");
    }
    #[test]
    fn unsupported_binding_or_setting_rejects_before_remote_changes() {
        for unsupported_remote in [false, true] {
            let mut f = Fixture::new();
            f.existing = true;
            let config = if unsupported_remote {
                *f.remote_settings.borrow_mut() = json!({"bindings":[{"name":"OBJECT","type":"durable_object_namespace","namespace_id":"opaque"}]});
                json!({})
            } else {
                json!({"assets":{"directory":"public"}})
            };
            assert!(
                execute(
                    &f,
                    &parse(&args(&["--apply"])).unwrap(),
                    config,
                    &state(),
                    None
                )
                .is_err()
            );
            assert!(f.calls.borrow().iter().all(|(m, _, _)| m == "GET"));
        }
    }
    #[test]
    fn owner_key_changes_only_with_successful_worker_upload() {
        let mut f = Fixture::new();
        f.existing = true;
        f.upload_failure = true;
        assert!(
            execute(
                &f,
                &parse(&args(&["--apply"])).unwrap(),
                json!({}),
                &state(),
                Some("fixture-new-key")
            )
            .is_err()
        );
        assert_eq!(f.owner_key.borrow().as_str(), "fixture-old-key");
        assert!(
            !f.calls
                .borrow()
                .iter()
                .any(|(m, p, _)| m == "PUT" && p.ends_with("/secrets"))
        );
    }
    #[test]
    fn all_local_binding_types_and_vars_reject_reserved_names_or_duplicates_before_changes() {
        for config in [
            json!({"d1_databases":[{"binding":"AI","database_id":"aux-id"}]}),
            json!({"vectorize":[{"binding":"MEMORY_API_KEY","index_name":"index"}]}),
            json!({"d1_databases":[{"binding":"DB"},{"binding":"DB"}]}),
            json!({"vectorize":[{"binding":"MEMORY_VECTORS"},{"binding":"MEMORY_VECTORS"}]}),
            json!({"services":[{"binding":"X","service":"other"}],"vars":{"X":"duplicate"}}),
            json!({"d1_databases":[{"binding":"X","database_id":"aux-id"}],"kv_namespaces":[{"binding":"X","id":"namespace"}]}),
            json!({"queues":{"producers":[{"binding":"DB","queue":"queue"}]}}),
            json!({"ai":{"binding":"OTHER"}}),
        ] {
            let f = Fixture::new();
            assert!(
                execute(
                    &f,
                    &parse(&args(&["--apply"])).unwrap(),
                    config,
                    &state(),
                    Some("fixture-key")
                )
                .is_err()
            );
            assert!(f.calls.borrow().iter().all(|(m, _, _)| m == "GET"));
        }
        for existing in [
            json!({"bindings":[{"name":"AI","type":"d1","id":"id"}]}),
            json!({"bindings":[{"name":"MEMORY_API_KEY","type":"plain_text","text":"bad"}]}),
            json!({"bindings":[{"name":"X","type":"plain_text","text":"one"},{"name":"X","type":"plain_text","text":"two"}]}),
        ] {
            assert!(metadata_existing(&json!({}), "id", "index", None, &existing).is_err());
        }
    }
    #[test]
    fn custom_domain_flags_match_config_or_preserve_existing_state() {
        let options = parse(&args(&["--apply"])).unwrap();
        for existing in [false, true] {
            let f = Fixture::new();
            if existing {
                f.domains.borrow_mut().push(json!({"hostname":"preview.example.test","service":"remnifold","zone_id":"zone-id","enabled":true,"previews_enabled":false}));
            }
            execute(&f,&options,json!({"workers_dev":false,"routes":[{"pattern":"preview.example.test","custom_domain":true,"enabled":false,"previews_enabled":true}]}),&state(),Some("fixture-key")).unwrap();
            let domains = f.domains.borrow();
            let domain = domains
                .iter()
                .find(|d| d["hostname"] == "preview.example.test")
                .unwrap();
            assert_eq!(domain["enabled"], false);
            assert_eq!(domain["previews_enabled"], true);
            assert!(!f.calls.borrow().iter().any(|(m, _, _)| m == "VERIFY"));
        }
        let f = Fixture::new();
        f.domains.borrow_mut().push(json!({"hostname":"preview.example.test","service":"remnifold","zone_id":"zone-id","enabled":false,"previews_enabled":true}));
        execute(&f,&options,json!({"workers_dev":false,"routes":[{"pattern":"preview.example.test","custom_domain":true}]}),&state(),Some("fixture-key")).unwrap();
        assert!(
            !f.calls
                .borrow()
                .iter()
                .any(|(m, p, _)| m == "PUT" && p.ends_with("/domains"))
        );
        assert_eq!(f.domains.borrow()[0]["enabled"], false);
        assert_eq!(f.domains.borrow()[0]["previews_enabled"], true);
    }
    #[test]
    fn invalid_route_types_and_domain_routing_states_reject_before_changes() {
        for route in [
            json!({"pattern":"preview.example.test","custom_domain":"true"}),
            json!({"pattern":"preview.example.test","custom_domain":true,"enabled":"false"}),
            json!({"pattern":"preview.example.test","custom_domain":true,"enabled":false,"previews_enabled":false}),
            json!({"pattern":"api.example.test/*","enabled":false}),
            json!({"pattern":"preview.example.test","custom_domain":true,"unknown":true}),
        ] {
            let f = Fixture::new();
            assert!(
                execute(
                    &f,
                    &parse(&args(&["--apply"])).unwrap(),
                    json!({"routes":[route]}),
                    &state(),
                    Some("fixture-key")
                )
                .is_err()
            );
            assert!(f.calls.borrow().iter().all(|(m, _, _)| m == "GET"));
        }
    }
    #[test]
    fn custom_migration_ledger_is_quoted_and_preserved_without_reapplying_history() {
        let mut f = Fixture::new();
        f.applied = true;
        f.ledger_name = "custom\"'; DROP TABLE memories; --".into();
        assert!(
            migration_sql_table(&f, "/accounts/account", "database-id", &f.ledger_name)
                .unwrap()
                .is_empty()
        );
        *f.db.borrow_mut() = true;
        let path = state();
        execute(&f,&parse(&args(&["--apply"])).unwrap(),json!({"d1_databases":[{"binding":"DB","database_name":"remnifold","database_id":"database-id","migrations_table":f.ledger_name}]}),&path,Some("fixture-key")).unwrap();
        assert!(
            !f.calls
                .borrow()
                .iter()
                .any(|(_, p, _)| p.ends_with("/import"))
        );
        assert_eq!(
            read_config(&path).unwrap()["d1_databases"][0]["migrations_table"],
            f.ledger_name
        );
        let fresh = Fixture::new();
        let sql = migration_sql_table(&fresh, "/accounts/account", "database-id", &f.ledger_name)
            .unwrap();
        let db = rusqlite::Connection::open_in_memory().unwrap();
        db.execute_batch(&sql).unwrap();
        let count: i64 = db
            .query_row(
                &format!(
                    "SELECT count(*) FROM {}",
                    quoted_table(&f.ledger_name).unwrap()
                ),
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(count, crate::embedded::MIGRATIONS.len() as i64);
        assert!(db.prepare("SELECT id FROM memories").is_ok());
        assert!(quoted_table("").is_err());
        assert!(quoted_table("bad\0name").is_err());
    }
    #[test]
    fn persisted_discovery_is_recomputed_for_current_worker_and_custom_domain() {
        let f = Fixture::new();
        let path = state();
        let apply = parse(&args(&["--apply"])).unwrap();
        execute(&f, &apply, json!({}), &path, Some("fixture-key")).unwrap();
        let config = read_config(&path).unwrap();
        assert_eq!(config["base_url_source"], "discovered");
        assert_eq!(config["base_url"], "https://remnifold.fixture.workers.dev");
        f.calls.borrow_mut().clear();
        execute(
            &f,
            &parse(&args(&["--apply", "--worker-name", "other"])).unwrap(),
            config,
            &path,
            Some("fixture-key"),
        )
        .unwrap();
        assert!(
            f.calls
                .borrow()
                .iter()
                .any(|(m, p, _)| m == "VERIFY" && p == "https://other.fixture.workers.dev")
        );
        assert!(
            !f.calls
                .borrow()
                .iter()
                .any(|(m, p, _)| m == "VERIFY" && p == "https://remnifold.fixture.workers.dev")
        );
        let mut config = read_config(&path).unwrap();
        config["routes"] = json!([{"pattern":"current.example.test","custom_domain":true}]);
        f.calls.borrow_mut().clear();
        execute(&f, &apply, config, &path, Some("fixture-key")).unwrap();
        assert!(
            f.calls
                .borrow()
                .iter()
                .any(|(m, p, _)| m == "VERIFY" && p == "https://current.example.test")
        );
    }
    #[test]
    fn explicit_url_provenance_and_legacy_endpoint_settings_remain_authoritative() {
        let f = Fixture::new();
        let path = state();
        let options = parse(&args(&[
            "--apply",
            "--base-url",
            "https://explicit.example.test",
        ]))
        .unwrap();
        execute(&f, &options, json!({}), &path, Some("fixture-key")).unwrap();
        let config = read_config(&path).unwrap();
        assert_eq!(config["base_url_source"], "explicit");
        f.calls.borrow_mut().clear();
        execute(
            &f,
            &parse(&args(&["--apply", "--worker-name", "other"])).unwrap(),
            config,
            &path,
            Some("fixture-key"),
        )
        .unwrap();
        assert!(
            f.calls
                .borrow()
                .iter()
                .any(|(m, p, _)| m == "VERIFY" && p == "https://explicit.example.test")
        );
        let mut input = parse(&[]).unwrap();
        input.config = Some(path.clone());
        assert_eq!(
            explicit_base_url(
                &input,
                &json!({"base_url":"https://fixed.example.workers.dev"})
            )
            .unwrap(),
            Some("https://fixed.example.workers.dev".into())
        );
        assert_eq!(
            explicit_base_url(
                &parse(&[]).unwrap(),
                &json!({"base_url":"https://legacy.example.test"})
            )
            .unwrap(),
            Some("https://legacy.example.test".into())
        );
        assert_eq!(
            explicit_base_url(
                &parse(&[]).unwrap(),
                &json!({"base_url":"https://old.fixture.workers.dev"})
            )
            .unwrap(),
            None
        );
        assert_eq!(explicit_base_url(&parse(&[]).unwrap(),&json!({"base_url":"https://old.example.test","routes":[{"pattern":"current.example.test","custom_domain":true}]})).unwrap(),None);
    }
    #[test]
    fn automatically_discovered_config_has_the_same_explicit_url_origin_as_config_flag() {
        let input = state();
        fs::create_dir_all(input.parent().unwrap()).unwrap();
        fs::write(&input,json!({"base_url":"https://explicit.example.test","routes":[{"pattern":"current.example.test","custom_domain":true}]}).to_string()).unwrap();
        let mut options = parse(&args(&["--apply"])).unwrap();
        let output = state();
        let config = load_setup_config(&mut options, &output, Some(input.clone())).unwrap();
        assert_eq!(options.config.as_ref(), Some(&input));
        assert_eq!(
            explicit_base_url(&options, &config).unwrap(),
            Some("https://explicit.example.test".into())
        );
        let f = Fixture::new();
        execute(&f, &options, config, &output, Some("fixture-key")).unwrap();
        assert!(
            f.calls
                .borrow()
                .iter()
                .any(|(m, p, _)| m == "VERIFY" && p == "https://explicit.example.test")
        );
        assert!(
            !f.calls
                .borrow()
                .iter()
                .any(|(m, p, _)| m == "VERIFY" && p == "https://current.example.test")
        );
    }
    #[test]
    fn saved_explicit_workers_dev_url_is_rebased_after_worker_override_unless_repeated_on_cli() {
        let f = Fixture::new();
        let path = state();
        execute(
            &f,
            &parse(&args(&[
                "--apply",
                "--base-url",
                "https://remnifold.fixture.workers.dev",
            ]))
            .unwrap(),
            json!({}),
            &path,
            Some("fixture-key"),
        )
        .unwrap();
        let config = read_config(&path).unwrap();
        assert_eq!(config["base_url_source"], "explicit");
        f.calls.borrow_mut().clear();
        execute(
            &f,
            &parse(&args(&["--apply", "--worker-name", "other"])).unwrap(),
            config.clone(),
            &path,
            Some("fixture-key"),
        )
        .unwrap();
        assert!(
            f.calls
                .borrow()
                .iter()
                .any(|(m, p, _)| m == "VERIFY" && p == "https://other.fixture.workers.dev")
        );
        assert!(
            !f.calls
                .borrow()
                .iter()
                .any(|(m, p, _)| m == "VERIFY" && p == "https://remnifold.fixture.workers.dev")
        );
        let repeated = parse(&args(&[
            "--worker-name",
            "other",
            "--base-url",
            "https://remnifold.fixture.workers.dev",
        ]))
        .unwrap();
        assert_eq!(
            explicit_base_url(&repeated, &config).unwrap(),
            Some("https://remnifold.fixture.workers.dev".into())
        );
    }
    #[test]
    fn existing_ledger_with_different_identifier_case_is_not_reapplied() {
        struct SqliteTransport(rusqlite::Connection);
        impl Transport for SqliteTransport {
            fn api(&self, _: &str, path: &str, body: Option<Value>) -> Result<Value> {
                assert!(path.ends_with("/query"));
                let body = body.unwrap();
                let sql = body["sql"].as_str().unwrap();
                let mut statement = self.0.prepare(sql)?;
                let rows = statement
                    .query_map([], |row| Ok(json!({"name":row.get::<_,String>(0)?})))?
                    .collect::<std::result::Result<Vec<_>, _>>()?;
                Ok(json!({"success":true,"result":[{"success":true,"results":rows}]}))
            }
            fn upload(&self, _: &str, _: Value) -> Result<()> {
                unreachable!()
            }
            fn sql_upload(&self, _: &str, _: &str) -> Result<()> {
                unreachable!()
            }
            fn verify(&self, _: &str, _: Option<&str>) -> Result<()> {
                unreachable!()
            }
        }
        for (existing, configured) in [("Ledger", "ledger"), ("D1_MIGRATIONS", "d1_migrations")] {
            let fixture = Fixture::new();
            let sql = migration_sql_table(&fixture, "/accounts/account", "db", existing).unwrap();
            let db = rusqlite::Connection::open_in_memory().unwrap();
            db.execute_batch(&sql).unwrap();
            let transport = SqliteTransport(db);
            assert!(
                migration_sql_table(&transport, "/accounts/account", "db", configured)
                    .unwrap()
                    .is_empty()
            );
            migrate_table(&transport, "/accounts/account", "db", configured).unwrap();
        }
    }
    #[test]
    fn import_without_upload_url_resumes_or_accepts_completion_without_ingest() {
        for mode in [1, 2] {
            let mut f = Fixture::new();
            f.import_resume = mode;
            migrate(&f, "/accounts/account", "database-id").unwrap();
            assert!(f.imported.borrow().is_empty());
            assert!(
                !f.calls
                    .borrow()
                    .iter()
                    .any(|(_, _, b)| b.as_ref().is_some_and(|b| b["action"] == "ingest"))
            );
            assert_eq!(
                f.calls
                    .borrow()
                    .iter()
                    .filter(|(_, _, b)| b.as_ref().is_some_and(|b| b["action"] == "poll"))
                    .count(),
                if mode == 1 { 1 } else { 0 }
            );
        }
    }
    #[test]
    fn routes_and_custom_domains_are_applied_without_removing_existing_hosts() {
        let f = Fixture::new();
        f.domains.borrow_mut().push(json!({"hostname":"legacy.example.test","service":"remnifold","zone_id":"zone-id","enabled":true}));
        let config = json!({"routes":[{"pattern":"memory.example.test","custom_domain":true},{"pattern":"api.example.test/*","zone_name":"example.test"}]});
        execute(
            &f,
            &parse(&args(&["--apply"])).unwrap(),
            config,
            &state(),
            Some("fixture-key"),
        )
        .unwrap();
        assert!(
            f.domains
                .borrow()
                .iter()
                .any(|d| d["hostname"] == "legacy.example.test")
        );
        assert!(
            f.domains
                .borrow()
                .iter()
                .any(|d| d["hostname"] == "memory.example.test" && d["service"] == "remnifold")
        );
        assert!(
            f.routes
                .borrow()
                .iter()
                .any(|r| r["pattern"] == "api.example.test/*" && r["script"] == "remnifold")
        );
        assert!(!f.calls.borrow().iter().any(|(m, _, _)| m == "DELETE"));
    }
    #[test]
    fn conflicting_route_or_custom_domain_rejects_before_migrations_or_upload() {
        for custom in [true, false] {
            let f = Fixture::new();
            let pattern = if custom {
                "memory.example.test"
            } else {
                "api.example.test/*"
            };
            if custom {
                f.domains
                    .borrow_mut()
                    .push(json!({"hostname":pattern,"service":"another","zone_id":"zone-id"}));
            } else {
                f.routes
                    .borrow_mut()
                    .push(json!({"pattern":pattern,"script":"another"}));
            }
            assert!(
                execute(
                    &f,
                    &parse(&args(&["--apply"])).unwrap(),
                    json!({"routes":[{"pattern":pattern,"custom_domain":custom}]}),
                    &state(),
                    Some("fixture-key")
                )
                .is_err()
            );
            assert!(f.calls.borrow().iter().all(|(m, _, _)| m == "GET"));
        }
    }
    #[test]
    fn config_is_never_overwritten_even_through_hardlink() {
        let input = state();
        fs::create_dir_all(input.parent().unwrap()).unwrap();
        fs::write(&input, "{\"name\":\"remnifold\"}").unwrap();
        let linked = input.with_file_name("alias.json");
        fs::hard_link(&input, &linked).unwrap();
        for target in [&input, &linked] {
            let mut options = parse(&args(&["--apply"])).unwrap();
            options.config = Some(input.clone());
            let f = Fixture::new();
            assert!(execute(&f, &options, json!({}), target, Some("key")).is_err());
            assert!(f.calls.borrow().is_empty());
            assert_eq!(
                fs::read_to_string(&input).unwrap(),
                "{\"name\":\"remnifold\"}"
            );
        }
    }
    #[test]
    fn relocated_repository_and_plugin_roots_protect_state_at_runtime() {
        for plugin in [false, true] {
            let root = state().parent().unwrap().to_path_buf();
            let marker = if plugin {
                root.join(".codex-plugin/plugin.json")
            } else {
                root.join(".git/config")
            };
            fs::create_dir_all(marker.parent().unwrap()).unwrap();
            fs::write(&marker, "{}").unwrap();
            let input = root.join("server/wrangler.jsonc");
            fs::create_dir_all(input.parent().unwrap()).unwrap();
            fs::write(&input, "{}").unwrap();
            let mut options = parse(&[]).unwrap();
            options.config = Some(input);
            let roots = runtime_roots(options.config.as_deref()).unwrap();
            assert!(roots.contains(&root));
            assert!(validate_output(&options, &root.join("state/config.json")).is_err());
        }
    }
    #[test]
    fn jsonc_comments_and_trailing_commas_preserve_strings() {
        let s =
            "{ // comment\n\"base_url\":\"https://example.test/a,}\",\"vars\":{\"X\":\"ok\",},}";
        let v = jsonc_parser::parse_to_serde_value::<Value>(s, &jsonc_options()).unwrap();
        assert_eq!(v["base_url"], "https://example.test/a,}");
    }
    #[test]
    fn actual_http_checks_authenticated_session_and_mcp_tools() {
        use std::{io::Write, net::TcpListener};
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            let responses=["{}".to_owned(),"{}".to_owned(),json!({"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-06-18"}}).to_string(),json!({"jsonrpc":"2.0","id":2,"result":{"tools":[{"name":"search_memory"},{"name":"getDocument"},{"name":"add_memory"}]}}).to_string()];
            let mut requests = Vec::new();
            for response in responses {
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
                        let headers = String::from_utf8_lossy(&raw[..end]);
                        let len = headers
                            .lines()
                            .find_map(|l| {
                                l.to_ascii_lowercase()
                                    .strip_prefix("content-length:")
                                    .and_then(|v| v.trim().parse::<usize>().ok())
                            })
                            .unwrap_or(0);
                        if raw.len() >= end + 4 + len {
                            break;
                        }
                    }
                }
                requests.push(String::from_utf8(raw).unwrap());
                write!(stream,"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",response.len(),response).unwrap();
            }
            requests
        });
        let client = Client::builder()
            .timeout(Duration::from_secs(2))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap();
        verify_endpoint(&client, &base, Some("fixture-owner-key")).unwrap();
        let requests = server.join().unwrap();
        assert!(requests[0].starts_with("GET /health "));
        assert!(!requests[0].to_ascii_lowercase().contains("authorization:"));
        assert!(requests[1].starts_with("GET /v3/session "));
        for request in &requests[1..] {
            assert!(
                request
                    .to_ascii_lowercase()
                    .contains("authorization: bearer fixture-owner-key")
            );
        }
        assert!(requests[2].contains("initialize"));
        assert!(requests[3].contains("tools/list"));
        assert!(
            requests[3]
                .to_ascii_lowercase()
                .contains("mcp-protocol-version: 2025-06-18")
        );
    }
    #[test]
    fn jsonc_rejects_json5_extensions() {
        for input in [
            "{unquoted:1}",
            "{'single':'quotes'}",
            "{\"x\":1 \"y\":2}",
            "{\"x\":0xff}",
        ] {
            assert!(jsonc_parser::parse_to_serde_value::<Value>(input, &jsonc_options()).is_err());
        }
    }
    #[test]
    fn extra_bindings_and_custom_domain_settings_survive() {
        let mut config = json!({"workers_dev":false,"routes":[{"pattern":"memory.example.test","custom_domain":true}],"d1_databases":[{"binding":"AUX","database_id":"aux-id"}],"vectorize":[{"binding":"AUX_VECTOR","index_name":"aux-index"}]});
        replace_binding(
            &mut config,
            "d1_databases",
            "DB",
            json!({"binding":"DB","database_id":"primary"}),
        );
        let upload = metadata(&config, "primary", "index", None).unwrap();
        assert!(
            upload["bindings"]
                .as_array()
                .unwrap()
                .iter()
                .any(|b| b["name"] == "AUX")
        );
        assert!(
            upload["bindings"]
                .as_array()
                .unwrap()
                .iter()
                .any(|b| b["name"] == "AUX_VECTOR")
        );
        assert_eq!(config["routes"][0]["custom_domain"], true);
        assert_eq!(config["workers_dev"], false);
    }
    #[test]
    fn http_verification_bounds_headers_and_body_and_redacts_errors() {
        use std::{io::Write, net::TcpListener};
        for delayed_body in [false, true] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let addr = listener.local_addr().unwrap();
            let thread = std::thread::spawn(move || {
                let (mut stream, _) = listener.accept().unwrap();
                let mut buf = [0u8; 2048];
                let _ = stream.read(&mut buf);
                if delayed_body {
                    let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\n");
                }
                std::thread::sleep(Duration::from_millis(300));
            });
            let c = Client::builder()
                .timeout(Duration::from_millis(75))
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .unwrap();
            let start = Instant::now();
            let error = verify_endpoint(&c, &format!("http://{addr}"), Some("owner-secret"))
                .unwrap_err()
                .to_string();
            assert!(start.elapsed() < Duration::from_secs(2));
            assert!(!error.contains("owner-secret"));
            thread.join().unwrap();
        }
    }

    // Direct tests for the decision logic. `Script` replays canned Cloudflare replies.
    fn message<T>(result: Result<T>) -> String {
        match result {
            Ok(_) => panic!("expected an error"),
            Err(error) => error.to_string(),
        }
    }
    fn failed(stage: &str) -> String {
        format!(
            "Server setup failed while {stage}. No credentials were printed; rerun the same command to resume."
        )
    }
    fn ok(result: Value) -> Value {
        json!({"success":true,"result":result})
    }
    fn scratch() -> PathBuf {
        env::temp_dir().join(format!("remnifold-provision-{}", uuid::Uuid::new_v4()))
    }
    struct Script {
        queue: RefCell<std::collections::VecDeque<Value>>,
        routes: Vec<(&'static str, Value)>,
        calls: RefCell<Vec<(String, String, Option<Value>)>>,
        sql: RefCell<Vec<(String, String)>>,
    }
    impl Script {
        fn new(queue: Vec<Value>, routes: Vec<(&'static str, Value)>) -> Self {
            Self {
                queue: RefCell::new(queue.into()),
                routes,
                calls: RefCell::new(vec![]),
                sql: RefCell::new(vec![]),
            }
        }
        fn queued(queue: Vec<Value>) -> Self {
            Self::new(queue, vec![])
        }
        fn routed(routes: Vec<(&'static str, Value)>) -> Self {
            Self::new(vec![], routes)
        }
        fn requests(&self) -> Vec<String> {
            self.calls
                .borrow()
                .iter()
                .map(|(m, p, _)| format!("{m} {p}"))
                .collect()
        }
        fn body(&self, index: usize) -> Value {
            self.calls.borrow()[index].2.clone().expect("request body")
        }
    }
    impl Transport for Script {
        fn api(&self, m: &str, p: &str, b: Option<Value>) -> Result<Value> {
            self.calls.borrow_mut().push((m.into(), p.into(), b));
            if let Some(reply) = self.queue.borrow_mut().pop_front() {
                return Ok(reply);
            }
            let path = p.split('?').next().unwrap();
            let (_, result) = self
                .routes
                .iter()
                .find(|(suffix, _)| path.ends_with(suffix))
                .unwrap_or_else(|| panic!("unexpected request {m} {p}"));
            Ok(ok(result.clone()))
        }
        fn upload(&self, _: &str, _: Value) -> Result<()> {
            Ok(())
        }
        fn sql_upload(&self, url: &str, sql: &str) -> Result<()> {
            self.sql.borrow_mut().push((url.into(), sql.into()));
            Ok(())
        }
        fn verify(&self, _: &str, _: Option<&str>) -> Result<()> {
            Ok(())
        }
    }

    mod parse_arguments {
        use super::*;
        fn parsed(xs: &[&str]) -> Options {
            parse(&args(xs)).expect("arguments should parse")
        }
        fn rejected(xs: &[&str]) -> String {
            message(parse(&args(xs)))
        }
        const NAME_RULE: &str =
            "Resource names must contain 1-63 lowercase letters, digits, or hyphens.";
        const MISSING: &str = "Missing option value. Use server-setup --help.";
        const HTTPS: &str = "--base-url must use HTTPS (HTTP is accepted only for localhost), without credentials, query or fragment.";

        #[test]
        fn no_arguments_use_the_default_key_variable() {
            let o = parsed(&[]);
            assert_eq!(
                (o.apply, o.help, o.token_stdin, o.key_env.as_str()),
                (false, false, false, "REMNIFOLD_API_KEY")
            );
        }
        #[test]
        fn flags_without_values() {
            let o = parsed(&["--apply", "--token-stdin", "-h"]);
            assert_eq!((o.apply, o.token_stdin, o.help), (true, true, true));
        }
        #[test]
        fn the_long_help_flag() {
            assert!(parsed(&["--help"]).help);
        }
        #[test]
        fn every_value_option() {
            let config = env::temp_dir().join("r3-config.json");
            let state = env::temp_dir().join("r3-state.json");
            let o = parse(&[
                "--worker-name".to_owned(),
                "w".to_owned(),
                "--database-name".to_owned(),
                "d".to_owned(),
                "--vector-index-name".to_owned(),
                "v".to_owned(),
                "--account-id".to_owned(),
                "acct-1".to_owned(),
                "--config".to_owned(),
                config.to_string_lossy().into_owned(),
                "--state".to_owned(),
                state.to_string_lossy().into_owned(),
                "--location".to_owned(),
                "weur".to_owned(),
                "--api-key-env".to_owned(),
                "MY_KEY".to_owned(),
                "--base-url".to_owned(),
                "https://example.test/".to_owned(),
            ])
            .unwrap();
            assert_eq!(
                (
                    o.worker.as_deref(),
                    o.database.as_deref(),
                    o.vector.as_deref(),
                    o.account.as_deref(),
                    o.config.as_ref(),
                    o.state.as_ref(),
                    o.location.as_deref(),
                    o.key_env.as_str(),
                    o.base.as_deref(),
                ),
                (
                    Some("w"),
                    Some("d"),
                    Some("v"),
                    Some("acct-1"),
                    Some(&config),
                    Some(&state),
                    Some("weur"),
                    "MY_KEY",
                    Some("https://example.test"),
                )
            );
        }
        #[test]
        fn a_value_option_at_the_end() {
            assert_eq!(rejected(&["--worker-name"]), MISSING);
        }
        #[test]
        fn a_value_option_followed_by_a_flag() {
            assert_eq!(rejected(&["--worker-name", "--apply"]), MISSING);
        }
        #[test]
        fn a_bare_word() {
            assert_eq!(rejected(&["extra"]), MISSING);
        }
        #[test]
        fn an_unknown_option_with_a_value() {
            assert_eq!(
                rejected(&["--profile", "legacy"]),
                "Unknown server-setup option. Use server-setup --help."
            );
        }
        #[test]
        fn the_longest_valid_name() {
            let name = "a".repeat(63);
            assert_eq!(
                parsed(&["--worker-name", name.as_str()]).worker.as_deref(),
                Some(name.as_str())
            );
        }
        #[test]
        fn a_name_with_digits_and_inner_hyphens() {
            assert_eq!(
                parsed(&["--database-name", "a-1-b"]).database.as_deref(),
                Some("a-1-b")
            );
        }
        #[test]
        fn names_outside_the_rule_for_each_resource() {
            let too_long = "a".repeat(64);
            for flag in ["--worker-name", "--database-name", "--vector-index-name"] {
                for bad in [
                    "",
                    "Upper",
                    "-lead",
                    "trail-",
                    "under_score",
                    "日本語",
                    too_long.as_str(),
                ] {
                    assert_eq!(rejected(&[flag, bad]), NAME_RULE, "{flag} {bad}");
                }
            }
        }
        #[test]
        fn a_key_variable_starting_with_an_underscore_or_containing_digits() {
            assert_eq!(parsed(&["--api-key-env", "_A1b"]).key_env.as_str(), "_A1b");
        }
        #[test]
        fn key_variables_outside_the_rule() {
            for bad in ["", "1BAD", "BAD-NAME", "A B"] {
                assert_eq!(
                    rejected(&["--api-key-env", bad]),
                    "--api-key-env must be a valid environment variable name.",
                    "{bad}"
                );
            }
        }
        #[test]
        fn every_supported_location_and_jurisdiction() {
            for location in ["weur", "eeur", "apac", "oc", "wnam", "enam"] {
                assert_eq!(
                    parsed(&["--location", location]).location.as_deref(),
                    Some(location)
                );
            }
            for jurisdiction in ["eu", "fedramp", "us"] {
                assert_eq!(
                    parsed(&["--jurisdiction", jurisdiction])
                        .jurisdiction
                        .as_deref(),
                    Some(jurisdiction)
                );
            }
        }
        #[test]
        fn an_unsupported_location() {
            assert_eq!(
                rejected(&["--location", "mars"]),
                "Unsupported D1 location."
            );
        }
        #[test]
        fn an_unsupported_jurisdiction() {
            assert_eq!(
                rejected(&["--jurisdiction", "mars"]),
                "Unsupported D1 jurisdiction."
            );
        }
        #[test]
        fn location_and_jurisdiction_together() {
            assert_eq!(
                rejected(&["--location", "apac", "--jurisdiction", "eu"]),
                "Use either --location or --jurisdiction, not both."
            );
        }
        #[test]
        fn account_ids_outside_the_rule() {
            for bad in ["", "bad id", "a_b"] {
                assert_eq!(
                    rejected(&["--account-id", bad]),
                    "Invalid Cloudflare account ID.",
                    "{bad:?}"
                );
            }
        }
        #[test]
        fn relative_config_and_state_paths() {
            for flag in ["--config", "--state"] {
                assert_eq!(
                    rejected(&[flag, "relative.json"]),
                    "Configuration and state paths must be absolute.",
                    "{flag}"
                );
            }
        }
        #[test]
        fn base_urls_that_are_not_absolute() {
            assert_eq!(
                rejected(&["--base-url", "example.test"]),
                "--base-url must be an absolute HTTPS URL."
            );
        }
        #[test]
        fn base_urls_outside_the_transport_rule() {
            for bad in [
                "http://example.com",
                "ftp://example.com",
                "https://user@example.com",
                "https://:secret@example.com",
                "https://example.com/?q=1",
                "https://example.com/#frag",
            ] {
                assert_eq!(rejected(&["--base-url", bad]), HTTPS, "{bad}");
            }
        }
        #[test]
        fn plain_http_is_accepted_for_loopback_hosts() {
            for ok_url in ["http://localhost:9000", "http://127.0.0.1:9000/"] {
                assert_eq!(
                    parsed(&["--base-url", ok_url]).base.as_deref(),
                    Some(ok_url.trim_end_matches('/'))
                );
            }
        }
    }

    mod list_pages {
        use super::*;
        #[test]
        fn a_reply_without_result_info_is_one_page() {
            let t = Script::queued(vec![ok(json!([{"id":1}]))]);
            assert_eq!(list(&t, "/x").unwrap(), vec![json!({"id":1})]);
            assert_eq!(t.requests(), vec!["GET /x?page=1&per_page=100"]);
        }
        #[test]
        fn a_path_that_already_has_a_query() {
            let t = Script::queued(vec![ok(json!([]))]);
            list(&t, "/zones?account.id=a").unwrap();
            assert_eq!(
                t.requests(),
                vec!["GET /zones?account.id=a&page=1&per_page=100"]
            );
        }
        #[test]
        fn total_pages_drive_the_page_count() {
            let page =
                |row: u64| json!({"success":true,"result":[row],"result_info":{"total_pages":2}});
            let t = Script::queued(vec![page(1), page(2)]);
            assert_eq!(list(&t, "/x").unwrap(), vec![json!(1), json!(2)]);
            assert_eq!(
                t.requests(),
                vec!["GET /x?page=1&per_page=100", "GET /x?page=2&per_page=100"]
            );
        }
        #[test]
        fn a_short_page_without_total_pages_is_the_last() {
            let t = Script::queued(vec![
                json!({"success":true,"result":[1,2],"result_info":{}}),
            ]);
            assert_eq!(list(&t, "/x").unwrap(), vec![json!(1), json!(2)]);
            assert_eq!(t.requests().len(), 1);
        }
        #[test]
        fn a_full_page_without_total_pages_continues() {
            let full: Vec<u64> = (0..100).collect();
            let t = Script::queued(vec![
                json!({"success":true,"result":full,"result_info":{}}),
                json!({"success":true,"result":[100],"result_info":{}}),
            ]);
            assert_eq!(list(&t, "/x").unwrap().len(), 101);
            assert_eq!(t.requests().len(), 2);
        }
        #[test]
        fn a_result_that_is_not_an_array() {
            let t = Script::queued(vec![ok(json!({}))]);
            assert_eq!(message(list(&t, "/x")), failed("reading resource list"));
        }
        #[test]
        fn endless_pages_stop_at_the_page_limit() {
            let endless = json!({"success":true,"result":[],"result_info":{"total_pages":5000}});
            let t = Script::queued(vec![endless; 1000]);
            assert_eq!(
                message(list(&t, "/x")),
                "Cloudflare resource listing exceeded the page limit."
            );
            assert_eq!(t.requests().len(), 1000);
        }
    }

    mod migration_statements {
        use super::*;
        const TABLE: &str = "\"d1_migrations\"";
        fn rows(names: &[&str]) -> Value {
            ok(
                json!([{"success":true,"results":names.iter().map(|n| json!({"name":n})).collect::<Vec<_>>()}]),
            )
        }
        fn inserts(sql: &str, table: &str) -> usize {
            sql.matches(&format!("INSERT INTO {table}(name) VALUES ('"))
                .count()
        }
        #[test]
        fn a_missing_ledger_applies_every_migration_after_one_create() {
            let t = Script::queued(vec![rows(&[])]);
            let sql = migration_sql_table(&t, "/p", "id", "d1_migrations").unwrap();
            assert_eq!(
                (
                    sql.starts_with(&format!(
                        "CREATE TABLE IF NOT EXISTS {TABLE} (id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT UNIQUE, applied_at TIMESTAMP DEFAULT CURRENT_TIMESTAMP NOT NULL);\n"
                    )),
                    sql.matches(&format!("CREATE TABLE IF NOT EXISTS {TABLE} ")).count(),
                    inserts(&sql, TABLE),
                ),
                (true, 1, crate::embedded::MIGRATIONS.len())
            );
        }
        #[test]
        fn a_missing_ledger_asks_only_for_the_table_name() {
            let t = Script::queued(vec![rows(&[])]);
            migration_sql_table(&t, "/p", "id", "d1_migrations").unwrap();
            assert_eq!(t.requests(), vec!["POST /p/d1/database/id/query"]);
        }
        #[test]
        fn a_ledger_with_every_migration_needs_no_sql() {
            let names: Vec<&str> = crate::embedded::MIGRATIONS
                .iter()
                .map(|(n, _)| *n)
                .collect();
            let t = Script::queued(vec![rows(&["d1_migrations"]), rows(&names)]);
            assert_eq!(
                migration_sql_table(&t, "/p", "id", "d1_migrations").unwrap(),
                ""
            );
        }
        #[test]
        fn a_ledger_with_the_first_migration_skips_only_that_one() {
            let (first, _) = crate::embedded::MIGRATIONS[0];
            let t = Script::queued(vec![rows(&["d1_migrations"]), rows(&[first])]);
            let sql = migration_sql_table(&t, "/p", "id", "d1_migrations").unwrap();
            assert_eq!(
                (
                    inserts(&sql, TABLE),
                    sql.contains(&format!("VALUES ('{first}')"))
                ),
                (crate::embedded::MIGRATIONS.len() - 1, false)
            );
        }
        #[test]
        fn a_table_name_with_quotes_is_escaped_in_both_statements() {
            let t = Script::queued(vec![rows(&["we\"ird'name"]), rows(&[])]);
            let sql = migration_sql_table(&t, "/p", "id", "we\"ird'name").unwrap();
            assert_eq!(
                (
                    t.body(0)["sql"].clone(),
                    t.body(1)["sql"].clone(),
                    sql.starts_with("CREATE TABLE IF NOT EXISTS \"we\"\"ird'name\" ("),
                ),
                (
                    json!(
                        "SELECT name FROM sqlite_master WHERE type='table' AND name='we\"ird''name' COLLATE NOCASE"
                    ),
                    json!("SELECT name FROM \"we\"\"ird'name\""),
                    true
                )
            );
        }
        #[test]
        fn an_empty_table_name() {
            let t = Script::queued(vec![]);
            assert_eq!(
                message(migration_sql_table(&t, "/p", "id", "")),
                "Invalid migrations_table setting."
            );
        }
        #[test]
        fn a_query_reply_with_a_failed_statement() {
            let t = Script::queued(vec![ok(json!([{"success":false,"results":[]}]))]);
            assert_eq!(
                message(migration_sql_table(&t, "/p", "id", "d1_migrations")),
                failed("executing D1 query")
            );
        }
        #[test]
        fn a_query_reply_without_statements() {
            let t = Script::queued(vec![ok(json!([]))]);
            assert_eq!(
                message(migration_sql_table(&t, "/p", "id", "d1_migrations")),
                failed("executing D1 query")
            );
        }
        #[test]
        fn a_query_reply_that_is_not_an_array() {
            let t = Script::queued(vec![ok(json!({}))]);
            assert_eq!(
                message(migration_sql_table(&t, "/p", "id", "d1_migrations")),
                failed("reading D1 query")
            );
        }
    }

    mod migration_import {
        use super::*;
        fn pending() -> Vec<Value> {
            vec![ok(json!([{"success":true,"results":[]}]))]
        }
        fn script(replies: Vec<Value>) -> Script {
            let mut queue = pending();
            queue.extend(replies);
            Script::queued(queue)
        }
        fn is_md5(text: &str) -> bool {
            text.len() == 32 && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        }
        #[test]
        fn a_fully_applied_ledger_makes_no_import_request() {
            let names: Vec<Value> = crate::embedded::MIGRATIONS
                .iter()
                .map(|(n, _)| json!({"name":n}))
                .collect();
            let t = Script::queued(vec![
                ok(json!([{"success":true,"results":[{"name":"d1_migrations"}]}])),
                ok(json!([{"success":true,"results":names}])),
            ]);
            migrate_table(&t, "/p", "id", "d1_migrations").unwrap();
            assert_eq!(t.requests(), vec!["POST /p/d1/database/id/query"; 2]);
        }
        #[test]
        fn an_upload_url_is_followed_by_ingest_with_the_same_etag() {
            let t = script(vec![
                ok(json!({"upload_url":"https://x.r2.cloudflarestorage.com/a","filename":"f.sql"})),
                ok(json!({"status":"complete","success":true})),
            ]);
            migrate_table(&t, "/p", "id", "d1_migrations").unwrap();
            let etag = t.body(1)["etag"].as_str().unwrap().to_owned();
            assert_eq!(
                (
                    is_md5(&etag),
                    t.body(1)["action"].clone(),
                    t.body(2),
                    t.sql.borrow()[0].0.clone(),
                ),
                (
                    true,
                    json!("init"),
                    json!({"action":"ingest","etag":etag,"filename":"f.sql"}),
                    "https://x.r2.cloudflarestorage.com/a".to_owned()
                )
            );
        }
        #[test]
        fn the_uploaded_sql_creates_the_ledger_first() {
            let t = script(vec![
                ok(json!({"upload_url":"https://x.r2.cloudflarestorage.com/a","filename":"f.sql"})),
                ok(json!({"status":"complete","success":true})),
            ]);
            migrate_table(&t, "/p", "id", "d1_migrations").unwrap();
            assert!(
                t.sql.borrow()[0]
                    .1
                    .starts_with("CREATE TABLE IF NOT EXISTS \"d1_migrations\"")
            );
        }
        #[test]
        fn an_init_reply_that_is_already_complete_uploads_nothing() {
            let t = script(vec![ok(json!({"status":"complete","success":true}))]);
            migrate_table(&t, "/p", "id", "d1_migrations").unwrap();
            assert_eq!(t.sql.borrow().len(), 0);
        }
        #[test]
        fn an_upload_url_without_a_filename() {
            let t = script(vec![ok(
                json!({"upload_url":"https://x.r2.cloudflarestorage.com/a"}),
            )]);
            assert_eq!(
                message(migrate_table(&t, "/p", "id", "d1_migrations")),
                failed("initializing D1 import")
            );
        }
        #[test]
        fn an_error_status() {
            let t = script(vec![ok(json!({"status":"error"}))]);
            assert_eq!(
                message(migrate_table(&t, "/p", "id", "d1_migrations")),
                failed("applying D1 migrations")
            );
        }
        #[test]
        fn statuses_that_are_neither_pending_nor_complete() {
            for reply in [
                json!({"status":"complete","success":false}),
                json!({"status":"mystery"}),
                json!({}),
            ] {
                let t = script(vec![ok(reply.clone())]);
                assert_eq!(
                    message(migrate_table(&t, "/p", "id", "d1_migrations")),
                    failed("reading D1 import status"),
                    "{reply}"
                );
            }
        }
        #[test]
        fn a_pending_status_without_a_bookmark() {
            let t = script(vec![ok(json!({"status":"active"}))]);
            assert_eq!(
                message(migrate_table(&t, "/p", "id", "d1_migrations")),
                failed("reading D1 import bookmark")
            );
        }
        #[test]
        fn an_empty_table_name_is_rejected_before_any_request() {
            let t = Script::queued(vec![]);
            assert_eq!(
                message(migrate_table(&t, "/p", "id", "")),
                "Invalid migrations_table setting."
            );
        }
    }

    mod worker_metadata {
        use super::*;
        fn build(config: Value, key: Option<&str>, existing: Value) -> Result<Value> {
            metadata_existing(&config, "d1-id", "vec", key, &existing)
        }
        fn built(config: Value) -> Value {
            build(config, None, json!({})).unwrap()
        }
        fn base_bindings() -> Vec<Value> {
            vec![
                json!({"name":"DB","type":"d1","id":"d1-id"}),
                json!({"name":"MEMORY_VECTORS","type":"vectorize","index_name":"vec"}),
                json!({"name":"AI","type":"ai"}),
            ]
        }
        fn with_default_mode(mut bindings: Vec<Value>) -> Vec<Value> {
            bindings.push(json!({"name":"AI_ENRICHMENT_MODE","type":"plain_text","text":"on"}));
            bindings
        }
        #[test]
        fn an_empty_configuration() {
            assert_eq!(
                built(json!({})),
                json!({
                    "main_module":"worker.js",
                    "bindings":with_default_mode(base_bindings()),
                    "keep_bindings":["secret_text","secret_key"],
                    "compatibility_date":"2026-09-02",
                    "observability":{"enabled":true,"logs":{"enabled":true,"head_sampling_rate":1}}
                })
            );
        }
        #[test]
        fn the_owner_key_is_a_secret_binding() {
            let m = build(json!({}), Some("k"), json!({})).unwrap();
            assert_eq!(
                m["bindings"][3],
                json!({"name":"MEMORY_API_KEY","type":"secret_text","text":"k"})
            );
        }
        #[test]
        fn configured_fields_win_over_the_existing_worker() {
            let m = build(
                json!({"compatibility_date":"2030-01-01","tags":["a"]}),
                None,
                json!({"compatibility_date":"2020-01-01","logpush":true,"tags":["b"]}),
            )
            .unwrap();
            assert_eq!(
                (
                    m["compatibility_date"].clone(),
                    m["logpush"].clone(),
                    m["tags"].clone()
                ),
                (json!("2030-01-01"), json!(true), json!(["a"]))
            );
        }
        #[test]
        fn existing_observability_replaces_the_default() {
            let m = build(json!({}), None, json!({"observability":{"enabled":false}})).unwrap();
            assert_eq!(m["observability"], json!({"enabled":false}));
        }
        #[test]
        fn assets_on_the_existing_worker() {
            for existing in [json!({"assets":{}}), json!({"has_assets":true})] {
                assert_eq!(
                    message(build(json!({}), None, existing.clone())),
                    "Existing Worker assets are unsupported; setup stopped before changes.",
                    "{existing}"
                );
            }
        }
        #[test]
        fn null_assets_are_not_assets() {
            assert!(build(json!({}), None, json!({"assets":null,"has_assets":false})).is_ok());
        }
        #[test]
        fn additional_d1_and_vectorize_bindings() {
            let m = built(json!({
                "d1_databases":[{"binding":"DB","database_id":"ignored"},{"binding":"AUX","database_id":"aux-id"}],
                "vectorize":[{"binding":"MEMORY_VECTORS","index_name":"ignored"},{"binding":"AUXV","index_name":"aux-index"}]
            }));
            assert_eq!(
                m["bindings"],
                json!(with_default_mode({
                    let mut b = base_bindings();
                    b.push(json!({"name":"AUX","type":"d1","id":"aux-id"}));
                    b.push(json!({"name":"AUXV","type":"vectorize","index_name":"aux-index"}));
                    b
                }))
            );
        }
        #[test]
        fn an_additional_d1_binding_without_a_valid_id() {
            for row in [
                json!({"binding":"AUX"}),
                json!({"binding":"AUX","database_id":"bad id"}),
            ] {
                assert_eq!(
                    message(build(json!({"d1_databases":[row]}), None, json!({}))),
                    failed("validating additional D1 binding")
                );
            }
        }
        #[test]
        fn an_additional_vectorize_binding_without_a_valid_name() {
            for row in [
                json!({"binding":"AUXV"}),
                json!({"binding":"AUXV","index_name":"Bad"}),
            ] {
                assert_eq!(
                    message(build(json!({"vectorize":[row]}), None, json!({}))),
                    failed("validating additional Vectorize binding")
                );
            }
        }
        #[test]
        fn a_d1_row_without_a_binding_name() {
            assert_eq!(
                message(build(json!({"d1_databases":[{}]}), None, json!({}))),
                failed("validating binding name")
            );
        }
        #[test]
        fn kv_r2_and_service_bindings_keep_their_optional_fields() {
            let m = built(json!({
                "kv_namespaces":[{"binding":"KV","id":"kv-id"}],
                "r2_buckets":[{"binding":"BUCKET","bucket_name":"files","jurisdiction":"eu"}],
                "services":[{"binding":"SVC","service":"other","environment":"staging","entrypoint":"Main"}]
            }));
            assert_eq!(
                m["bindings"].as_array().unwrap()[3..6].to_vec(),
                vec![
                    json!({"name":"KV","type":"kv_namespace","namespace_id":"kv-id"}),
                    json!({"name":"BUCKET","type":"r2_bucket","bucket_name":"files","jurisdiction":"eu"}),
                    json!({"name":"SVC","type":"service","service":"other","environment":"staging","entrypoint":"Main"}),
                ]
            );
        }
        #[test]
        fn a_kv_binding_without_its_target() {
            assert_eq!(
                message(build(
                    json!({"kv_namespaces":[{"binding":"KV"}]}),
                    None,
                    json!({})
                )),
                failed("validating configured binding")
            );
        }
        #[test]
        fn a_kv_binding_with_an_empty_target() {
            assert_eq!(
                message(build(
                    json!({"kv_namespaces":[{"binding":"KV","id":""}]}),
                    None,
                    json!({})
                )),
                failed("validating configured binding")
            );
        }
        #[test]
        fn a_queue_producer_with_a_delivery_delay() {
            let m = built(
                json!({"queues":{"producers":[{"binding":"Q","queue":"jobs","delivery_delay":30}]}}),
            );
            assert_eq!(
                m["bindings"][3],
                json!({"name":"Q","type":"queue","queue_name":"jobs","delivery_delay":30})
            );
        }
        #[test]
        fn a_queue_producer_without_a_queue_name() {
            assert_eq!(
                message(build(
                    json!({"queues":{"producers":[{"binding":"Q"}]}}),
                    None,
                    json!({})
                )),
                failed("validating Queue producer binding")
            );
        }
        #[test]
        fn string_vars_are_plain_text_and_other_vars_are_json() {
            let m = built(json!({"vars":{"A":"text","B":{"n":1}}}));
            assert_eq!(
                m["bindings"].as_array().unwrap()[3..5].to_vec(),
                vec![
                    json!({"name":"A","type":"plain_text","text":"text"}),
                    json!({"name":"B","type":"json","json":{"n":1}}),
                ]
            );
        }
        #[test]
        fn an_existing_enrichment_mode_is_kept() {
            let m = build(
                json!({}),
                None,
                json!({"bindings":[{"name":"AI_ENRICHMENT_MODE","type":"plain_text","text":"off"}]}),
            )
            .unwrap();
            assert_eq!(
                m["bindings"][0],
                json!({"name":"AI_ENRICHMENT_MODE","type":"plain_text","text":"off"})
            );
        }
        #[test]
        fn existing_secrets_are_not_resent() {
            let m = build(
                json!({}),
                None,
                json!({"bindings":[{"name":"OLD","type":"secret_text"},{"name":"KEY","type":"secret_key"}]}),
            )
            .unwrap();
            assert_eq!(m["bindings"], json!(with_default_mode(base_bindings())));
        }
        #[test]
        fn a_supplied_binding_replaces_the_existing_one_of_the_same_name() {
            let m = build(
                json!({}),
                None,
                json!({"bindings":[{"name":"DB","type":"d1","id":"old"},{"name":"X","type":"plain_text","text":"x"}]}),
            )
            .unwrap();
            assert_eq!(
                m["bindings"].as_array().unwrap()[0],
                json!({"name":"X","type":"plain_text","text":"x"})
            );
        }
        #[test]
        fn an_existing_binding_without_a_type() {
            assert_eq!(
                message(build(json!({}), None, json!({"bindings":[{"name":"X"}]}))),
                failed("reading existing binding")
            );
        }
        #[test]
        fn an_existing_binding_of_an_unsupported_type() {
            assert_eq!(
                message(build(
                    json!({}),
                    None,
                    json!({"bindings":[{"name":"X","type":"durable_object_namespace"}]})
                )),
                "Existing Worker has an unsupported binding type; setup stopped before changes."
            );
        }
        #[test]
        fn a_reserved_var_name() {
            // validate_binding_names rejects this first; the guard inside is a second line of defence.
            assert_eq!(
                message(build(json!({"vars":{"DB":"x"}}), None, json!({}))),
                "Configuration vars conflict with a required or configured binding; setup stopped before changes."
            );
        }
        #[test]
        fn an_unsupported_top_level_field_stops_before_building() {
            assert_eq!(
                message(build(json!({"unknown":1}), None, json!({}))),
                "Configuration contains an unsupported Worker setting; setup stopped before changes."
            );
        }
    }

    mod binding_names {
        use super::*;
        const DUPLICATE: &str =
            "Configuration has a reserved or duplicate binding name; setup stopped before changes.";
        fn names(config: Value) -> Result<()> {
            validate_binding_names(&config, &json!({}))
        }
        fn remote(bindings: Value) -> Result<()> {
            validate_binding_names(&json!({}), &json!({"bindings":bindings}))
        }
        #[test]
        fn an_empty_configuration_and_worker() {
            assert!(names(json!({})).is_ok());
        }
        #[test]
        fn the_required_primary_bindings_in_their_own_fields() {
            assert!(
                names(json!({
                    "d1_databases":[{"binding":"DB"}],
                    "vectorize":[{"binding":"MEMORY_VECTORS"}]
                }))
                .is_ok()
            );
        }
        #[test]
        fn a_required_name_in_the_wrong_field() {
            for config in [
                json!({"kv_namespaces":[{"binding":"DB"}]}),
                json!({"d1_databases":[{"binding":"MEMORY_VECTORS"}]}),
                json!({"vectorize":[{"binding":"DB"}]}),
                json!({"services":[{"binding":"AI"}]}),
                json!({"r2_buckets":[{"binding":"MEMORY_API_KEY"}]}),
            ] {
                assert_eq!(message(names(config.clone())), DUPLICATE, "{config}");
            }
        }
        #[test]
        fn the_same_name_in_two_fields() {
            assert_eq!(
                message(names(json!({
                    "kv_namespaces":[{"binding":"X"}],
                    "r2_buckets":[{"binding":"X"}]
                }))),
                DUPLICATE
            );
        }
        #[test]
        fn the_same_name_twice_in_one_field() {
            assert_eq!(
                message(names(
                    json!({"d1_databases":[{"binding":"DB"},{"binding":"DB"}]})
                )),
                DUPLICATE
            );
        }
        #[test]
        fn rows_without_a_usable_binding_name() {
            for row in [json!({}), json!({"binding":""}), json!({"binding":5})] {
                assert_eq!(
                    message(names(json!({"kv_namespaces":[row]}))),
                    failed("validating binding name")
                );
            }
        }
        #[test]
        fn queue_producers_use_the_same_namespace() {
            assert_eq!(
                message(names(json!({
                    "kv_namespaces":[{"binding":"X"}],
                    "queues":{"producers":[{"binding":"X"}]}
                }))),
                DUPLICATE
            );
        }
        #[test]
        fn a_reserved_queue_binding() {
            assert_eq!(
                message(names(json!({"queues":{"producers":[{"binding":"DB"}]}}))),
                DUPLICATE
            );
        }
        #[test]
        fn a_queue_binding_without_a_name() {
            assert_eq!(
                message(names(json!({"queues":{"producers":[{}]}}))),
                failed("validating Queue binding name")
            );
        }
        #[test]
        fn vars_that_collide_with_bindings_or_secrets() {
            for config in [
                json!({"vars":{"MEMORY_API_KEY":"x"}}),
                json!({"kv_namespaces":[{"binding":"X"}],"vars":{"X":"x"}}),
            ] {
                assert_eq!(
                    message(names(config.clone())),
                    "Configuration vars conflict with a required or configured binding; setup stopped before changes.",
                    "{config}"
                );
            }
        }
        #[test]
        fn a_renamed_ai_binding() {
            assert_eq!(
                message(names(json!({"ai":{"binding":"BRAIN"}}))),
                "The required AI binding cannot be renamed."
            );
        }
        #[test]
        fn the_standard_ai_binding_name() {
            assert!(names(json!({"ai":{"binding":"AI"}})).is_ok());
        }
        #[test]
        fn remote_bindings_without_a_name() {
            for binding in [json!({"type":"d1"}), json!({"name":"","type":"d1"})] {
                assert_eq!(
                    message(remote(json!([binding]))),
                    failed("validating existing binding name")
                );
            }
        }
        #[test]
        fn duplicate_remote_names() {
            assert_eq!(
                message(remote(json!([
                    {"name":"X","type":"plain_text"},
                    {"name":"X","type":"json"}
                ]))),
                "Existing Worker has duplicate binding names; setup stopped before changes."
            );
        }
        #[test]
        fn required_remote_names_with_the_wrong_type() {
            for (name, kind) in [
                ("DB", "vectorize"),
                ("MEMORY_VECTORS", "d1"),
                ("AI", "d1"),
                ("MEMORY_API_KEY", "plain_text"),
            ] {
                assert_eq!(
                    message(remote(json!([{"name":name,"type":kind}]))),
                    "Existing Worker has a conflicting required binding type; setup stopped before changes.",
                    "{name}"
                );
            }
        }
        #[test]
        fn required_remote_names_with_the_right_type() {
            assert!(
                remote(json!([
                    {"name":"DB","type":"d1"},
                    {"name":"MEMORY_VECTORS","type":"vectorize"},
                    {"name":"AI","type":"ai"},
                    {"name":"MEMORY_API_KEY","type":"secret_text"},
                    {"name":"OTHER","type":"anything"}
                ]))
                .is_ok()
            );
        }
    }

    mod config_fields {
        use super::*;
        fn check(config: Value) -> Result<()> {
            validate_config_fields(&config)
        }
        const TOP: &str =
            "Configuration contains an unsupported Worker setting; setup stopped before changes.";
        const BINDING: &str =
            "Configured binding contains an unsupported setting; setup stopped before changes.";
        const NESTED: &str = "Configuration contains an unsupported nested Worker setting; setup stopped before changes.";
        #[test]
        fn an_empty_object() {
            assert!(check(json!({})).is_ok());
        }
        #[test]
        fn a_configuration_that_is_not_an_object() {
            for config in [json!([]), json!("text"), Value::Null] {
                assert_eq!(message(check(config)), failed("reading configuration"));
            }
        }
        #[test]
        fn an_unknown_top_level_key() {
            assert_eq!(message(check(json!({"main_module":"x"}))), TOP);
        }
        #[test]
        fn a_fully_populated_configuration() {
            assert!(
                check(json!({
                    "$schema":"s","name":"n","main":"m","account_id":"a","base_url":"https://x.test",
                    "base_url_source":"explicit","compatibility_date":"d","compatibility_flags":[],
                    "workers_dev":true,"preview_urls":false,"triggers":{"crons":["* * * * *"]},
                    "vars":{"A":"b"},"ai":{"binding":"AI","remote":true},
                    "vectorize":[{"binding":"V","index_name":"i","remote":true}],
                    "d1_databases":[{"binding":"DB","database_id":"i","database_name":"n","migrations_dir":"m","migrations_table":"t","preview_database_id":"p","remote":true}],
                    "observability":{},"secrets":{},"routes":[],"route":"x",
                    "kv_namespaces":[{"binding":"K","id":"i","preview_id":"p","remote":true}],
                    "r2_buckets":[{"binding":"R","bucket_name":"b","preview_bucket_name":"p","jurisdiction":"eu","remote":true}],
                    "services":[{"binding":"S","service":"s","environment":"e","entrypoint":"p"}],
                    "queues":{"producers":[{"binding":"Q","queue":"q","delivery_delay":1}]},
                    "limits":{},"placement":{},"tail_consumers":[],"tags":[],"logpush":false,"usage_model":"standard"
                }))
                .is_ok()
            );
        }
        #[test]
        fn base_url_sources() {
            assert_eq!(
                (
                    check(json!({"base_url_source":"explicit"})).is_ok(),
                    check(json!({"base_url_source":"discovered"})).is_ok(),
                    message(check(json!({"base_url_source":"guessed"}))),
                ),
                (true, true, "Invalid base_url_source setting.".to_owned())
            );
        }
        #[test]
        fn array_fields_that_are_not_arrays() {
            for field in [
                "routes",
                "kv_namespaces",
                "r2_buckets",
                "services",
                "d1_databases",
                "vectorize",
                "compatibility_flags",
                "tail_consumers",
                "tags",
            ] {
                assert_eq!(
                    message(check(json!({field:{}}))),
                    failed("validating Worker configuration array"),
                    "{field}"
                );
            }
        }
        #[test]
        fn object_fields_that_are_not_objects() {
            for field in ["vars", "triggers", "queues", "ai"] {
                assert_eq!(
                    message(check(json!({field:[]}))),
                    failed("validating Worker configuration object"),
                    "{field}"
                );
            }
        }
        #[test]
        fn flag_fields_that_are_not_booleans() {
            for field in ["workers_dev", "preview_urls", "logpush"] {
                assert_eq!(
                    message(check(json!({field:"yes"}))),
                    failed("validating Worker configuration flag"),
                    "{field}"
                );
            }
        }
        #[test]
        fn crons_that_are_not_nonempty_strings() {
            for crons in [json!("x"), json!([""]), json!([5]), json!({})] {
                assert_eq!(
                    message(check(json!({"triggers":{"crons":crons}}))),
                    failed("validating Worker cron configuration")
                );
            }
        }
        #[test]
        fn queue_consumers() {
            assert_eq!(
                message(check(json!({"queues":{"consumers":[]}}))),
                "Queue consumer configuration is unsupported; setup stopped before changes."
            );
        }
        #[test]
        fn binding_rows_that_are_not_objects() {
            assert_eq!(
                message(check(json!({"kv_namespaces":["KV"]}))),
                failed("validating binding configuration object")
            );
        }
        #[test]
        fn unsupported_settings_in_each_binding_type() {
            for field in [
                "kv_namespaces",
                "r2_buckets",
                "services",
                "d1_databases",
                "vectorize",
            ] {
                assert_eq!(
                    message(check(json!({field:[{"binding":"X","surprise":1}]}))),
                    BINDING,
                    "{field}"
                );
            }
        }
        #[test]
        fn unsupported_nested_settings() {
            for config in [
                json!({"triggers":{"other":1}}),
                json!({"queues":{"other":1}}),
                json!({"ai":{"other":1}}),
            ] {
                assert_eq!(message(check(config.clone())), NESTED, "{config}");
            }
        }
        #[test]
        fn queue_producers_with_unsupported_settings_or_shape() {
            for row in [json!({"binding":"Q","surprise":1}), json!("Q")] {
                assert_eq!(
                    message(check(json!({"queues":{"producers":[row]}}))),
                    "Queue producer contains an unsupported setting; setup stopped before changes."
                );
            }
        }
    }

    mod route_plans {
        use super::*;
        const ZONE_ROUTES: &str = "/zones/zone-1/workers/routes";
        fn zones() -> (&'static str, Value) {
            (
                "/zones",
                json!([{"id":"zone-1","name":"example.test"},{"id":"zone-2","name":"sub.example.test"}]),
            )
        }
        fn plan(config: Value, routes: Vec<(&'static str, Value)>) -> (Result<RoutePlan>, Script) {
            let t = Script::routed(routes);
            let result = plan_routes(&t, "/accounts/acc", "acc", "remnifold", &config);
            (result, t)
        }
        fn changes(plan: &RoutePlan) -> Vec<(String, String, Value)> {
            plan.changes
                .iter()
                .map(|c| (c.method.clone(), c.path.clone(), c.body.clone()))
                .collect()
        }
        fn zone_route_plan(route: Value) -> RoutePlan {
            plan(
                json!({"routes":[route]}),
                vec![
                    zones(),
                    (ZONE_ROUTES, json!([])),
                    ("/zones/zone-2/workers/routes", json!([])),
                ],
            )
            .0
            .unwrap()
        }
        fn rejected(route: Value) -> String {
            message(
                plan(
                    json!({"routes":[route]}),
                    vec![
                        zones(),
                        ("/workers/domains", json!([])),
                        (ZONE_ROUTES, json!([])),
                    ],
                )
                .0,
            )
        }
        fn custom_body(zone: &str, enabled: bool, previews: bool) -> Value {
            json!({"hostname":"memory.example.test","service":"remnifold","environment":"production","zone_id":zone,"enabled":enabled,"previews_enabled":previews})
        }
        fn custom_plan(route: Value, domains: Value) -> (Result<RoutePlan>, Script) {
            plan(
                json!({"routes":[route]}),
                vec![zones(), ("/workers/domains", domains)],
            )
        }
        #[test]
        fn no_routes_make_no_requests() {
            let (p, t) = plan(json!({}), vec![]);
            let p = p.unwrap();
            assert_eq!(
                (changes(&p), p.public_endpoint, t.requests()),
                (vec![], None, Vec::<String>::new())
            );
        }
        #[test]
        fn a_null_route_is_ignored() {
            let (p, t) = plan(json!({"route":null}), vec![]);
            assert_eq!(
                (changes(&p.unwrap()), t.requests()),
                (vec![], Vec::<String>::new())
            );
        }
        #[test]
        fn a_single_route_string_posts_a_route_in_the_matching_zone() {
            let (p, t) = plan(
                json!({"route":"api.example.test/*"}),
                vec![zones(), (ZONE_ROUTES, json!([]))],
            );
            let p = p.unwrap();
            assert_eq!(
                (changes(&p), p.public_endpoint, t.requests()),
                (
                    vec![(
                        "POST".to_owned(),
                        ZONE_ROUTES.to_owned(),
                        json!({"pattern":"api.example.test/*","script":"remnifold"})
                    )],
                    None,
                    vec![
                        "GET /zones?account.id=acc&page=1&per_page=100".to_owned(),
                        "GET /zones/zone-1/workers/routes?page=1&per_page=100".to_owned(),
                    ]
                )
            );
        }
        #[test]
        fn an_explicit_zone_id_skips_the_zone_listing() {
            let (p, t) = plan(
                json!({"routes":[{"pattern":"api.example.test/*","zone_id":"zone-9"}]}),
                vec![("/zones/zone-9/workers/routes", json!([]))],
            );
            assert_eq!(
                (changes(&p.unwrap()), t.requests()),
                (
                    vec![(
                        "POST".to_owned(),
                        "/zones/zone-9/workers/routes".to_owned(),
                        json!({"pattern":"api.example.test/*","script":"remnifold"})
                    )],
                    vec!["GET /zones/zone-9/workers/routes?page=1&per_page=100".to_owned()]
                )
            );
        }
        #[test]
        fn the_longest_matching_zone_name_wins() {
            let p = zone_route_plan(json!("x.sub.example.test/*"));
            assert_eq!(changes(&p)[0].1, "/zones/zone-2/workers/routes");
        }
        #[test]
        fn a_zone_name_overrides_the_longest_match() {
            let p = zone_route_plan(
                json!({"pattern":"x.sub.example.test/*","zone_name":"example.test"}),
            );
            assert_eq!(changes(&p)[0].1, "/zones/zone-1/workers/routes");
        }
        #[test]
        fn the_zone_itself_matches_its_apex() {
            let p = zone_route_plan(json!("example.test/*"));
            assert_eq!(changes(&p)[0].1, "/zones/zone-1/workers/routes");
        }
        #[test]
        fn a_host_that_only_ends_with_the_zone_name_does_not_match() {
            assert_eq!(
                rejected(json!("notexample.test/*")),
                "No accessible Cloudflare zone matches the Worker route."
            );
        }
        #[test]
        fn a_scheme_and_leading_wildcard_are_stripped_from_the_host() {
            let p = zone_route_plan(json!("https://*.example.test/*"));
            assert_eq!(changes(&p)[0].2["pattern"], "https://*.example.test/*");
        }
        #[test]
        fn routes_share_one_zone_listing_and_one_route_listing_per_zone() {
            let (p, t) = plan(
                json!({"routes":["a.example.test/*","b.example.test/*"]}),
                vec![zones(), (ZONE_ROUTES, json!([]))],
            );
            assert_eq!((changes(&p.unwrap()).len(), t.requests().len()), (2, 2));
        }
        #[test]
        fn an_existing_route_for_this_worker_needs_no_change() {
            let (p, _) = plan(
                json!({"route":"api.example.test/*"}),
                vec![
                    zones(),
                    (
                        ZONE_ROUTES,
                        json!([{"pattern":"api.example.test/*","script":"remnifold"}]),
                    ),
                ],
            );
            assert_eq!(changes(&p.unwrap()), vec![]);
        }
        #[test]
        fn an_existing_route_for_another_worker() {
            let (p, _) = plan(
                json!({"route":"api.example.test/*"}),
                vec![
                    zones(),
                    (
                        ZONE_ROUTES,
                        json!([{"pattern":"api.example.test/*","script":"another"}]),
                    ),
                ],
            );
            assert_eq!(
                message(p),
                "Worker route already belongs to a different Worker; setup stopped before changes."
            );
        }
        #[test]
        fn a_zone_id_that_is_not_an_identifier() {
            assert_eq!(
                rejected(json!({"pattern":"api.example.test/*","zone_id":"bad id"})),
                "Invalid route zone ID."
            );
        }
        #[test]
        fn a_zone_without_a_usable_id() {
            for row in [
                json!({"name":"example.test"}),
                json!({"id":"bad id","name":"example.test"}),
            ] {
                let (p, _) = plan(
                    json!({"route":"example.test/*"}),
                    vec![("/zones", json!([row]))],
                );
                assert_eq!(message(p), failed("reading route zone"));
            }
        }
        #[test]
        fn routes_that_are_neither_strings_nor_objects() {
            for route in [json!(5), json!(true), json!([])] {
                assert_eq!(rejected(route), "Worker route must be a string or object.");
            }
        }
        #[test]
        fn an_object_without_a_pattern() {
            assert_eq!(
                rejected(json!({"zone_id":"zone-1"})),
                "Worker route must have a pattern."
            );
        }
        #[test]
        fn an_unsupported_route_key() {
            assert_eq!(
                rejected(json!({"pattern":"api.example.test/*","script":"x"})),
                "Worker route contains an unsupported setting; setup stopped before changes."
            );
        }
        #[test]
        fn string_fields_with_the_wrong_type() {
            for key in ["pattern", "zone_id", "zone_name"] {
                assert_eq!(
                    rejected(json!({"pattern":"api.example.test/*",key:5})),
                    "Worker route string field has an invalid type.",
                    "{key}"
                );
            }
        }
        #[test]
        fn boolean_fields_with_the_wrong_type() {
            for key in ["custom_domain", "enabled", "previews_enabled"] {
                assert_eq!(
                    rejected(json!({"pattern":"api.example.test/*",key:"yes"})),
                    "Worker route boolean field has an invalid type.",
                    "{key}"
                );
            }
        }
        #[test]
        fn patterns_with_forbidden_characters() {
            for pattern in [
                "",
                "a.example.test/?q",
                "a.example.test/#x",
                "u@example.test/*",
                "a\u{7}.example.test",
            ] {
                assert_eq!(
                    rejected(json!(pattern)),
                    "Invalid Worker route pattern.",
                    "{pattern:?}"
                );
            }
        }
        #[test]
        fn hostnames_that_are_empty_or_use_other_characters() {
            for pattern in [
                "/only-a-path",
                "bad_host.example.test/*",
                "https:///x",
                "*./x",
            ] {
                assert_eq!(
                    rejected(json!(pattern)),
                    "Worker route hostname is invalid.",
                    "{pattern}"
                );
            }
        }
        #[test]
        fn enable_settings_need_a_custom_domain() {
            for key in ["enabled", "previews_enabled"] {
                assert_eq!(
                    rejected(json!({"pattern":"api.example.test/*",key:true})),
                    "Domain enable and preview settings require custom_domain: true.",
                    "{key}"
                );
            }
        }
        #[test]
        fn custom_domains_must_be_bare_hostnames() {
            for pattern in ["*.example.test", "example.test/x", "https://example.test"] {
                assert_eq!(
                    rejected(json!({"pattern":pattern,"custom_domain":true})),
                    "Custom domain patterns must be hostnames without wildcards, paths or schemes.",
                    "{pattern}"
                );
            }
        }
        #[test]
        fn a_new_custom_domain_is_put_and_becomes_the_public_endpoint() {
            let (p, t) = custom_plan(
                json!({"pattern":"memory.example.test","custom_domain":true}),
                json!([]),
            );
            let p = p.unwrap();
            assert_eq!(
                (changes(&p), p.public_endpoint, t.requests().len()),
                (
                    vec![(
                        "PUT".to_owned(),
                        "/accounts/acc/workers/domains".to_owned(),
                        custom_body("zone-1", true, false)
                    )],
                    Some("https://memory.example.test".to_owned()),
                    2
                )
            );
        }
        #[test]
        fn a_preview_only_custom_domain_is_not_the_public_endpoint() {
            let (p, _) = custom_plan(
                json!({"pattern":"memory.example.test","custom_domain":true,"enabled":false,"previews_enabled":true}),
                json!([]),
            );
            let p = p.unwrap();
            assert_eq!(
                (changes(&p)[0].2.clone(), p.public_endpoint),
                (custom_body("zone-1", false, true), None)
            );
        }
        #[test]
        fn a_custom_domain_with_neither_hostname_nor_preview_routing() {
            let (p, _) = custom_plan(
                json!({"pattern":"memory.example.test","custom_domain":true,"enabled":false}),
                json!([]),
            );
            assert_eq!(
                message(p),
                "Custom domain must enable hostname or preview routing."
            );
        }
        #[test]
        fn an_identical_existing_domain_needs_no_change_but_still_names_the_endpoint() {
            let (p, _) = custom_plan(
                json!({"pattern":"memory.example.test","custom_domain":true}),
                json!([{"hostname":"Memory.Example.Test","service":"remnifold","zone_id":"zone-1","enabled":true,"previews_enabled":false}]),
            );
            let p = p.unwrap();
            assert_eq!(
                (changes(&p), p.public_endpoint),
                (vec![], Some("https://memory.example.test".to_owned()))
            );
        }
        #[test]
        fn an_existing_domain_whose_preview_setting_differs_is_updated() {
            let (p, _) = custom_plan(
                json!({"pattern":"memory.example.test","custom_domain":true,"previews_enabled":true}),
                json!([{"hostname":"memory.example.test","service":"remnifold","environment":"production","zone_id":"zone-1","enabled":true,"previews_enabled":false}]),
            );
            assert_eq!(changes(&p.unwrap())[0].2, custom_body("zone-1", true, true));
        }
        #[test]
        fn an_existing_domain_for_another_worker_or_environment() {
            for found in [
                json!({"hostname":"memory.example.test","service":"another","zone_id":"zone-1"}),
                json!({"hostname":"memory.example.test","service":"remnifold","environment":"staging","zone_id":"zone-1"}),
            ] {
                let (p, _) = custom_plan(
                    json!({"pattern":"memory.example.test","custom_domain":true}),
                    json!([found.clone()]),
                );
                assert_eq!(
                    message(p),
                    "Custom domain already belongs to a different Worker; setup stopped before changes.",
                    "{found}"
                );
            }
        }
        #[test]
        fn an_existing_domain_in_another_zone() {
            let (p, _) = custom_plan(
                json!({"pattern":"memory.example.test","custom_domain":true}),
                json!([{"hostname":"memory.example.test","service":"remnifold","zone_id":"zone-2"}]),
            );
            assert_eq!(
                message(p),
                "Custom domain has a conflicting zone; setup stopped before changes."
            );
        }
        #[test]
        fn an_existing_disabled_domain_keeps_its_state_when_unchanged() {
            let (p, _) = custom_plan(
                json!({"pattern":"memory.example.test","custom_domain":true}),
                json!([{"hostname":"memory.example.test","service":"remnifold","zone_id":"zone-1","enabled":false,"previews_enabled":true}]),
            );
            let p = p.unwrap();
            assert_eq!((changes(&p), p.public_endpoint), (vec![], None));
        }
    }

    mod state_location {
        use super::*;
        const OUTSIDE: &str = "Server state must be outside the repository and plugin directories.";
        #[test]
        fn a_relative_path() {
            assert_eq!(
                message(validate_state(Path::new("state/config.json"))),
                "Server state path must be absolute."
            );
        }
        #[test]
        fn a_parent_directory_component() {
            let path = scratch().join("a").join("..").join("config.json");
            assert_eq!(
                message(validate_state(&path)),
                "Server state path must not contain parent or current-directory components."
            );
        }
        #[test]
        fn a_path_inside_the_repository() {
            let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("state/config.json");
            assert_eq!(message(validate_state(&path)), OUTSIDE);
        }
        #[test]
        fn plugin_and_marketplace_directories_in_any_case() {
            for dir in ["plugins", "Plugins", "MARKETPLACES"] {
                let path = scratch().join(dir).join("config.json");
                assert_eq!(message(validate_state(&path)), OUTSIDE, "{dir}");
            }
        }
        #[test]
        fn a_new_file_in_a_fresh_folder() {
            assert!(validate_state(&scratch().join("state").join("config.json")).is_ok());
        }
        #[test]
        fn a_linked_ancestor() {
            let root = scratch();
            let target = root.join("target");
            let link = root.join("link");
            fs::create_dir_all(&target).unwrap();
            #[cfg(windows)]
            {
                let status = std::process::Command::new("cmd")
                    .args(["/D", "/C", "mklink", "/J"])
                    .arg(&link)
                    .arg(&target)
                    .output()
                    .unwrap()
                    .status;
                assert!(status.success());
            }
            #[cfg(unix)]
            std::os::unix::fs::symlink(&target, &link).unwrap();
            assert_eq!(
                message(validate_state(&link.join("config.json"))),
                "Server state path has a linked ancestor."
            );
        }
    }

    mod runtime_root_discovery {
        use super::*;
        fn mark_git(root: &Path) {
            fs::create_dir_all(root.join(".git")).unwrap();
        }
        #[test]
        fn the_working_directory_finds_the_repository_root_once() {
            let repo = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
            let roots = runtime_roots(None).unwrap();
            assert_eq!(roots.iter().filter(|r| r.as_path() == repo).count(), 1);
        }
        #[test]
        fn nested_markers_are_each_reported_once() {
            let outer = scratch();
            let inner = outer.join("inner");
            mark_git(&outer);
            fs::create_dir_all(inner.join(".codex-plugin")).unwrap();
            fs::write(inner.join(".codex-plugin/plugin.json"), "{}").unwrap();
            let input = inner.join("server/wrangler.jsonc");
            fs::create_dir_all(input.parent().unwrap()).unwrap();
            fs::write(&input, "{}").unwrap();
            let roots = runtime_roots(Some(&input)).unwrap();
            assert_eq!(
                (
                    roots.iter().filter(|r| **r == outer).count(),
                    roots.iter().filter(|r| **r == inner).count()
                ),
                (1, 1)
            );
        }
        #[test]
        fn a_folder_without_markers_is_not_a_root() {
            let root = scratch();
            let input = root.join("config.jsonc");
            fs::create_dir_all(&root).unwrap();
            fs::write(&input, "{}").unwrap();
            assert!(!runtime_roots(Some(&input)).unwrap().contains(&root));
        }
        #[test]
        fn a_native_manifest_marks_a_root_only_next_to_a_server_folder() {
            let marked = scratch();
            let unmarked = scratch();
            for root in [&marked, &unmarked] {
                fs::create_dir_all(root.join("native")).unwrap();
                fs::write(root.join("native/Cargo.toml"), "").unwrap();
            }
            fs::create_dir_all(marked.join("server")).unwrap();
            let roots = runtime_roots(Some(&marked.join("native/x.json"))).unwrap();
            let other = runtime_roots(Some(&unmarked.join("native/x.json"))).unwrap();
            assert_eq!(
                (roots.contains(&marked), other.contains(&unmarked)),
                (true, false)
            );
        }
    }

    mod explicit_urls {
        use super::*;
        fn resolve(o: &Options, config: Value) -> Result<Option<String>> {
            explicit_base_url(o, &config)
        }
        fn defaults() -> Options {
            parse(&[]).unwrap()
        }
        fn renamed(previous: &str, base: &str, extra: Value) -> Result<Option<String>> {
            let mut config = json!({"name":previous,"base_url":base});
            for (k, v) in extra.as_object().unwrap() {
                config[k] = v.clone();
            }
            resolve(&parse(&args(&["--worker-name", "other"])).unwrap(), config)
        }
        #[test]
        fn the_command_line_value_wins_and_loses_its_trailing_slash() {
            let o = parse(&args(&["--base-url", "https://flag.example.test/"])).unwrap();
            assert_eq!(
                resolve(&o, json!({"base_url":"https://saved.example.test"})).unwrap(),
                Some("https://flag.example.test".to_owned())
            );
        }
        #[test]
        fn a_missing_saved_value() {
            assert_eq!(resolve(&defaults(), json!({})).unwrap(), None);
        }
        #[test]
        fn a_saved_value_that_is_not_a_valid_endpoint() {
            assert_eq!(
                message(resolve(
                    &defaults(),
                    json!({"base_url":"http://example.com"})
                )),
                "--base-url must use HTTPS (HTTP is accepted only for localhost), without credentials, query or fragment."
            );
        }
        #[test]
        fn a_workers_dev_url_of_the_previous_worker_is_dropped_on_rename() {
            assert_eq!(
                renamed(
                    "old",
                    "https://old.sub.workers.dev",
                    json!({"base_url_source":"explicit"})
                )
                .unwrap(),
                None
            );
        }
        #[test]
        fn a_workers_dev_url_of_another_name_survives_a_rename_when_explicit() {
            assert_eq!(
                renamed(
                    "old",
                    "https://new.sub.workers.dev",
                    json!({"base_url_source":"explicit"})
                )
                .unwrap(),
                Some("https://new.sub.workers.dev".to_owned())
            );
        }
        #[test]
        fn an_external_url_survives_a_rename_when_explicit() {
            assert_eq!(
                renamed(
                    "old",
                    "https://old.example.test",
                    json!({"base_url_source":"explicit"})
                )
                .unwrap(),
                Some("https://old.example.test".to_owned())
            );
        }
        #[test]
        fn the_same_worker_name_keeps_an_explicit_workers_dev_url() {
            let o = parse(&args(&["--worker-name", "old"])).unwrap();
            assert_eq!(
                resolve(
                    &o,
                    json!({"name":"old","base_url":"https://old.sub.workers.dev","base_url_source":"explicit"})
                )
                .unwrap(),
                Some("https://old.sub.workers.dev".to_owned())
            );
        }
        #[test]
        fn a_discovered_source_is_recomputed() {
            assert_eq!(
                resolve(
                    &defaults(),
                    json!({"base_url":"https://x.example.test","base_url_source":"discovered"})
                )
                .unwrap(),
                None
            );
        }
        #[test]
        fn an_explicit_source_is_kept() {
            assert_eq!(
                resolve(
                    &defaults(),
                    json!({"base_url":"https://x.sub.workers.dev","base_url_source":"explicit"})
                )
                .unwrap(),
                Some("https://x.sub.workers.dev".to_owned())
            );
        }
        #[test]
        fn a_legacy_external_url_without_routes_is_kept() {
            assert_eq!(
                resolve(&defaults(), json!({"base_url":"https://x.example.test"})).unwrap(),
                Some("https://x.example.test".to_owned())
            );
        }
        #[test]
        fn a_legacy_workers_dev_url_is_recomputed() {
            assert_eq!(
                resolve(&defaults(), json!({"base_url":"https://x.sub.workers.dev"})).unwrap(),
                None
            );
        }
        #[test]
        fn a_legacy_url_with_a_custom_domain_route_is_recomputed() {
            for config in [
                json!({"base_url":"https://x.example.test","routes":[{"pattern":"x.example.test","custom_domain":true}]}),
                json!({"base_url":"https://x.example.test","route":{"pattern":"x.example.test","custom_domain":true}}),
            ] {
                assert_eq!(
                    resolve(&defaults(), config.clone()).unwrap(),
                    None,
                    "{config}"
                );
            }
        }
        #[test]
        fn a_legacy_url_with_only_ordinary_routes_is_kept() {
            assert_eq!(
                resolve(
                    &defaults(),
                    json!({"base_url":"https://x.example.test","routes":[{"pattern":"x.example.test/*"}]})
                )
                .unwrap(),
                Some("https://x.example.test".to_owned())
            );
        }
        #[test]
        fn an_input_file_makes_a_legacy_workers_dev_url_authoritative() {
            let mut o = defaults();
            o.config = Some(env::temp_dir().join("r3-input.json"));
            assert_eq!(
                resolve(&o, json!({"base_url":"https://x.sub.workers.dev"})).unwrap(),
                Some("https://x.sub.workers.dev".to_owned())
            );
        }
        #[test]
        fn an_unknown_source_falls_back_to_the_legacy_rules() {
            assert_eq!(
                resolve(
                    &defaults(),
                    json!({"base_url":"https://x.sub.workers.dev","base_url_source":"other"})
                )
                .unwrap(),
                None
            );
        }
    }

    mod execute_inputs {
        use super::*;
        fn run_apply(extra: &[&str], config: Value) -> (Result<()>, Script) {
            let mut all = vec!["--apply"];
            all.extend_from_slice(extra);
            let t = Script::routed(vec![
                ("/accounts", json!([])),
                ("/d1/database", json!([])),
                ("/vectorize/v2/indexes", json!([])),
                ("/workers/scripts", json!([])),
            ]);
            let result = execute(
                &t,
                &parse(&args(&all)).unwrap(),
                config,
                &state(),
                Some("k"),
            );
            (result, t)
        }
        #[test]
        fn no_account_is_reachable() {
            let (r, _) = run_apply(&[], json!({}));
            assert_eq!(
                message(r),
                "Specify --account-id when the token can access zero or multiple accounts."
            );
        }
        #[test]
        fn several_accounts_are_ambiguous() {
            let t = Script::queued(vec![ok(json!([{"id":"a"},{"id":"b"}]))]);
            let r = execute(&t, &parse(&[]).unwrap(), json!({}), &state(), None);
            assert_eq!(
                message(r),
                "Specify --account-id when the token can access zero or multiple accounts."
            );
        }
        #[test]
        fn an_account_without_an_id() {
            let t = Script::queued(vec![ok(json!([{}]))]);
            let r = execute(&t, &parse(&[]).unwrap(), json!({}), &state(), None);
            assert_eq!(message(r), failed("selecting account"));
        }
        #[test]
        fn an_invalid_configured_account_stops_before_any_request() {
            let (r, t) = run_apply(&[], json!({"account_id":"bad id"}));
            assert_eq!(
                (message(r), t.requests()),
                (
                    "Invalid Cloudflare account ID.".to_owned(),
                    Vec::<String>::new()
                )
            );
        }
        #[test]
        fn the_account_flag_wins_over_the_configured_account() {
            let (_, t) = run_apply(
                &["--account-id", "flag-acct"],
                json!({"account_id":"config-acct","d1_databases":[{"binding":"DB","migrations_table":5}]}),
            );
            assert!(t.requests()[0].starts_with("GET /accounts/flag-acct/d1/database"));
        }
        #[test]
        fn a_migrations_table_that_is_not_a_string() {
            let (r, _) = run_apply(
                &["--account-id", "acct"],
                json!({"d1_databases":[{"binding":"DB","migrations_table":5}]}),
            );
            assert_eq!(message(r), "migrations_table must be a nonempty string.");
        }
        #[test]
        fn an_empty_migrations_table() {
            let (r, _) = run_apply(
                &["--account-id", "acct"],
                json!({"d1_databases":[{"binding":"DB","migrations_table":""}]}),
            );
            assert_eq!(message(r), "Invalid migrations_table setting.");
        }
        #[test]
        fn a_location_hint_is_sent_when_the_database_is_created() {
            let f = Fixture::new();
            execute(
                &f,
                &parse(&args(&["--apply", "--location", "weur"])).unwrap(),
                json!({}),
                &state(),
                Some("k"),
            )
            .unwrap();
            let calls = f.calls.borrow();
            let create = calls
                .iter()
                .find(|(m, p, _)| m == "POST" && p.ends_with("/d1/database"))
                .unwrap();
            assert_eq!(
                create.2,
                Some(json!({"name":"remnifold","primary_location_hint":"weur"}))
            );
        }
        #[test]
        fn a_jurisdiction_is_sent_when_the_database_is_created() {
            let f = Fixture::new();
            execute(
                &f,
                &parse(&args(&["--apply", "--jurisdiction", "eu"])).unwrap(),
                json!({}),
                &state(),
                Some("k"),
            )
            .unwrap();
            let calls = f.calls.borrow();
            let create = calls
                .iter()
                .find(|(m, p, _)| m == "POST" && p.ends_with("/d1/database"))
                .unwrap();
            assert_eq!(
                create.2,
                Some(json!({"name":"remnifold","jurisdiction":"eu"}))
            );
        }
    }

    mod command_entry {
        use super::*;
        #[test]
        fn the_help_flag_returns_before_any_state_or_network_access() {
            assert!(run(&args(&["--help"])).is_ok());
        }
        #[test]
        fn an_argument_error_is_returned_unchanged() {
            assert_eq!(
                message(run(&args(&["--bogus", "x"]))),
                "Unknown server-setup option. Use server-setup --help."
            );
        }
    }
}
