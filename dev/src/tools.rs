use anyhow::{Context, Result, bail};
use base64::{Engine, engine::general_purpose::STANDARD};
use flate2::read::GzDecoder;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha512};
use std::{
    collections::BTreeMap,
    fs,
    io::{Read, Write},
    path::{Component, Path, PathBuf},
    process::Command,
    time::Duration,
};

#[derive(Debug)]
pub struct Toolchain {
    pub esbuild: PathBuf,
    pub tsc: PathBuf,
    pub workerd: PathBuf,
    pub cloudflare_types: PathBuf,
}
#[derive(Deserialize)]
struct Manifest {
    schema: u32,
    targets: BTreeMap<String, BTreeMap<String, Package>>,
}
#[derive(Deserialize, Serialize)]
struct Package {
    version: String,
    url: String,
    integrity: String,
    entry: String,
}
#[derive(Deserialize, Serialize)]
struct Receipt {
    target: String,
    package: Package,
    files: BTreeMap<String, String>,
}
const MAX_ARCHIVE: u64 = 256 * 1024 * 1024;
const MAX_UNPACKED: u64 = 1024 * 1024 * 1024;
fn host() -> Result<&'static str> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("windows", "x86_64") => Ok("x86_64-pc-windows-msvc"),
        ("macos", "aarch64") => Ok("aarch64-apple-darwin"),
        ("linux", "x86_64") => Ok("x86_64-unknown-linux-gnu"),
        ("linux", "aarch64") => Ok("aarch64-unknown-linux-gnu"),
        other => bail!("unsupported toolchain host: {other:?}"),
    }
}
#[cfg(windows)]
fn is_reparse_point(metadata: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    metadata.file_attributes() & 0x400 != 0
}
#[cfg(not(windows))]
fn is_reparse_point(_metadata: &fs::Metadata) -> bool {
    false
}
fn reject_linked_ancestor(p: &Path) -> Result<()> {
    if let Ok(m) = fs::symlink_metadata(p) {
        if m.file_type().is_symlink() {
            bail!("linked cache ancestor: {}", p.display());
        }
        if is_reparse_point(&m) {
            bail!("reparse cache ancestor: {}", p.display());
        }
    }
    Ok(())
}
fn safe_root(root: &Path) -> Result<()> {
    if !root.is_absolute() {
        bail!("tool cache must be an absolute path");
    }
    for p in root.ancestors() {
        reject_linked_ancestor(p)?;
    }
    Ok(())
}
fn digest_reader(mut reader: impl Read) -> Result<String> {
    let mut hash = Sha512::new();
    let mut buf = [0u8; 65536];
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hash.update(&buf[..n]);
    }
    Ok(format!("sha512-{}", STANDARD.encode(hash.finalize())))
}
fn digest(path: &Path) -> Result<String> {
    digest_reader(fs::File::open(path)?)
}
fn inventory_entry(p: &Path, base: &Path, files: &mut BTreeMap<String, String>) -> Result<()> {
    safe_root(p)?;
    let m = fs::symlink_metadata(p)?;
    if m.is_dir() {
        inventory(p, base, files)?;
    } else if m.is_file() {
        inventory_file(p, base, files)?;
    } else {
        bail!("nonregular tool cache file: {}", p.display());
    }
    Ok(())
}
fn inventory_file(p: &Path, base: &Path, files: &mut BTreeMap<String, String>) -> Result<()> {
    let key = p.strip_prefix(base)?.to_string_lossy().replace('\\', "/");
    if key != "receipt.json" && key != "archive.tgz" {
        files.insert(key, digest(p)?);
    }
    Ok(())
}
fn inventory(dir: &Path, base: &Path, files: &mut BTreeMap<String, String>) -> Result<()> {
    for e in fs::read_dir(dir)? {
        inventory_entry(&e?.path(), base, files)?;
    }
    Ok(())
}
fn pe_header_matches(b: &[u8]) -> Result<bool> {
    if b.len() < 64 || &b[..2] != b"MZ" {
        return Ok(false);
    }
    let offset = u32::from_le_bytes(b[60..64].try_into()?) as usize;
    Ok(offset + 6 <= b.len()
        && &b[offset..offset + 4] == b"PE\0\0"
        && u16::from_le_bytes(b[offset + 4..offset + 6].try_into()?) == 0x8664)
}
fn elf_header_matches(b: &[u8], arm: bool) -> Result<bool> {
    Ok(b.len() >= 20
        && &b[..4] == b"\x7fELF"
        && b[4] == 2
        && b[5] == 1
        && u16::from_le_bytes(b[18..20].try_into()?) == if arm { 183 } else { 62 })
}
fn mach_header_matches(b: &[u8], arm: bool) -> Result<bool> {
    Ok(b.len() >= 8
        && b[..4] == [0xcf, 0xfa, 0xed, 0xfe]
        && u32::from_le_bytes(b[4..8].try_into()?) == if arm { 0x0100000c } else { 0x01000007 })
}
/// ファイル先頭（最大 4096 バイト）が、対象 target の実行ファイルの形式・アーキテクチャと一致するか。
fn header_matches(head: &[u8], target: &str) -> Result<bool> {
    let arm = target.starts_with("aarch64");
    if target.contains("windows") {
        pe_header_matches(head)
    } else if target.contains("linux") {
        elf_header_matches(head, arm)
    } else {
        mach_header_matches(head, arm)
    }
}
#[cfg(unix)]
fn require_executable(path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    if fs::metadata(path)?.permissions().mode() & 0o111 == 0 {
        bail!("tool is not executable");
    }
    Ok(())
}
#[cfg(not(unix))]
fn require_executable(_path: &Path) -> Result<()> {
    Ok(())
}
fn native_header(path: &Path, target: &str) -> Result<()> {
    let mut f = fs::File::open(path)?;
    let mut b = [0u8; 4096];
    let n = f.read(&mut b)?;
    if !header_matches(&b[..n], target)? {
        bail!(
            "tool executable does not match {target}: {}",
            path.display()
        );
    }
    require_executable(path)
}
fn check_receipt(dir: &Path, target: &str, package: &Package) -> Result<Receipt> {
    let receipt: Receipt = serde_json::from_slice(&fs::read(dir.join("receipt.json"))?)?;
    if receipt.target != target
        || serde_json::to_value(&receipt.package)? != serde_json::to_value(package)?
    {
        bail!("tool cache receipt mismatch");
    }
    Ok(receipt)
}
/// 検証済みのアーカイブから、ファイルごとのダイジェストを取り出す。
fn authenticated_digests(archive_path: &Path) -> Result<BTreeMap<String, String>> {
    let mut trusted = BTreeMap::new();
    let mut archive = tar::Archive::new(GzDecoder::new(fs::File::open(archive_path)?));
    let mut total = 0u64;
    for e in archive.entries()? {
        let mut e = e?;
        if !e.header().entry_type().is_file() {
            continue;
        }
        total = total
            .checked_add(e.size())
            .context("cache archive size overflow")?;
        if total > MAX_UNPACKED {
            bail!("cached archive exceeds extraction limit");
        }
        let path = e.path()?.to_string_lossy().into_owned();
        trusted.insert(path, digest_reader(&mut e)?);
    }
    Ok(trusted)
}
/// workerd の `--version` は `YYYY-MM-DD` の形で出るため、パッケージの版 `1.YYYYMMDD.N` から作る。
fn expected_version(key: &str, package: &Package) -> String {
    if key == "workerd" {
        format!(
            "{}-{}-{}",
            &package.version[2..6],
            &package.version[6..8],
            &package.version[8..10]
        )
    } else {
        package.version.clone()
    }
}
fn check_native_tool(entry: &Path, target: &str, key: &str, package: &Package) -> Result<()> {
    native_header(entry, target)?;
    let output = Command::new(entry)
        .arg("--version")
        .output()
        .context("check native tool version")?;
    let version = String::from_utf8_lossy(&output.stdout);
    let expected = expected_version(key, package);
    if !output.status.success()
        || !(version.contains(&package.version) || version.contains(&expected))
    {
        bail!("unexpected {key} version: {}", version.trim());
    }
    Ok(())
}
fn verify(dir: &Path, target: &str, package: &Package, key: &str) -> Result<PathBuf> {
    safe_root(dir)?;
    safe_root(&dir.join("receipt.json"))?;
    safe_root(&dir.join("archive.tgz"))?;
    let receipt = check_receipt(dir, target, package)?;
    let archive_path = dir.join("archive.tgz");
    if fs::metadata(&archive_path)?.len() > MAX_ARCHIVE {
        bail!("cached archive exceeds size limit");
    }
    if digest(&archive_path)? != package.integrity {
        bail!("cached tool archive integrity mismatch");
    }
    if authenticated_digests(&archive_path)? != receipt.files {
        bail!("tool cache receipt differs from authenticated archive");
    }
    let mut files = BTreeMap::new();
    inventory(dir, dir, &mut files)?;
    if files != receipt.files || files.is_empty() {
        bail!("tool cache was modified: {}", dir.display());
    }
    check_entry(&dir.join(&package.entry), target, key, package)
}
fn check_entry(entry: &Path, target: &str, key: &str, package: &Package) -> Result<PathBuf> {
    if key != "cloudflare_types" {
        check_native_tool(entry, target, key, package)?;
    } else if fs::metadata(entry)?.len() == 0 {
        bail!("empty Cloudflare declarations");
    }
    Ok(entry.to_path_buf())
}
fn trusted_url(raw: &str) -> Result<url::Url> {
    let url = url::Url::parse(raw)?;
    if url.scheme() != "https" || url.host_str() != Some("registry.npmjs.org") {
        bail!("untrusted tool archive URL");
    }
    Ok(url)
}
fn check_archive_integrity(bytes: &[u8], package: &Package, key: &str) -> Result<()> {
    if bytes.len() as u64 > MAX_ARCHIVE
        || format!("sha512-{}", STANDARD.encode(Sha512::digest(bytes))) != package.integrity
    {
        bail!("tool archive integrity mismatch: {key}");
    }
    Ok(())
}
fn check_entry_path(path: &Path) -> Result<()> {
    if !path.components().all(|c| matches!(c, Component::Normal(_)))
        || !path.starts_with("package")
        || path.to_string_lossy().contains(['\\', ':'])
    {
        bail!("unsafe tool archive path");
    }
    Ok(())
}
fn check_entry_kind(kind: tar::EntryType) -> Result<()> {
    if !kind.is_file() && !kind.is_dir() {
        bail!("tool archive contains links or special files");
    }
    Ok(())
}
/// 展開するファイル数・合計サイズ・1 ファイルのサイズの上限を数える。
#[derive(Default)]
struct ExtractionBudget {
    count: u64,
    total: u64,
}
impl ExtractionBudget {
    fn charge(&mut self, size: u64) -> Result<()> {
        self.count += 1;
        self.total = self
            .total
            .checked_add(size)
            .context("archive size overflow")?;
        if self.count > 20000 || self.total > MAX_UNPACKED || size > MAX_ARCHIVE {
            bail!("tool archive extraction limit exceeded");
        }
        Ok(())
    }
}
#[cfg(unix)]
fn apply_mode(dest: &Path, path: &Path, key: &str, package: &Package) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let mode = if path == Path::new(&package.entry) && key != "cloudflare_types" {
        0o755
    } else {
        0o644
    };
    Ok(fs::set_permissions(dest, fs::Permissions::from_mode(mode))?)
}
#[cfg(not(unix))]
fn apply_mode(_dest: &Path, _path: &Path, _key: &str, _package: &Package) -> Result<()> {
    Ok(())
}
fn write_entry(
    entry: &mut impl Read,
    dest: &Path,
    path: &Path,
    key: &str,
    package: &Package,
) -> Result<()> {
    fs::create_dir_all(dest.parent().context("archive parent")?)?;
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(dest)?;
    std::io::copy(entry, &mut file)?;
    file.flush()?;
    apply_mode(dest, path, key, package)
}
/// 検証済みの `package/` 以下の通常ファイルだけを `stage` へ展開する。
fn extract_archive(bytes: &[u8], stage: &Path, key: &str, package: &Package) -> Result<()> {
    let mut archive = tar::Archive::new(GzDecoder::new(bytes));
    let mut budget = ExtractionBudget::default();
    for entry in archive.entries()? {
        let mut entry = entry?;
        let path = entry.path()?.into_owned();
        check_entry_path(&path)?;
        let kind = entry.header().entry_type();
        check_entry_kind(kind)?;
        if kind.is_dir() {
            continue;
        }
        budget.charge(entry.size())?;
        write_entry(&mut entry, &stage.join(&path), &path, key, package)?;
    }
    Ok(())
}
fn install(
    client: &reqwest::blocking::Client,
    root: &Path,
    target: &str,
    key: &str,
    package: &Package,
) -> Result<PathBuf> {
    let dir = root.join(target).join(format!("{key}-{}", package.version));
    if dir.exists() {
        return verify(&dir, target, package, key);
    }
    let url = trusted_url(&package.url)?;
    let mut response = client.get(url).send()?.error_for_status()?;
    if response.content_length().is_some_and(|n| n > MAX_ARCHIVE) {
        bail!("tool archive too large");
    }
    let mut bytes = Vec::new();
    Read::by_ref(&mut response)
        .take(MAX_ARCHIVE + 1)
        .read_to_end(&mut bytes)?;
    check_archive_integrity(&bytes, package, key)?;
    let parent = dir.parent().context("cache parent")?;
    fs::create_dir_all(parent)?;
    let stage = parent.join(format!(".{key}-{}", uuid::Uuid::new_v4()));
    fs::create_dir(&stage)?;
    extract_archive(&bytes, &stage, key, package)?;
    let mut files = BTreeMap::new();
    inventory(&stage, &stage, &mut files)?;
    let receipt = Receipt {
        target: target.into(),
        package: serde_json::from_value(serde_json::to_value(package)?)?,
        files,
    };
    fs::write(stage.join("archive.tgz"), &bytes)?;
    fs::write(
        stage.join("receipt.json"),
        serde_json::to_vec_pretty(&receipt)?,
    )?;
    verify(&stage, target, package, key)?;
    match fs::rename(&stage, &dir) {
        Ok(()) => (),
        Err(e) if dir.exists() => {
            let _ = e;
        }
        Err(e) => return Err(e.into()),
    }
    verify(&dir, target, package, key)
}
pub fn prepare(root: &Path) -> Result<Toolchain> {
    safe_root(root)?;
    fs::create_dir_all(root)?;
    let manifest: Manifest = serde_json::from_str(include_str!("../toolchain.json"))?;
    if manifest.schema != 1 {
        bail!("unsupported toolchain manifest schema");
    }
    let target = host()?;
    let packages = manifest
        .targets
        .get(target)
        .context("missing host toolchain")?;
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(180))
        .redirect(reqwest::redirect::Policy::none())
        .build()?;
    let mut paths = BTreeMap::new();
    for (key, package) in packages {
        eprintln!("Verifying {key} {} ({target})", package.version);
        paths.insert(key.as_str(), install(&client, root, target, key, package)?);
    }
    Ok(Toolchain {
        esbuild: paths.remove("esbuild").context("esbuild")?,
        tsc: paths.remove("tsc").context("tsc")?,
        workerd: paths.remove("workerd").context("workerd")?,
        cloudflare_types: paths
            .remove("cloudflare_types")
            .context("Cloudflare types")?,
    })
}
pub fn check_types(tools: &Toolchain, repo: &Path, work: &Path) -> Result<()> {
    safe_root(work)?;
    fs::create_dir_all(work)?;
    let mut config: serde_json::Value =
        serde_json::from_slice(&fs::read(repo.join("server/tsconfig.json"))?)?;
    config["compilerOptions"]["types"] = serde_json::json!([tools.cloudflare_types]);
    config["compilerOptions"]["noEmit"] = true.into();
    config["include"] = serde_json::json!([repo.join("server/src/**/*.ts")]);
    let path = work.join("tsconfig.json");
    fs::write(&path, serde_json::to_vec_pretty(&config)?)?;
    let status = Command::new(&tools.tsc)
        .arg("--project")
        .arg(path)
        .status()?;
    if !status.success() {
        bail!("Worker TypeScript validation failed");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::{Compression, write::GzEncoder};

    fn scratch() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("remnifold-tools-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        dir.canonicalize().unwrap()
    }
    fn package(version: &str, integrity: &str) -> Package {
        Package {
            version: version.into(),
            url: "https://registry.npmjs.org/x/-/x.tgz".into(),
            integrity: integrity.into(),
            entry: "package/index.d.ts".into(),
        }
    }
    /// `(パス, 内容)` の通常ファイルだけを持つ tgz を作る。
    fn tgz(files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut tar = tar::Builder::new(GzEncoder::new(Vec::new(), Compression::default()));
        for (name, bytes) in files {
            let mut header = tar::Header::new_gnu();
            header.set_size(bytes.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            tar.append_data(&mut header, name, *bytes).unwrap();
        }
        tar.into_inner().unwrap().finish().unwrap()
    }
    fn pe(machine: [u8; 2]) -> Vec<u8> {
        let mut b = vec![0u8; 128];
        b[..2].copy_from_slice(b"MZ");
        b[60] = 64;
        b[64..68].copy_from_slice(b"PE\0\0");
        b[68..70].copy_from_slice(&machine);
        b
    }
    fn elf(machine: u8) -> Vec<u8> {
        let mut b = vec![0u8; 64];
        b[..6].copy_from_slice(&[0x7f, b'E', b'L', b'F', 2, 1]);
        b[18] = machine;
        b
    }
    fn mach(cpu: [u8; 4]) -> Vec<u8> {
        let mut b = vec![0xcf, 0xfa, 0xed, 0xfe];
        b.extend_from_slice(&cpu);
        b
    }
    const WINDOWS: &str = "x86_64-pc-windows-msvc";
    const LINUX_X64: &str = "x86_64-unknown-linux-gnu";
    const LINUX_ARM: &str = "aarch64-unknown-linux-gnu";
    const MAC_ARM: &str = "aarch64-apple-darwin";
    const MAC_X64: &str = "x86_64-apple-darwin";

    mod header_matches {
        use super::*;

        #[test]
        fn a_windows_x64_pe_file() {
            assert!(header_matches(&pe([0x64, 0x86]), WINDOWS).unwrap());
        }
        #[test]
        fn a_pe_file_for_another_machine() {
            assert!(!header_matches(&pe([0x64, 0xaa]), WINDOWS).unwrap());
        }
        #[test]
        fn a_pe_file_whose_offset_lies_past_the_data() {
            let mut b = pe([0x64, 0x86]);
            b[60] = 125;
            assert!(!header_matches(&b, WINDOWS).unwrap());
        }
        #[test]
        fn a_file_shorter_than_a_pe_header() {
            assert!(!header_matches(&pe([0x64, 0x86])[..63], WINDOWS).unwrap());
        }
        #[test]
        fn an_elf_file_for_each_linux_architecture() {
            assert!(header_matches(&elf(62), LINUX_X64).unwrap());
            assert!(!header_matches(&elf(62), LINUX_ARM).unwrap());
            assert!(header_matches(&elf(183), LINUX_ARM).unwrap());
            assert!(!header_matches(&elf(183), LINUX_X64).unwrap());
        }
        #[test]
        fn an_elf32_file_and_a_short_elf_file() {
            let mut b = elf(62);
            b[4] = 1;
            assert!(!header_matches(&b, LINUX_X64).unwrap());
            assert!(!header_matches(&elf(62)[..19], LINUX_X64).unwrap());
        }
        #[test]
        fn a_mach_o_file_for_each_macos_architecture() {
            assert!(header_matches(&mach([12, 0, 0, 1]), MAC_ARM).unwrap());
            assert!(!header_matches(&mach([12, 0, 0, 1]), MAC_X64).unwrap());
            assert!(header_matches(&mach([7, 0, 0, 1]), MAC_X64).unwrap());
            assert!(!header_matches(&mach([7, 0, 0, 1]), MAC_ARM).unwrap());
        }
        #[test]
        fn an_empty_file_for_every_platform() {
            for target in [WINDOWS, LINUX_X64, MAC_ARM] {
                assert!(!header_matches(&[], target).unwrap());
            }
        }
    }

    mod safe_root {
        use super::*;

        #[test]
        fn a_relative_path() {
            assert_eq!(
                safe_root(Path::new("cache")).unwrap_err().to_string(),
                "tool cache must be an absolute path"
            );
        }
        #[test]
        fn an_absolute_path_that_does_not_exist_yet() {
            safe_root(&scratch().join("not/created/yet")).unwrap();
        }
        #[test]
        fn a_path_below_a_linked_directory() {
            let root = scratch();
            let real = root.join("real");
            fs::create_dir(&real).unwrap();
            let link = root.join("link");
            crate::updater_e2e::directory_link(&real, &link).unwrap();
            let error = safe_root(&link.join("child")).unwrap_err().to_string();
            assert!(
                error.starts_with("linked cache ancestor:")
                    || error.starts_with("reparse cache ancestor:"),
                "{error}"
            );
        }
    }

    mod inventory {
        use super::*;

        #[test]
        fn nested_files_get_slash_keys_and_receipt_and_archive_are_skipped() {
            let root = scratch();
            fs::create_dir_all(root.join("package/lib")).unwrap();
            fs::write(root.join("package/lib/a.js"), b"a").unwrap();
            fs::write(root.join("receipt.json"), b"{}").unwrap();
            fs::write(root.join("archive.tgz"), b"x").unwrap();
            let mut files = BTreeMap::new();
            inventory(&root, &root, &mut files).unwrap();
            assert_eq!(
                files,
                BTreeMap::from([(
                    "package/lib/a.js".to_string(),
                    digest_reader(&b"a"[..]).unwrap()
                )])
            );
        }
        #[test]
        fn a_linked_directory_is_rejected() {
            let root = scratch();
            let real = root.join("real");
            fs::create_dir(&real).unwrap();
            let cache = root.join("cache");
            fs::create_dir(&cache).unwrap();
            crate::updater_e2e::directory_link(&real, &cache.join("alias")).unwrap();
            assert!(inventory(&cache, &cache, &mut BTreeMap::new()).is_err());
        }
    }

    mod digest_reader {
        use super::*;

        #[test]
        fn the_known_sha512_of_abc() {
            assert_eq!(
                digest_reader(&b"abc"[..]).unwrap(),
                "sha512-3a81oZNherrMQXNJriBBMRLm+k6JqX6iCp7u5ktV05ohkpkqJ0/BqDa6PCOj/uu9RU1EI2Q86A4qmslPpUyknw=="
            );
        }
    }

    mod trusted_url {
        use super::*;

        #[test]
        fn the_npm_registry_over_https() {
            assert!(trusted_url("https://registry.npmjs.org/a/-/a-1.tgz").is_ok());
        }
        #[test]
        fn plain_http_another_host_and_a_lookalike_host() {
            for url in [
                "http://registry.npmjs.org/a.tgz",
                "https://example.com/a.tgz",
                "https://registry.npmjs.org.evil.example/a.tgz",
                "https://registry.npmjs.org@evil.example/a.tgz",
            ] {
                assert_eq!(
                    trusted_url(url).unwrap_err().to_string(),
                    "untrusted tool archive URL",
                    "{url}"
                );
            }
        }
    }

    mod check_archive_integrity {
        use super::*;

        #[test]
        fn matching_bytes() {
            let integrity = digest_reader(&b"abc"[..]).unwrap();
            check_archive_integrity(b"abc", &package("1.0.0", &integrity), "tsc").unwrap();
        }
        #[test]
        fn different_bytes() {
            let integrity = digest_reader(&b"abc"[..]).unwrap();
            let error =
                check_archive_integrity(b"abd", &package("1.0.0", &integrity), "tsc").unwrap_err();
            assert_eq!(error.to_string(), "tool archive integrity mismatch: tsc");
        }
    }

    mod expected_version {
        use super::*;

        #[test]
        fn workerd_uses_the_dated_form() {
            assert_eq!(
                expected_version("workerd", &package("1.20260102.3", "")),
                "2026-01-02"
            );
        }
        #[test]
        fn other_tools_use_the_package_version() {
            assert_eq!(expected_version("tsc", &package("5.9.3", "")), "5.9.3");
        }
    }

    mod extraction_budget {
        use super::*;

        #[test]
        fn the_20001st_file_exceeds_the_count_limit() {
            let mut budget = ExtractionBudget::default();
            for _ in 0..20000 {
                budget.charge(1).unwrap();
            }
            assert_eq!(
                budget.charge(1).unwrap_err().to_string(),
                "tool archive extraction limit exceeded"
            );
        }
        #[test]
        fn a_file_larger_than_the_archive_limit() {
            let mut budget = ExtractionBudget::default();
            budget.charge(MAX_ARCHIVE).unwrap();
            assert!(budget.charge(MAX_ARCHIVE + 1).is_err());
        }
        #[test]
        fn a_total_past_the_unpacked_limit() {
            let mut budget = ExtractionBudget {
                count: 0,
                total: MAX_UNPACKED,
            };
            assert_eq!(
                budget.charge(1).unwrap_err().to_string(),
                "tool archive extraction limit exceeded"
            );
        }
        #[test]
        fn a_total_that_overflows() {
            let mut budget = ExtractionBudget {
                count: 0,
                total: u64::MAX,
            };
            assert_eq!(
                budget.charge(1).unwrap_err().to_string(),
                "archive size overflow"
            );
        }
    }

    mod extract_archive {
        use super::*;

        #[test]
        fn package_files_are_written_below_the_stage() {
            let stage = scratch();
            let bytes = tgz(&[("package/lib/a.js", b"a"), ("package/index.d.ts", b"t")]);
            extract_archive(&bytes, &stage, "tsc", &package("1.0.0", "")).unwrap();
            assert_eq!(fs::read(stage.join("package/lib/a.js")).unwrap(), b"a");
            assert_eq!(fs::read(stage.join("package/index.d.ts")).unwrap(), b"t");
        }
        #[test]
        fn a_file_outside_the_package_directory() {
            let stage = scratch();
            let bytes = tgz(&[("other/a.js", b"a")]);
            let error = extract_archive(&bytes, &stage, "tsc", &package("1.0.0", "")).unwrap_err();
            assert_eq!(error.to_string(), "unsafe tool archive path");
        }
        #[test]
        fn a_name_with_a_colon() {
            let stage = scratch();
            let bytes = tgz(&[("package/a:b", b"a")]);
            assert!(extract_archive(&bytes, &stage, "tsc", &package("1.0.0", "")).is_err());
        }
        #[test]
        fn a_symlink_entry() {
            let stage = scratch();
            let mut tar = tar::Builder::new(GzEncoder::new(Vec::new(), Compression::default()));
            let mut header = tar::Header::new_gnu();
            header.set_entry_type(tar::EntryType::Symlink);
            header.set_size(0);
            header.set_cksum();
            tar.append_link(&mut header, "package/link", "../outside")
                .unwrap();
            let bytes = tar.into_inner().unwrap().finish().unwrap();
            let error = extract_archive(&bytes, &stage, "tsc", &package("1.0.0", "")).unwrap_err();
            assert_eq!(
                error.to_string(),
                "tool archive contains links or special files"
            );
        }
        #[test]
        fn a_file_that_already_exists_is_not_overwritten() {
            let stage = scratch();
            fs::create_dir_all(stage.join("package")).unwrap();
            fs::write(stage.join("package/a.js"), b"old").unwrap();
            let bytes = tgz(&[("package/a.js", b"new")]);
            assert!(extract_archive(&bytes, &stage, "tsc", &package("1.0.0", "")).is_err());
            assert_eq!(fs::read(stage.join("package/a.js")).unwrap(), b"old");
        }
    }

    mod verify {
        use super::*;

        /// Cloudflare 型宣言（実行ファイルを起動しない種類）の、正しい検証済みキャッシュを作る。
        fn cache(declarations: &[u8]) -> (PathBuf, Package) {
            let dir = scratch();
            let archive = tgz(&[("package/index.d.ts", declarations)]);
            fs::create_dir_all(dir.join("package")).unwrap();
            fs::write(dir.join("package/index.d.ts"), declarations).unwrap();
            fs::write(dir.join("archive.tgz"), &archive).unwrap();
            let package = package("1.0.0", &digest_reader(archive.as_slice()).unwrap());
            let receipt = Receipt {
                target: LINUX_X64.into(),
                package: Package {
                    version: package.version.clone(),
                    url: package.url.clone(),
                    integrity: package.integrity.clone(),
                    entry: package.entry.clone(),
                },
                files: BTreeMap::from([(
                    "package/index.d.ts".to_string(),
                    digest_reader(declarations).unwrap(),
                )]),
            };
            fs::write(
                dir.join("receipt.json"),
                serde_json::to_vec(&receipt).unwrap(),
            )
            .unwrap();
            (dir, package)
        }
        fn error_of(dir: &Path, package: &Package) -> String {
            verify(dir, LINUX_X64, package, "cloudflare_types")
                .unwrap_err()
                .to_string()
        }

        #[test]
        fn an_untouched_cache_returns_its_entry() {
            let (dir, package) = cache(b"declare const x: 1;");
            let entry = verify(&dir, LINUX_X64, &package, "cloudflare_types").unwrap();
            assert_eq!(entry, dir.join("package/index.d.ts"));
        }
        #[test]
        fn a_receipt_for_another_target() {
            let (dir, package) = cache(b"declare const x: 1;");
            let error = verify(&dir, WINDOWS, &package, "cloudflare_types")
                .unwrap_err()
                .to_string();
            assert_eq!(error, "tool cache receipt mismatch");
        }
        #[test]
        fn a_receipt_for_another_package_version() {
            let (dir, mut package) = cache(b"declare const x: 1;");
            package.version = "2.0.0".into();
            assert_eq!(error_of(&dir, &package), "tool cache receipt mismatch");
        }
        #[test]
        fn a_modified_archive() {
            let (dir, package) = cache(b"declare const x: 1;");
            fs::write(dir.join("archive.tgz"), b"tampered").unwrap();
            assert_eq!(
                error_of(&dir, &package),
                "cached tool archive integrity mismatch"
            );
        }
        #[test]
        fn a_modified_extracted_file() {
            let (dir, package) = cache(b"declare const x: 1;");
            fs::write(dir.join("package/index.d.ts"), b"declare const x: 2;").unwrap();
            assert!(error_of(&dir, &package).starts_with("tool cache was modified:"));
        }
        #[test]
        fn an_extra_file_in_the_cache() {
            let (dir, package) = cache(b"declare const x: 1;");
            fs::write(dir.join("package/extra.js"), b"x").unwrap();
            assert!(error_of(&dir, &package).starts_with("tool cache was modified:"));
        }
        #[test]
        fn an_empty_declarations_file() {
            let (dir, package) = cache(b"");
            assert_eq!(error_of(&dir, &package), "empty Cloudflare declarations");
        }
    }
}
