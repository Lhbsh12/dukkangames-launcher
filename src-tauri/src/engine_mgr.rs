//! Engine lifecycle manager for the sole supported runner: `DukkanGamesEngine.exe`.
//!
//! Handles discovery, stamp verification, `engine-meta.json` parsing, and Ed25519-verified
//! update manifest resolution with GitHub release fallback on `Lhbsh12/dukkangames-launcher`.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use reqwest::blocking::Client;
use ring::signature::{ED25519, UnparsedPublicKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::updater::UPDATE_PUBLIC_KEY;

pub const ENGINE_EXE_NAME: &str = "DukkanGamesEngine.exe";
pub const ENGINE_META_FILE: &str = "engine-meta.json";
pub const ENGINE_LATEST_URL: &str = "https://cdn.dukkangames.com/engine/latest.json";
pub const ENGINE_LATEST_SIG_URL: &str = "https://cdn.dukkangames.com/engine/latest.json.sig";
pub const ENGINE_FALLBACK_REPO: &str = "Lhbsh12/dukkangames-launcher";
pub const ENGINE_FALLBACK_TAG: &str = "engine-v1.0.3";
pub const ENGINE_FALLBACK_LATEST_URL: &str =
    "https://github.com/Lhbsh12/dukkangames-launcher/releases/download/engine-v1.0.3/latest.json";
pub const ENGINE_FALLBACK_SIG_URL: &str =
    "https://github.com/Lhbsh12/dukkangames-launcher/releases/download/engine-v1.0.3/latest.json.sig";

/// Hex-encoded Ed25519 public key matching `crate::updater::UPDATE_PUBLIC_KEY`.
pub const ENGINE_UPDATE_PUBLIC_KEY_HEX: &str =
    "3299826fc1020be2880e1586b6224a98c387cfb631d30af138972f2e981fe078";

pub const STOCK_V070_SHA256: &str =
    "F59BCDF34CE4E25EE22C88905C5148A810E1DA0C9D909432B2DE1882B86E8B51";
const MAX_RELEASE_ZIP_BYTES: u64 = 256 * 1024 * 1024;
const DEFAULT_ENGINE_ZIP_NAME: &str = "dukkangames-engine-win64.zip";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EngineMeta {
    pub version: String,
    #[serde(default)]
    pub build_id: String,
    #[serde(default)]
    pub shader_abi: String,
    #[serde(default)]
    pub arch: String,
    #[serde(default)]
    pub cache_dir: String,
    #[serde(default)]
    pub sha256: String,
    #[serde(default)]
    pub zip: String,
    #[serde(default)]
    pub zip_sha256: String,
    #[serde(default)]
    pub zip_url: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EngineStampStatus {
    pub engine_path: PathBuf,
    pub exists: bool,
    pub build_id: Option<String>,
    pub sha256: Option<String>,
    pub sha256_matches: Option<bool>,
}

/// Parses `engine-meta.json` content into a strongly typed [`EngineMeta`].
pub fn parse_engine_meta(raw: &str) -> Result<EngineMeta> {
    let meta: EngineMeta = serde_json::from_str(raw).context("Parsing engine-meta.json")?;
    ensure!(
        !meta.version.trim().is_empty(),
        "engine-meta.json is missing required field 'version'"
    );
    Ok(meta)
}

/// Returns the primary CDN URLs followed by the GitHub fallback URLs on
/// `Lhbsh12/dukkangames-launcher` tag `engine-v1.0.3`.
pub fn engine_fallback_urls() -> Vec<(&'static str, &'static str)> {
    vec![
        (ENGINE_LATEST_URL, ENGINE_LATEST_SIG_URL),
        (ENGINE_FALLBACK_LATEST_URL, ENGINE_FALLBACK_SIG_URL),
    ]
}

/// Finds an installed `DukkanGamesEngine.exe` relative to `search_roots`.
pub fn find_installed_engine(search_roots: &[&Path]) -> Option<PathBuf> {
    for root in search_roots {
        let direct = root.join(ENGINE_EXE_NAME);
        if direct.is_file() {
            return Some(direct);
        }
        let nested = root.join("engine").join(ENGINE_EXE_NAME);
        if nested.is_file() {
            return Some(nested);
        }
        let bin = root.join("bin").join(ENGINE_EXE_NAME);
        if bin.is_file() {
            return Some(bin);
        }
    }
    None
}

/// Verifies `DukkanGamesEngine.exe` existence, embedded build stamp, and optional SHA-256 hash.
pub fn verify_engine_stamps(engine_path: &Path, expected_sha256: Option<&str>) -> EngineStampStatus {
    if !engine_path.is_file() {
        return EngineStampStatus {
            engine_path: engine_path.to_path_buf(),
            exists: false,
            build_id: None,
            sha256: None,
            sha256_matches: None,
        };
    }

    let build_id = crate::updater::installed_build_id(engine_path);
    let sha256 = sha256_file_hex(engine_path).ok();
    let sha256_matches = expected_sha256
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .zip(sha256.as_deref())
        .map(|(expected, actual)| expected.eq_ignore_ascii_case(actual));

    EngineStampStatus {
        engine_path: engine_path.to_path_buf(),
        exists: true,
        build_id,
        sha256,
        sha256_matches,
    }
}

/// Verifies raw manifest bytes against a hex-encoded Ed25519 signature using
/// `crate::updater::UPDATE_PUBLIC_KEY`.
pub fn verify_manifest_signature(payload: &[u8], sig_hex: &str) -> Result<()> {
    verify_manifest_signature_with_key(payload, sig_hex, UPDATE_PUBLIC_KEY)
}

fn verify_manifest_signature_with_key(
    payload: &[u8],
    sig_hex: &str,
    public_key: &[u8; 32],
) -> Result<()> {
    let sig_bytes = decode_hex(sig_hex).context("Decoding engine manifest signature")?;
    ensure!(
        sig_bytes.len() == 64,
        "Ed25519 signature must be 64 bytes (got {})",
        sig_bytes.len()
    );
    UnparsedPublicKey::new(&ED25519, public_key.as_slice())
        .verify(payload, &sig_bytes)
        .map_err(|_| anyhow::anyhow!("Engine manifest Ed25519 signature verification failed"))
}

/// Fetches and verifies `latest.json` + `latest.json.sig` from the CDN, falling back to
/// `Lhbsh12/dukkangames-launcher` tag `engine-v1.0.3`.
pub fn fetch_verified_engine_meta(client: &Client) -> Result<EngineMeta> {
    let mut errors: Vec<String> = Vec::new();
    for (manifest_url, sig_url) in engine_fallback_urls() {
        let attempt = (|| -> Result<EngineMeta> {
            let payload = client
                .get(manifest_url)
                .send()
                .with_context(|| format!("Fetching {manifest_url}"))?
                .error_for_status()
                .with_context(|| format!("HTTP error fetching {manifest_url}"))?
                .bytes()
                .with_context(|| format!("Reading body from {manifest_url}"))?;
            let sig_text = client
                .get(sig_url)
                .send()
                .with_context(|| format!("Fetching {sig_url}"))?
                .error_for_status()
                .with_context(|| format!("HTTP error fetching {sig_url}"))?
                .text()
                .with_context(|| format!("Reading signature from {sig_url}"))?;
            verify_manifest_signature(&payload, sig_text.trim())?;
            let raw = std::str::from_utf8(&payload).context("Engine manifest must be valid UTF-8")?;
            parse_engine_meta(raw)
        })();
        match attempt {
            Ok(meta) => return Ok(meta),
            Err(err) => errors.push(format!("{manifest_url}: {err:#}")),
        }
    }
    if errors.is_empty() {
        anyhow::bail!("No engine update sources configured");
    }
    anyhow::bail!("All engine update sources failed: {}", errors.join(" | "))
}

fn file_contains_shader_abi_stamp(path: &Path) -> bool {
    const PREFIX: &[u8] = b"DUKKAN-SHADER-ABI:";
    use std::io::Read;
    let Ok(mut file) = fs::File::open(path) else {
        return false;
    };
    let mut carry: Vec<u8> = Vec::new();
    let mut buf = vec![0u8; 256 * 1024];
    let window_need = PREFIX.len() + 64 + 1;
    loop {
        let Ok(n) = file.read(&mut buf) else {
            return false;
        };
        if n == 0 {
            return false;
        }
        carry.extend_from_slice(&buf[..n]);
        let mut idx = 0usize;
        while let Some(pos) = carry[idx..]
            .windows(PREFIX.len())
            .position(|w| w == PREFIX)
        {
            let abs = idx + pos + PREFIX.len();
            if let Some(tail) = carry.get(abs..abs + 65) {
                if tail[..64].iter().all(u8::is_ascii_hexdigit) && tail[64] == b';' {
                    return true;
                }
            }
            idx += pos + 1;
        }
        if carry.len() > window_need {
            let drain = carry.len() - window_need;
            carry.drain(..drain);
        }
    }
}

/// Returns `true` when `path` is a v3-compatible `DukkanGamesEngine.exe`:
/// contains a `DUKKAN-SHADER-ABI:<64-hex>;` stamp, matches stock v0.7.0 SHA-256,
/// or has an adjacent `engine-meta.json` declaring `cache_dir == "cache-v08"` with matching SHA-256.
pub fn is_v3_compatible_engine(path: &Path) -> bool {
    if !path.is_file() {
        return false;
    }
    if file_contains_shader_abi_stamp(path) {
        return true;
    }
    let actual_sha = match sha256_file_hex(path) {
        Ok(s) => s,
        Err(_) => return false,
    };
    if actual_sha.eq_ignore_ascii_case(STOCK_V070_SHA256) {
        return true;
    }
    if let Some(parent) = path.parent() {
        let meta_path = parent.join(ENGINE_META_FILE);
        if let Ok(raw) = fs::read_to_string(meta_path) {
            if let Ok(meta) = parse_engine_meta(&raw) {
                if meta.cache_dir.trim().eq_ignore_ascii_case("cache-v08")
                    && !meta.sha256.trim().is_empty()
                    && meta.sha256.trim().eq_ignore_ascii_case(&actual_sha)
                {
                    return true;
                }
            }
        }
    }
    false
}

fn validate_safe_zip_name(raw: &str) -> Result<String> {
    let name = if raw.trim().is_empty() {
        DEFAULT_ENGINE_ZIP_NAME
    } else {
        raw.trim()
    };
    ensure!(
        !name.contains('/')
            && !name.contains('\\')
            && !name.contains("..")
            && !name.contains(':')
            && name.to_ascii_lowercase().ends_with(".zip"),
        "Unsafe engine archive name: {name}"
    );
    Ok(name.to_owned())
}

fn validate_engine_zip_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let parsed = reqwest::Url::parse(trimmed).ok()?;
    if parsed.scheme() != "https" || !parsed.username().is_empty() || parsed.password().is_some() {
        return None;
    }
    let host = parsed.host_str()?.to_ascii_lowercase();
    if matches!(host.as_str(), "cdn.dukkangames.com" | "github.com") {
        Some(trimmed.to_owned())
    } else {
        None
    }
}

fn copy_dir_non_protected(src: &Path, dst: &Path) -> Result<()> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let sp = entry.path();
        if crate::storage::is_reparse_point(&sp) {
            continue;
        }
        let dp = dst.join(entry.file_name());
        if sp.is_dir() {
            copy_dir_non_protected(&sp, &dp)?;
        } else if sp.is_file() {
            if let Some(parent) = dp.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::copy(&sp, &dp)?;
        }
    }
    Ok(())
}

fn swap_dir_atomic(staged: &Path, dest: &Path) -> Result<()> {
    if !staged.is_dir() {
        return Ok(());
    }
    let mut old_os = dest.as_os_str().to_os_string();
    old_os.push(".old");
    let old = PathBuf::from(old_os);
    if old.exists() {
        let _ = fs::remove_dir_all(&old);
    }
    if dest.exists() {
        fs::rename(dest, &old)?;
    }
    if let Err(err) = fs::rename(staged, dest) {
        if old.exists() {
            let _ = fs::rename(&old, dest);
        }
        return Err(err.into());
    }
    if old.exists() {
        let _ = fs::remove_dir_all(&old);
    }
    Ok(())
}

fn extract_engine_zip_to_stage(zip_path: &Path, stage_dir: &Path) -> Result<()> {
    use std::io::Read as _;
    let file = fs::File::open(zip_path)?;
    let mut archive = zip::ZipArchive::new(file).context("Opening engine archive")?;
    let mut total_extracted = 0u64;
    for i in 0..archive.len() {
        let entry = archive.by_index(i)?;
        if entry.unix_mode().is_some_and(|m| (m & 0o170000) == 0o120000) {
            continue;
        }
        let enclosed = entry
            .enclosed_name()
            .ok_or_else(|| anyhow::anyhow!("Unsafe path in engine archive: {}", entry.name()))?;
        if enclosed.components().any(|c| match c {
            std::path::Component::Normal(p) => {
                let s = p.to_string_lossy();
                s.contains(':')
                    || s.ends_with([' ', '.'])
                    || crate::updater::is_windows_dos_device_name(&s)
            }
            _ => false,
        }) {
            continue;
        }
        if crate::installer::is_protected_user_path(&enclosed) {
            continue;
        }
        if crate::updater::exceeds_zip_bomb_ratio(entry.compressed_size(), entry.size()) {
            anyhow::bail!("Engine archive entry exceeds safe compression ratio: {}", entry.name());
        }
        let out_path = stage_dir.join(&enclosed);
        if entry.is_dir() {
            fs::create_dir_all(&out_path)?;
            continue;
        }
        let remaining = crate::updater::MAX_ARCHIVE_TOTAL_BYTES
            .checked_sub(total_extracted)
            .ok_or_else(|| anyhow::anyhow!("Engine archive exceeds extracted size limit"))?;
        if let Some(parent) = out_path.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut out_file = fs::File::create(&out_path)?;
        let mut bounded = entry.take(remaining.saturating_add(1));
        let written = std::io::copy(&mut bounded, &mut out_file)?;
        ensure!(written <= remaining, "Engine archive exceeds extracted size limit");
        total_extracted = total_extracted.saturating_add(written);
    }
    Ok(())
}

fn parse_semver(raw: &str) -> Option<(u64, u64, u64)> {
    let trimmed = raw.trim().trim_start_matches(['v', 'V']);
    let core = trimmed.split(['-', '+']).next()?;
    let mut parts = core.split('.');
    let major = parts.next()?.parse::<u64>().ok()?;
    let minor = parts.next()?.parse::<u64>().ok()?;
    let patch = parts.next()?.parse::<u64>().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch))
}

fn check_not_downgrade(dest_dir: &Path, remote_version: &str, allow_downgrade: bool) -> Result<()> {
    if allow_downgrade {
        return Ok(());
    }
    let Ok(raw) = fs::read_to_string(dest_dir.join(ENGINE_META_FILE)) else {
        return Ok(());
    };
    let Ok(local_meta) = parse_engine_meta(&raw) else {
        return Ok(());
    };
    if let (Some(remote), Some(local)) = (
        parse_semver(remote_version),
        parse_semver(&local_meta.version),
    ) {
        ensure!(
            remote >= local,
            "Refusing silent engine downgrade from installed {} to remote {}",
            local_meta.version.trim(),
            remote_version.trim()
        );
    }
    Ok(())
}

fn is_valid_sha256_hex(raw: &str) -> bool {
    let trimmed = raw.trim();
    trimmed.len() == 64 && trimmed.bytes().all(|b| b.is_ascii_hexdigit())
}

fn verify_zip_sha256(zip_path: &Path, expected_zip_sha256: &str) -> Result<()> {
    let expected = expected_zip_sha256.trim();
    ensure!(
        is_valid_sha256_hex(expected),
        "Engine manifest missing valid 64-hex zip_sha256"
    );
    let actual_zip = sha256_file_hex(zip_path)?;
    ensure!(
        actual_zip.eq_ignore_ascii_case(expected),
        "Engine archive SHA-256 mismatch (expected {expected}, got {actual_zip})"
    );
    Ok(())
}

struct InstallCleanupGuard {
    part_path: PathBuf,
    stage_dir: PathBuf,
}

impl Drop for InstallCleanupGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.stage_dir);
        let _ = fs::remove_file(&self.part_path);
    }
}

/// Downloads, Ed25519-verifies metadata, SHA-256-verifies both ZIP and
/// staged `DukkanGamesEngine.exe`, and atomically installs into `dest_dir`.
pub fn install_verified_engine<F: FnMut(&str, u64, Option<u64>, &str)>(
    client: &Client,
    dest_dir: &Path,
    on_progress: F,
) -> Result<(PathBuf, EngineMeta)> {
    install_verified_engine_with_options(client, dest_dir, false, on_progress)
}

/// Same as [`install_verified_engine`], with an explicit `allow_downgrade` override.
pub fn install_verified_engine_with_options<F: FnMut(&str, u64, Option<u64>, &str)>(
    client: &Client,
    dest_dir: &Path,
    allow_downgrade: bool,
    mut on_progress: F,
) -> Result<(PathBuf, EngineMeta)> {
    ensure!(
        !crate::storage::has_reparse_component(dest_dir),
        "Refusing to install engine into reparse-point path: {}",
        dest_dir.display()
    );
    fs::create_dir_all(dest_dir)?;
    on_progress("checking", 0, None, "Checking verified engine release…");
    let meta = fetch_verified_engine_meta(client)?;
    check_not_downgrade(dest_dir, &meta.version, allow_downgrade)?;
    ensure!(
        is_valid_sha256_hex(&meta.sha256),
        "Engine manifest missing valid 64-hex sha256"
    );
    ensure!(
        is_valid_sha256_hex(&meta.zip_sha256),
        "Engine manifest missing valid 64-hex zip_sha256"
    );
    let zip_name = validate_safe_zip_name(&meta.zip)?;
    let clean_ver = meta.version.trim().trim_start_matches(['v', 'V']);
    let mut urls = Vec::new();
    if let Some(explicit) = validate_engine_zip_url(&meta.zip_url) {
        urls.push(explicit);
    }
    let cdn_url = format!("https://cdn.dukkangames.com/engine/v{clean_ver}/{zip_name}");
    if !urls.contains(&cdn_url) {
        urls.push(cdn_url);
    }
    let gh_url = format!(
        "https://github.com/{ENGINE_FALLBACK_REPO}/releases/download/engine-v{clean_ver}/{zip_name}"
    );
    if !urls.contains(&gh_url) {
        urls.push(gh_url);
    }

    let part_path = dest_dir.join(".tmp-engine.zip.part");
    let stage_dir = dest_dir.join(format!(".tmp-engine-stage-{}", std::process::id()));
    let cleanup = InstallCleanupGuard {
        part_path: part_path.clone(),
        stage_dir: stage_dir.clone(),
    };

    let mut downloaded_ok = false;
    let mut last_err = None;
    for url in &urls {
        let attempt = (|| -> Result<()> {
            use std::io::{Read, Write};
            let mut resp = client
                .get(url)
                .send()
                .with_context(|| format!("Downloading {url}"))?
                .error_for_status()
                .with_context(|| format!("HTTP error downloading {url}"))?;
            let total = resp.content_length();
            if let Some(len) = total {
                ensure!(len <= MAX_RELEASE_ZIP_BYTES, "Engine archive exceeds 256 MiB limit");
            }
            let mut file = fs::File::create(&part_path)?;
            let mut buf = vec![0u8; 128 * 1024];
            let mut written = 0u64;
            let mut last_emit = std::time::Instant::now();
            on_progress("downloading", 0, total, "Downloading verified engine…");
            loop {
                let n = resp.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                written = written.saturating_add(n as u64);
                ensure!(
                    written <= MAX_RELEASE_ZIP_BYTES,
                    "Engine archive exceeded 256 MiB limit"
                );
                file.write_all(&buf[..n])?;
                if last_emit.elapsed() >= std::time::Duration::from_millis(120) {
                    on_progress("downloading", written, total, "Downloading verified engine…");
                    last_emit = std::time::Instant::now();
                }
            }
            file.flush()?;
            Ok(())
        })();
        match attempt {
            Ok(()) => {
                downloaded_ok = true;
                break;
            }
            Err(err) => {
                let _ = fs::remove_file(&part_path);
                last_err = Some(err);
            }
        }
    }
    if !downloaded_ok {
        return Err(last_err.unwrap_or_else(|| anyhow::anyhow!("Failed to download engine archive")));
    }

    on_progress("verifying", 0, None, "Verifying engine checksum…");
    verify_zip_sha256(&part_path, &meta.zip_sha256)?;

    let _ = fs::remove_dir_all(&stage_dir);
    fs::create_dir_all(&stage_dir)?;
    extract_engine_zip_to_stage(&part_path, &stage_dir)?;

    let staged_exe = stage_dir.join(ENGINE_EXE_NAME);
    ensure!(staged_exe.is_file(), "Engine archive missing {ENGINE_EXE_NAME}");
    let actual_exe_sha = sha256_file_hex(&staged_exe)?;
    ensure!(
        actual_exe_sha.eq_ignore_ascii_case(meta.sha256.trim()),
        "Staged {ENGINE_EXE_NAME} SHA-256 mismatch (expected {}, got {actual_exe_sha})",
        meta.sha256.trim()
    );

    on_progress("installing", 0, None, "Installing verified engine…");
    let dest_exe = dest_dir.join(ENGINE_EXE_NAME);
    let old_exe = dest_dir.join(format!("{ENGINE_EXE_NAME}.old"));
    let _ = fs::remove_file(&old_exe);
    if dest_exe.exists() {
        let _ = fs::rename(&dest_exe, &old_exe);
    }
    if let Err(err) = fs::rename(&staged_exe, &dest_exe) {
        if fs::copy(&staged_exe, &dest_exe).is_err() {
            if old_exe.exists() {
                let _ = fs::rename(&old_exe, &dest_exe);
            }
            return Err(err).context("Replacing DukkanGamesEngine.exe");
        }
    }
    let _ = fs::remove_file(&old_exe);

    for subdir in ["shader-replace", "presets", "licenses", "scripts"] {
        let src_sub = stage_dir.join(subdir);
        if src_sub.is_dir() {
            let dst_sub = dest_dir.join(subdir);
            if subdir == "shader-replace" {
                swap_dir_atomic(&src_sub, &dst_sub)?;
            } else {
                copy_dir_non_protected(&src_sub, &dst_sub)?;
            }
        }
    }
    for file_name in ["shader-manifest.json", "shader_tune_table.json"] {
        let sf = stage_dir.join(file_name);
        if sf.is_file() {
            let dst = dest_dir.join(file_name);
            fs::copy(&sf, &dst)
                .with_context(|| format!("Copying {file_name} to {}", dst.display()))?;
        }
    }

    let meta_bytes = serde_json::to_vec_pretty(&meta)?;
    crate::activation::atomic_write_bytes(&dest_dir.join(ENGINE_META_FILE), &meta_bytes)?;
    drop(cleanup);
    on_progress("ready", 1, Some(1), "Engine verified and ready.");
    Ok((dest_exe, meta))
}

fn sha256_file_hex(path: &Path) -> Result<String> {
    use std::io::Read;
    let mut file = fs::File::open(path).with_context(|| format!("Opening {}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file
            .read(&mut buf)
            .with_context(|| format!("Reading {}", path.display()))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let digest = hasher.finalize();
    let mut out = String::with_capacity(digest.len() * 2);
    for b in digest {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    Ok(out)
}

fn decode_hex(input: &str) -> Result<Vec<u8>> {
    let trimmed = input.trim();
    ensure!(
        trimmed.len() % 2 == 0,
        "Hex string must have an even number of characters"
    );
    let mut out = Vec::with_capacity(trimmed.len() / 2);
    for chunk in trimmed.as_bytes().chunks_exact(2) {
        let s = std::str::from_utf8(chunk).context("Invalid UTF-8 in hex string")?;
        out.push(u8::from_str_radix(s, 16).with_context(|| format!("Invalid hex byte '{s}'"))?);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ring::rand::SystemRandom;
    use ring::signature::{Ed25519KeyPair, KeyPair};

    #[test]
    fn parse_engine_meta_accepts_valid_json_and_rejects_empty_version() {
        let valid = r#"{
            "version": "1.0.0",
            "build_id": "7ad29128b712-20261215201426",
            "shader_abi": "lmb-v080-packfile-v4",
            "arch": "x86_64",
            "cache_dir": "cache-v08",
            "sha256": "deadbeef",
            "zip": "DukkanGamesEngine-1.0.0-win64.zip"
        }"#;
        let meta = parse_engine_meta(valid).unwrap();
        assert_eq!(meta.version, "1.0.0");
        assert_eq!(meta.build_id, "7ad29128b712-20261215201426");
        assert_eq!(meta.shader_abi, "lmb-v080-packfile-v4");
        assert_eq!(meta.arch, "x86_64");
        assert_eq!(meta.cache_dir, "cache-v08");
        assert_eq!(meta.sha256, "deadbeef");
        assert_eq!(meta.zip, "DukkanGamesEngine-1.0.0-win64.zip");

        assert!(parse_engine_meta(r#"{"version":"  "}"#).is_err());
    }

    #[test]
    fn engine_fallback_urls_use_launcher_repo_and_engine_v1_tag() {
        let urls = engine_fallback_urls();
        assert_eq!(urls.len(), 2);
        assert_eq!(urls[0].0, "https://cdn.dukkangames.com/engine/latest.json");
        assert_eq!(urls[0].1, "https://cdn.dukkangames.com/engine/latest.json.sig");
        assert!(urls[1].0.contains("Lhbsh12/dukkangames-launcher"));
        assert!(urls[1].0.contains("engine-v1.0.3"));
        assert!(!urls[1].0.contains("dukkangames-port"));
        assert!(urls[1].1.contains("Lhbsh12/dukkangames-launcher"));
        assert!(urls[1].1.contains("engine-v1.0.3"));
    }

    #[test]
    fn find_installed_engine_checks_direct_engine_and_bin() {
        let dir = tempfile::tempdir().unwrap();
        assert!(find_installed_engine(&[dir.path()]).is_none());

        let nested = dir.path().join("engine").join(ENGINE_EXE_NAME);
        fs::create_dir_all(nested.parent().unwrap()).unwrap();
        fs::write(&nested, b"MZ-engine").unwrap();
        assert_eq!(find_installed_engine(&[dir.path()]), Some(nested));

        let direct = dir.path().join(ENGINE_EXE_NAME);
        fs::write(&direct, b"MZ-direct").unwrap();
        assert_eq!(find_installed_engine(&[dir.path()]), Some(direct));
    }

    #[test]
    fn verify_engine_stamps_checks_build_id_and_sha256() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join(ENGINE_EXE_NAME);
        let payload = b"MZ\0pad\0DUKKAN-PORT-BUILD-ID:7ad29128b712-20261215201426;\0";
        fs::write(&exe, payload).unwrap();

        let status = verify_engine_stamps(&exe, None);
        assert!(status.exists);
        assert_eq!(status.build_id.as_deref(), Some("7ad29128b712-20261215201426"));
        assert!(status.sha256.is_some());
        assert_eq!(status.sha256_matches, None);

        let actual = status.sha256.clone().unwrap();
        assert_eq!(verify_engine_stamps(&exe, Some(&actual)).sha256_matches, Some(true));
        assert_eq!(verify_engine_stamps(&exe, Some("0000")).sha256_matches, Some(false));
    }

    #[test]
    fn verify_manifest_signature_roundtrips_with_ed25519() {
        let rng = SystemRandom::new();
        let pkcs8 = Ed25519KeyPair::generate_pkcs8(&rng).unwrap();
        let key = Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).unwrap();
        let pub_bytes: [u8; 32] = key.public_key().as_ref().try_into().unwrap();
        let payload = br#"{"version":"1.0.0"}"#;
        let sig = key.sign(payload);
        let mut sig_hex = String::with_capacity(sig.as_ref().len() * 2);
        for b in sig.as_ref() {
            use std::fmt::Write;
            let _ = write!(&mut sig_hex, "{b:02x}");
        }
        assert!(verify_manifest_signature_with_key(payload, &sig_hex, &pub_bytes).is_ok());
        assert!(verify_manifest_signature_with_key(b"{}", &sig_hex, &pub_bytes).is_err());
    }

    #[test]
    fn public_key_hex_matches_updater_constant() {
        let decoded = decode_hex(ENGINE_UPDATE_PUBLIC_KEY_HEX).unwrap();
        assert_eq!(decoded.as_slice(), UPDATE_PUBLIC_KEY.as_slice());
    }

    #[test]
    fn is_v3_compatible_engine_checks_abi_stamp_and_cache_v08_meta() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join(ENGINE_EXE_NAME);
        assert!(!is_v3_compatible_engine(&exe));

        fs::write(&exe, b"MZ-plain-legacy-binary").unwrap();
        assert!(!is_v3_compatible_engine(&exe));

        let mut stamped = b"MZ-header-".to_vec();
        stamped.extend_from_slice(b"DUKKAN-SHADER-ABI:");
        stamped.extend_from_slice(&b"a".repeat(64));
        stamped.push(b';');
        fs::write(&exe, &stamped).unwrap();
        assert!(is_v3_compatible_engine(&exe));

        let meta_dir = tempfile::tempdir().unwrap();
        let meta_exe = meta_dir.path().join(ENGINE_EXE_NAME);
        fs::write(&meta_exe, b"MZ-cache-v08-meta-test").unwrap();
        let hash = sha256_file_hex(&meta_exe).unwrap();
        let meta = format!(
            r#"{{"version":"1.0.0","build_id":"b1","sha256":"{hash}","size":22,"cache_dir":"cache-v08"}}"#
        );
        fs::write(meta_dir.path().join(ENGINE_META_FILE), meta).unwrap();
        assert!(is_v3_compatible_engine(&meta_exe));
    }

    #[test]
    fn semver_anti_downgrade_blocks_remote_older_than_local_unless_allowed() {
        assert_eq!(parse_semver("1.0.3"), Some((1, 0, 3)));
        assert_eq!(parse_semver("v2.10.4-rc1"), Some((2, 10, 4)));
        assert_eq!(parse_semver("V1.2.3+meta"), Some((1, 2, 3)));
        assert_eq!(parse_semver("1.2"), None);
        assert_eq!(parse_semver("1.2.3.4"), None);

        let dir = tempfile::tempdir().unwrap();
        assert!(check_not_downgrade(dir.path(), "1.0.0", false).is_ok());

        fs::write(dir.path().join(ENGINE_META_FILE), r#"{"version":"1.2.0"}"#).unwrap();
        assert!(check_not_downgrade(dir.path(), "1.1.9", false).is_err());
        assert!(check_not_downgrade(dir.path(), "1.1.9", true).is_ok());
        assert!(check_not_downgrade(dir.path(), "1.2.0", false).is_ok());
        assert!(check_not_downgrade(dir.path(), "1.2.1", false).is_ok());
    }

    #[test]
    fn verify_zip_sha256_requires_valid_64_hex_matching_file() {
        let dir = tempfile::tempdir().unwrap();
        let zip_path = dir.path().join("engine.zip");
        fs::write(&zip_path, b"PK\x03\x04test-archive-bytes").unwrap();
        let expected = sha256_file_hex(&zip_path).unwrap();

        assert!(verify_zip_sha256(&zip_path, "").is_err());
        assert!(verify_zip_sha256(&zip_path, "   ").is_err());
        assert!(verify_zip_sha256(&zip_path, "deadbeef").is_err());
        assert!(verify_zip_sha256(&zip_path, &"z".repeat(64)).is_err());
        assert!(verify_zip_sha256(&zip_path, &"0".repeat(64)).is_err());
        assert!(verify_zip_sha256(&zip_path, &expected).is_ok());
        assert!(verify_zip_sha256(&zip_path, &expected.to_ascii_uppercase()).is_ok());
    }

    #[test]
    fn sha256_file_hex_streams_across_multiple_64kib_chunks() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("multi-chunk.bin");
        let data: Vec<u8> = (0..(200 * 1024 + 137)).map(|i| (i % 251) as u8).collect();
        fs::write(&path, &data).unwrap();
        let expected = format!("{:x}", Sha256::digest(&data));
        assert_eq!(sha256_file_hex(&path).unwrap(), expected);
    }
}