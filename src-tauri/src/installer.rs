use std::{
    env,
    fs::{self, File, OpenOptions},
    io::{Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, anyhow, bail, ensure};
use futures_util::StreamExt;
use reqwest::Client;
use ring::signature::{ED25519, UnparsedPublicKey};
use semver::Version;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use zip::ZipArchive;

use crate::activation::atomic_write_bytes;

pub const DEFAULT_PORT_REPO: &str = "Lhbsh12/dukkangames-port";
pub const DEFAULT_SETUP_REPO: &str = "Lhbsh12/dukkangames-launcher";
pub const PORT_ASSET_NAME: &str = "dukkangames-port-win64.zip";
pub const SETUP_ASSET_NAME: &str = "DukkanGamesLauncher-Setup.exe";
pub const CHECKSUMS_NAME: &str = "SHA256SUMS.txt";
pub const CHECKSUMS_SIG_NAME: &str = "SHA256SUMS.txt.sig";
pub const MAX_CHECKSUMS_BYTES: usize = 1024 * 1024; // 1 MB
pub const MAX_SIGNATURE_BYTES: usize = 64 * 1024; // 64 KB
pub const MAX_SETUP_EXE_BYTES: u64 = 128 * 1024 * 1024; // 128 MB
pub const SETUP_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const SETUP_LATEST_DOWNLOAD_URL: &str =
    "https://cdn.dukkangames.com/downloads/DukkanGamesLauncher-Setup.exe";
pub const LAUNCHER_SELF_UPDATE_SUMS_URL: &str =
    "https://cdn.dukkangames.com/downloads/SHA256SUMS.txt";
pub const LAUNCHER_SELF_UPDATE_SIG_URL: &str =
    "https://cdn.dukkangames.com/downloads/SHA256SUMS.txt.sig";
pub const LAUNCHER_SELF_UPDATE_URL: &str =
    "https://cdn.dukkangames.com/downloads/DukkanGamesLauncher-Setup.exe";
pub const PORT_RELEASE_PUBLIC_KEY: &[u8; 32] = include_bytes!("../keys/dukkan-port-release.pub");
pub const GAME_ICON_BYTES: &[u8] = include_bytes!("../icons/game-icon.ico");

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct PortConfig {
    pub language: String,
    pub game_path: String,
    pub audio_muted: bool,
}

impl Default for PortConfig {
    fn default() -> Self {
        Self {
            language: "en".to_owned(),
            game_path: String::new(),
            audio_muted: false,
        }
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SetupSelfUpdateInfo {
    pub current_version: String,
    pub latest_version: String,
    pub update_available: bool,
    pub release_url: String,
    pub download_url: Option<String>,
    pub expected_sha256: Option<String>,
    pub verified_signature: bool,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InstallProgress {
    pub stage: String,
    pub bytes_downloaded: u64,
    pub total_bytes: u64,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PortInstallResult {
    pub version: String,
    pub install_dir: String,
    pub launcher_exe: String,
    pub zip_sha256: String,
    pub verified_ed25519: bool,
    pub shortcuts_created: Vec<String>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ClientUpdateStatus {
    pub current_version: String,
    pub min_required_version: String,
    pub update_required: bool,
}

#[derive(Debug, Deserialize)]
struct GitHubReleaseApi {
    tag_name: String,
    #[serde(default)]
    assets: Vec<GitHubAssetApi>,
}

#[derive(Debug, Deserialize)]
struct GitHubAssetApi {
    name: String,
    browser_download_url: String,
    #[serde(default)]
    size: u64,
}

pub fn default_port_install_dir() -> PathBuf {
    let base = env::var_os("LOCALAPPDATA")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(env::temp_dir);
    base.join("DukkanGames").join("Port")
}

pub fn default_port_config_path() -> PathBuf {
    if let Some(override_path) = env::var_os("DUKKAN_PORT_CONFIG")
        .filter(|v| !v.is_empty())
    {
        return PathBuf::from(override_path);
    }
    default_port_install_dir().join("config.json")
}

pub fn default_game_data_dir() -> PathBuf {
    let base = env::var_os("LOCALAPPDATA")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(env::temp_dir);
    base.join("DukkanGames").join("GameData")
}

pub fn normalize_port_language(raw: &str) -> String {
    if raw.trim().to_ascii_lowercase().starts_with("ar") {
        "ar".to_owned()
    } else {
        "en".to_owned()
    }
}

pub fn detect_installed_port(install_dir: &Path) -> Option<PathBuf> {
    for candidate in ["DukkanGamesPort.exe", "larp-launcher.exe", "DukkanPort.exe"] {
        let p = install_dir.join(candidate);
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

pub fn load_saved_port_config_primary(primary: &Path) -> Option<PortConfig> {
    let mut cfg = fs::read(primary)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<PortConfig>(&bytes).ok())?;
    cfg.language = normalize_port_language(&cfg.language);
    cfg.game_path = cfg.game_path.trim().to_owned();
    Some(cfg)
}

pub fn save_port_config_full(
    config_path: &Path,
    language: Option<&str>,
    game_path: Option<&str>,
    audio_muted: Option<bool>,
) -> Result<PortConfig> {
    let mut current = match fs::read(config_path) {
        Ok(bytes) => serde_json::from_slice::<PortConfig>(&bytes).unwrap_or_default(),
        Err(_) => PortConfig::default(),
    };
    if let Some(lang) = language {
        current.language = normalize_port_language(lang);
    } else {
        current.language = normalize_port_language(&current.language);
    }
    if let Some(path) = game_path {
        current.game_path = path.trim().to_owned();
    }
    if let Some(muted) = audio_muted {
        current.audio_muted = muted;
    }
    let mut encoded = serde_json::to_vec_pretty(&current)?;
    encoded.push(b'\n');
    atomic_write_bytes(config_path, &encoded)?;
    Ok(current)
}

pub fn save_port_config(
    config_path: &Path,
    language: Option<&str>,
    game_path: Option<&str>,
) -> Result<PortConfig> {
    save_port_config_full(config_path, language, game_path, None)
}

fn has_saved_game_data(data_dir: &Path) -> bool {
    if data_dir.as_os_str().is_empty() {
        return false;
    }
    let saves = data_dir.join("7952987A").join("saves");
    if !saves.is_dir() {
        return false;
    }
    let mut stack = vec![saves];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if ft.is_file() {
                return true;
            }
            if ft.is_dir() {
                stack.push(entry.path());
            }
        }
    }
    false
}

fn collect_zip_entries_recursive(root: &Path, dir: &Path, out: &mut Vec<(String, PathBuf)>) -> Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let ft = entry.file_type()?;
        if ft.is_dir() {
            collect_zip_entries_recursive(root, &path, out)?;
        } else if ft.is_file() {
            let rel = path
                .strip_prefix(root)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/");
            out.push((format!("saves/{rel}"), path));
        }
    }
    Ok(())
}

fn write_saves_zip(saves_dir: &Path, dest_zip: &Path) -> Result<usize> {
    let mut files = Vec::new();
    collect_zip_entries_recursive(saves_dir, saves_dir, &mut files)?;
    if files.is_empty() {
        return Ok(0);
    }
    files.sort_by(|a, b| a.0.cmp(&b.0));
    let parent = dest_zip
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;
    let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
    {
        let mut writer = zip::ZipWriter::new(&mut tmp);
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        for (name, src_path) in &files {
            writer.start_file(name, opts)?;
            let mut src = File::open(src_path)?;
            std::io::copy(&mut src, &mut writer)?;
        }
        writer.finish()?;
    }
    tmp.as_file().sync_all()?;
    tmp.persist(dest_zip)
        .map_err(|e| e.error)
        .with_context(|| format!("Saving pre-setup save backup {}", dest_zip.display()))?;
    Ok(files.len())
}

fn retain_recent_setup_save_backups(dir: &Path, keep: usize) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut backups: Vec<(u128, String, PathBuf)> = entries
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            if !(name.starts_with("pre-setup-update-") && name.ends_with(".zip")) {
                return None;
            }
            let meta = e.metadata().ok()?;
            if !meta.is_file() {
                return None;
            }
            let mtime = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_nanos());
            Some((mtime, name, e.path()))
        })
        .collect();
    if backups.len() <= keep {
        return;
    }
    backups.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
    for (_, _, old) in backups.into_iter().skip(keep) {
        let _ = fs::remove_file(old);
    }
}

pub fn backup_saves_before_setup_extract_with_mirror(
    candidate_data_dirs: &[PathBuf],
    mirror_root: Option<&Path>,
) -> Result<Vec<PathBuf>> {
    let mut seen: Vec<PathBuf> = Vec::new();
    let mut created: Vec<PathBuf> = Vec::new();
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    for raw in candidate_data_dirs {
        if raw.as_os_str().is_empty() || !has_saved_game_data(raw) {
            continue;
        }
        let canon = fs::canonicalize(raw).unwrap_or_else(|_| raw.clone());
        if seen.iter().any(|existing| existing == &canon) {
            continue;
        }
        seen.push(canon);

        let saves_dir = raw.join("7952987A").join("saves");
        let local_backup_dir = raw.join("7952987A").join("save-backups");
        let mut local_zip = local_backup_dir.join(format!("pre-setup-update-{stamp}.zip"));
        if local_zip.exists() {
            for n in 1u32..10_000 {
                let c = local_backup_dir.join(format!("pre-setup-update-{stamp}-{n}.zip"));
                if !c.exists() {
                    local_zip = c;
                    break;
                }
            }
        }
        if write_saves_zip(&saves_dir, &local_zip)? == 0 {
            continue;
        }
        retain_recent_setup_save_backups(&local_backup_dir, 5);
        created.push(local_zip.clone());

        if let Some(mirror_dir) = mirror_root {
            let mirror_canon = fs::canonicalize(mirror_dir).ok();
            let local_canon = fs::canonicalize(&local_backup_dir).ok();
            if mirror_canon.is_none() || mirror_canon != local_canon {
                fs::create_dir_all(mirror_dir)?;
                let mut mirror_zip = mirror_dir.join(format!("pre-setup-update-{stamp}.zip"));
                if mirror_zip.exists() {
                    for n in 1u32..10_000 {
                        let c = mirror_dir.join(format!("pre-setup-update-{stamp}-{n}.zip"));
                        if !c.exists() {
                            mirror_zip = c;
                            break;
                        }
                    }
                }
                let mut tmp = tempfile::NamedTempFile::new_in(mirror_dir)?;
                let mut src = File::open(&local_zip)?;
                std::io::copy(&mut src, &mut tmp)?;
                tmp.as_file().sync_all()?;
                tmp.persist(&mirror_zip)
                    .map_err(|e| e.error)
                    .with_context(|| format!("Writing setup mirror save backup {}", mirror_zip.display()))?;
                retain_recent_setup_save_backups(mirror_dir, 5);
                created.push(mirror_zip);
            }
        }
    }
    Ok(created)
}

fn read_configured_data_dir(install_dir: &Path) -> Option<PathBuf> {
    let raw = fs::read(install_dir.join("launcher-config.json")).ok()?;
    let stripped = raw.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&raw);
    let parsed: serde_json::Value = serde_json::from_slice(stripped).ok()?;
    let data_dir = parsed.get("paths")?.get("dataDir")?.as_str()?.trim();
    (!data_dir.is_empty()).then(|| PathBuf::from(data_dir))
}

pub fn write_port_portable_launcher_config(install_dir: &Path, game_path: Option<&str>) -> Result<()> {
    let Some(gpath) = game_path.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(());
    };
    let cfg_file = install_dir.join("launcher-config.json");
    let mut root: serde_json::Value = match fs::read(&cfg_file) {
        Ok(bytes) => {
            let trimmed = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes);
            match serde_json::from_slice(trimmed) {
                Ok(val) => val,
                Err(_) => {
                    let ts = SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .map_or(0, |d| d.as_millis());
                    let _ = fs::copy(&cfg_file, install_dir.join(format!("launcher-config.corrupt-{ts}.json")));
                    serde_json::json!({})
                }
            }
        }
        Err(_) => serde_json::json!({}),
    };
    let Some(obj) = root.as_object_mut() else {
        return Ok(());
    };
    let engine_exe = install_dir.join("DukkanGamesEngine.exe");
    let portable_data = install_dir.join("data");
    let game_data = Path::new(gpath).join("data");
    let chosen_data = if has_saved_game_data(&portable_data) || !has_saved_game_data(&game_data) {
        portable_data
    } else {
        game_data
    };
    let cache_dir = install_dir.join("cache-v08");
    let paths_val = obj
        .entry("paths")
        .or_insert_with(|| serde_json::json!({}));
    if let Some(paths_obj) = paths_val.as_object_mut() {
        paths_obj.insert("gameDir".to_owned(), serde_json::Value::String(gpath.to_owned()));
        if engine_exe.is_file() {
            paths_obj.insert(
                "larpExe".to_owned(),
                serde_json::Value::String(engine_exe.to_string_lossy().into_owned()),
            );
        }
        let needs_data_dir = paths_obj
            .get("dataDir")
            .and_then(|v| v.as_str())
            .is_none_or(|s| s.trim().is_empty());
        if needs_data_dir {
            paths_obj.insert(
                "dataDir".to_owned(),
                serde_json::Value::String(chosen_data.to_string_lossy().into_owned()),
            );
        }
        let needs_cache_dir = paths_obj
            .get("cacheDir")
            .and_then(|v| v.as_str())
            .is_none_or(|s| s.trim().is_empty());
        if needs_cache_dir {
            paths_obj.insert(
                "cacheDir".to_owned(),
                serde_json::Value::String(cache_dir.to_string_lossy().into_owned()),
            );
        }
    }
    obj.entry("simpleMode").or_insert(serde_json::Value::Bool(true));
    let mut encoded = serde_json::to_vec_pretty(&root)?;
    encoded.push(b'\n');
    atomic_write_bytes(&cfg_file, &encoded)?;
    Ok(())
}

pub fn parse_ed25519_signature(sig_bytes: &[u8]) -> Result<[u8; 64]> {
    if sig_bytes.len() == 64 {
        let mut raw = [0u8; 64];
        raw.copy_from_slice(sig_bytes);
        return Ok(raw);
    }
    let as_text = std::str::from_utf8(sig_bytes)
        .map_err(|_| anyhow!("Ed25519 signature file must be 64 raw bytes or 128 hex characters"))?
        .trim();
    let decoded = hex::decode(as_text).context("Decoding hex Ed25519 signature")?;
    ensure!(
        decoded.len() == 64,
        "Decoded Ed25519 signature length must be 64 bytes, got {}",
        decoded.len()
    );
    let mut out = [0u8; 64];
    out.copy_from_slice(&decoded);
    Ok(out)
}

pub fn verify_checksums_ed25519(
    checksums_bytes: &[u8],
    sig_bytes: &[u8],
    public_key: &[u8; 32],
) -> Result<()> {
    let sig = parse_ed25519_signature(sig_bytes)?;
    let verifier = UnparsedPublicKey::new(&ED25519, public_key);
    verifier
        .verify(checksums_bytes, &sig)
        .map_err(|_| anyhow!("SHA256SUMS.txt Ed25519 signature verification failed"))?;
    Ok(())
}

pub fn verify_checksums_header(checksums_text: &str, repo: &str, tag: &str) -> Result<()> {
    let first_line = checksums_text
        .lines()
        .next()
        .unwrap_or("")
        .trim_end_matches('\r');
    let header_ok = first_line
        .strip_prefix("# DukkanGames Port ")
        .or_else(|| first_line.strip_prefix("# DukkanGames Launcher "))
        .or_else(|| first_line.strip_prefix("# Dukkan Port "))
        .and_then(|rest| rest.rsplit_once(' '))
        .is_some_and(|(hdr_repo, hdr_tag)| hdr_repo.eq_ignore_ascii_case(repo) && hdr_tag == tag);
    ensure!(
        header_ok,
        "Release repository or tag does not match signed SHA256SUMS.txt header"
    );
    Ok(())
}

pub fn extract_checksum_for_asset(checksums_text: &str, filename: &str) -> Result<String> {
    for line in checksums_text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let mut parts = trimmed.split_whitespace();
        let Some(hash) = parts.next() else {
            continue;
        };
        let target = parts.next().unwrap_or("").trim_start_matches('*');
        let base = Path::new(target)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(target);
        if hash.len() == 64
            && hash.bytes().all(|b| b.is_ascii_hexdigit())
            && (target.eq_ignore_ascii_case(filename) || base.eq_ignore_ascii_case(filename))
        {
            return Ok(hash.to_ascii_lowercase());
        }
    }
    bail!("Checksum entry for {filename} not found in SHA256SUMS.txt")
}

pub fn check_min_client_version(current: &str, min_required: &str) -> Result<ClientUpdateStatus> {
    let clean_cur = current.trim().trim_start_matches(['v', 'V']);
    let clean_req = min_required.trim().trim_start_matches(['v', 'V']);
    let cur_ver = Version::parse(clean_cur)
        .with_context(|| format!("Invalid current setup version: {current}"))?;
    let req_ver = Version::parse(clean_req)
        .with_context(|| format!("Invalid manifest minClientVersion: {min_required}"))?;
    Ok(ClientUpdateStatus {
        current_version: cur_ver.to_string(),
        min_required_version: req_ver.to_string(),
        update_required: cur_ver < req_ver,
    })
}

/// Checks whether a Port release tag (such as `v0.2.2-dukkangames.1`) satisfies a minimum X.Y.Z version.
pub fn port_tag_meets_minimum(tag: &str, min_required: &str) -> Result<bool> {
    let base_ver = |raw: &str| -> Result<Version> {
        let stripped = raw
            .trim()
            .trim_start_matches(['v', 'V'])
            .split(['-', '+'])
            .next()
            .unwrap_or("");
        let parsed = Version::parse(stripped)
            .with_context(|| format!("Invalid port release version: {raw}"))?;
        Ok(Version::new(parsed.major, parsed.minor, parsed.patch))
    };
    Ok(base_ver(tag)? >= base_ver(min_required)?)
}

pub fn validate_asset_url(
    url_str: &str,
    repo: &str,
    tag: &str,
    asset_name: &str,
    allow_local_http: bool,
) -> Result<()> {
    let parsed = reqwest::Url::parse(url_str).with_context(|| format!("Invalid asset URL: {url_str}"))?;
    let host = parsed.host_str().unwrap_or("");
    let is_local = allow_local_http
        && parsed.scheme() == "http"
        && matches!(host, "127.0.0.1" | "localhost");
    if is_local {
        return Ok(());
    }
    ensure!(
        parsed.scheme() == "https",
        "Refusing insecure non-HTTPS release download URL: {url_str}"
    );
    ensure!(
        !repo.is_empty()
            && !tag.is_empty()
            && tag
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b".-+_".contains(&b)),
        "Invalid release repository or tag: {repo} {tag}"
    );
    let gh_pinned_ok = url_str
        .strip_prefix("https://github.com/")
        .and_then(|path| path.strip_suffix(&format!("/releases/download/{tag}/{asset_name}")))
        .is_some_and(|owner_project| owner_project.eq_ignore_ascii_case(repo));
    let cdn_pinned_ok = parsed.username().is_empty()
        && parsed.password().is_none()
        && parsed.query().is_none()
        && parsed.fragment().is_none()
        && host.eq_ignore_ascii_case("cdn.dukkangames.com")
        && (parsed.path() == format!("/downloads/{tag}/{asset_name}")
            || parsed.path() == format!("/downloads/{asset_name}"));
    ensure!(
        gh_pinned_ok || cdn_pinned_ok,
        "Refusing unpinned release asset URL for {asset_name}: {url_str}"
    );
    Ok(())
}

async fn download_resumable_file<F>(
    client: &Client,
    url: &str,
    part_path: &Path,
    expected_total: Option<u64>,
    max_bytes: Option<u64>,
    stage: &str,
    mut on_progress: F,
) -> Result<()>
where
    F: FnMut(InstallProgress),
{
    if let Some(parent) = part_path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut existing = fs::metadata(part_path).map(|m| m.len()).unwrap_or(0);
    if let Some(limit) = max_bytes {
        ensure!(
            existing <= limit,
            "Existing partial download exceeds size limit ({limit} bytes)"
        );
    }
    if let Some(total) = expected_total {
        if let Some(limit) = max_bytes {
            ensure!(total <= limit, "Download exceeds size limit ({limit} bytes)");
        }
        if existing == total && total > 0 {
            on_progress(InstallProgress {
                stage: stage.to_owned(),
                bytes_downloaded: existing,
                total_bytes: total,
            });
            return Ok(());
        }
        if existing > total {
            let _ = fs::remove_file(part_path);
            existing = 0;
        }
    }

    for attempt in 0..2 {
        let mut req = client
            .get(url)
            .header("User-Agent", format!("DukkanGamesLauncher/{SETUP_VERSION}"));
        if existing > 0 {
            req = req.header("Range", format!("bytes={existing}-"));
        }
        let resp = tokio::time::timeout(Duration::from_secs(30), req.send())
            .await
            .map_err(|_| anyhow!("Timed out connecting to {url}"))?
            .with_context(|| format!("Downloading {url}"))?;
        let status = resp.status();

        if status.as_u16() == 416 {
            let content_range_total = resp
                .headers()
                .get(reqwest::header::CONTENT_RANGE)
                .and_then(|v| v.to_str().ok())
                .and_then(|s| s.rsplit('/').next())
                .and_then(|n| n.trim().parse::<u64>().ok());
            if expected_total.is_some_and(|t| existing == t)
                || content_range_total.is_some_and(|t| existing == t && t > 0)
            {
                on_progress(InstallProgress {
                    stage: stage.to_owned(),
                    bytes_downloaded: existing,
                    total_bytes: existing,
                });
                return Ok(());
            }
            if attempt == 0 {
                let _ = fs::remove_file(part_path);
                existing = 0;
                continue;
            }
            bail!("HTTP 416 while downloading {url}");
        }

        let (mut file, mut written, known_total) = if status.as_u16() == 206 {
            let remaining = resp.content_length().unwrap_or(0);
            let total = expected_total.unwrap_or_else(|| existing.saturating_add(remaining));
            if let Some(limit) = max_bytes {
                ensure!(
                    total <= limit && existing.saturating_add(remaining) <= limit,
                    "Download exceeds size limit ({limit} bytes)"
                );
            }
            let mut f = OpenOptions::new().create(true).append(true).open(part_path)?;
            f.seek(SeekFrom::End(0))?;
            (f, existing, total)
        } else if status.is_success() {
            let cl = resp.content_length();
            if let Some(limit) = max_bytes {
                if let Some(c) = cl {
                    ensure!(c <= limit, "Download exceeds size limit ({limit} bytes)");
                }
            }
            let f = OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .open(part_path)?;
            let total = cl.or(expected_total).unwrap_or(0);
            (f, 0u64, total)
        } else {
            bail!("HTTP {} while downloading {}", status.as_u16(), url);
        };

        let mut stream = resp.bytes_stream();
        while let Some(chunk_res) = tokio::time::timeout(Duration::from_secs(30), stream.next())
            .await
            .map_err(|_| anyhow!("Download stalled while receiving {url}"))?
        {
            let chunk = chunk_res.context("Reading installer stream chunk")?;
            let next_written = written.saturating_add(chunk.len() as u64);
            if let Some(limit) = max_bytes {
                if next_written > limit {
                    drop(file);
                    let _ = fs::remove_file(part_path);
                    bail!("Download exceeded size limit ({limit} bytes)");
                }
            }
            file.write_all(&chunk)?;
            written = next_written;
            on_progress(InstallProgress {
                stage: stage.to_owned(),
                bytes_downloaded: written,
                total_bytes: known_total.max(written),
            });
        }
        file.flush()?;
        return Ok(());
    }
    unreachable!()
}

pub fn sha256_file_hex(path: &Path) -> Result<String> {
    let mut file = File::open(path).with_context(|| format!("Opening {}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex::encode(hasher.finalize()))
}

/// User data, save, config, cache, mod, or runtime paths that extracting a Port package
/// must never overwrite, replace, or delete.
pub fn is_protected_user_path(rel: &Path) -> bool {
    crate::updater::is_protected_user_path(rel)
}

pub fn safe_extract_zip(zip_path: &Path, dest_dir: &Path) -> Result<Vec<PathBuf>> {
    use std::io::Read as _;
    ensure!(
        !has_reparse_component_local(dest_dir),
        "Refusing to extract into reparse point or symlink path: {}",
        dest_dir.display()
    );
    fs::create_dir_all(dest_dir)?;
    let shader_replace_dest = dest_dir.join("shader-replace");
    if has_reparse_component_local(&shader_replace_dest) {
        bail!(
            "Refusing to replace reparse point shader-replace directory: {}",
            shader_replace_dest.display()
        );
    }
    let staged_shader_replace = dest_dir.join(format!(".tmp-shader-replace-{}", std::process::id()));
    let _ = fs::remove_dir_all(&staged_shader_replace);
    let mut saw_shader_replace_entry = false;

    let file = File::open(zip_path)?;
    let mut archive = ZipArchive::new(file).context("Opening ZIP archive")?;
    let mut extracted = Vec::with_capacity(archive.len());
    let mut total_extracted: u64 = 0;

    for i in 0..archive.len() {
        let entry = archive.by_index(i)?;
        if entry.unix_mode().is_some_and(|mode| (mode & 0o170000) == 0o120000) {
            continue;
        }
        let enclosed = entry
            .enclosed_name()
            .ok_or_else(|| anyhow!("ZIP archive contains unsafe traversal path: {}", entry.name()))?;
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
        if is_protected_user_path(&enclosed) {
            continue;
        }
        let declared_size = entry.size();
        let compressed_size = entry.compressed_size();
        if crate::updater::exceeds_zip_bomb_ratio(compressed_size, declared_size) {
            let _ = fs::remove_dir_all(&staged_shader_replace);
            bail!(
                "ZIP archive entry exceeds safe compression ratio: {}",
                entry.name()
            );
        }
        let is_shader_replace_entry = enclosed
            .components()
            .next()
            .and_then(|c| c.as_os_str().to_str())
            .is_some_and(|first| first.eq_ignore_ascii_case("shader-replace"));
        let out_path = if is_shader_replace_entry {
            saw_shader_replace_entry = true;
            let rel_after: PathBuf = enclosed.components().skip(1).collect();
            if rel_after.as_os_str().is_empty() {
                fs::create_dir_all(&staged_shader_replace)?;
                continue;
            }
            staged_shader_replace.join(rel_after)
        } else {
            dest_dir.join(&enclosed)
        };
        if has_reparse_component_local(&out_path) {
            let _ = fs::remove_dir_all(&staged_shader_replace);
            bail!(
                "Refusing to extract through reparse point or symlink: {}",
                out_path.display()
            );
        }
        if entry.is_dir() {
            fs::create_dir_all(&out_path)?;
            continue;
        }
        let remaining = match crate::updater::MAX_ARCHIVE_TOTAL_BYTES.checked_sub(total_extracted) {
            Some(r) => r,
            None => {
                let _ = fs::remove_dir_all(&staged_shader_replace);
                bail!("ZIP archive exceeds total extracted size limit");
            }
        };
        if let Some(parent) = out_path.parent() {
            fs::create_dir_all(parent)?;
        }
        let parent_dir = out_path.parent().unwrap_or(dest_dir);
        let mut tmp = tempfile::Builder::new()
            .prefix(".tmp-extract-")
            .tempfile_in(parent_dir)
            .with_context(|| format!("Creating temp extract file for {}", out_path.display()))?;
        let mut bounded = entry.take(remaining.saturating_add(1));
        let written = std::io::copy(&mut bounded, &mut tmp)?;
        if written > remaining {
            let _ = fs::remove_dir_all(&staged_shader_replace);
            bail!("ZIP archive exceeds total extracted size limit");
        }
        total_extracted = total_extracted.saturating_add(written);
        tmp.flush()?;
        match tmp.persist(&out_path) {
            Ok(_) => {}
            Err(persist_err) => {
                let mut old_os = out_path.as_os_str().to_os_string();
                old_os.push(".old");
                let backup = PathBuf::from(old_os);
                let _ = fs::remove_file(&backup);
                let replaced = if out_path.exists() && fs::rename(&out_path, &backup).is_ok() {
                    persist_err.file.persist(&out_path).is_ok()
                } else {
                    false
                };
                if !replaced {
                    let _ = fs::remove_dir_all(&staged_shader_replace);
                    bail!(
                        "Could not update DukkanGames Port because its launcher files are currently open. Close DukkanGames Port first and try again."
                    );
                }
            }
        }
        extracted.push(if is_shader_replace_entry {
            dest_dir.join(&enclosed)
        } else {
            out_path
        });
    }
    // Atomically swap shader-replace ONLY after full archive extraction succeeds.
    if saw_shader_replace_entry && staged_shader_replace.is_dir() {
        let old_sr = dest_dir.join("shader-replace.old");
        let _ = fs::remove_dir_all(&old_sr);
        if shader_replace_dest.exists() {
            fs::rename(&shader_replace_dest, &old_sr)?;
        }
        if let Err(err) = fs::rename(&staged_shader_replace, &shader_replace_dest) {
            if old_sr.exists() {
                let _ = fs::rename(&old_sr, &shader_replace_dest);
            }
            return Err(err).context("Swapping staged shader-replace directory");
        }
        let _ = fs::remove_dir_all(&old_sr);
    } else if shader_replace_dest.exists() {
        let _ = fs::remove_dir_all(&shader_replace_dest);
    }
    // Best-effort cleanup of stale .old backup binaries or legacy binaries from a prior update
    for legacy_name in ["whiskey.exe", "whiskey-launcher.exe"] {
        let legacy_path = dest_dir.join(legacy_name);
        if legacy_path.is_file() {
            let _ = fs::remove_file(legacy_path);
        }
    }
    if let Ok(entries) = fs::read_dir(dest_dir) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("old")) {
                let _ = fs::remove_file(p);
            }
        }
    }
    Ok(extracted)
}

fn find_launcher_executable(install_dir: &Path, extracted: &[PathBuf]) -> PathBuf {
    for candidate in ["DukkanGamesPort.exe", "larp-launcher.exe", "DukkanPort.exe"] {
        let direct = install_dir.join(candidate);
        if direct.is_file() {
            return direct;
        }
        if let Some(found) = extracted
            .iter()
            .find(|p| p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.eq_ignore_ascii_case(candidate)))
        {
            return found.clone();
        }
    }
    if let Some(any_exe) = extracted
        .iter()
        .find(|p| p.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("exe")))
    {
        return any_exe.clone();
    }
    install_dir.join("DukkanGamesPort.exe")
}

fn is_legacy_port_exe_name(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "dukkangamesport.exe" | "larp-launcher.exe" | "dukkanport.exe"
    )
}

fn normalize_shortcut_path(raw: &str) -> String {
    let trimmed = raw.trim().trim_matches('"').replace('/', "\\");
    trimmed
        .strip_prefix(r"\\?\")
        .unwrap_or(&trimmed)
        .trim_end_matches('\\')
        .to_ascii_lowercase()
}

/// Returns `true` when an existing `Grand Theft Auto VI.lnk` target should be rewritten
/// to the current launcher executable (empty, missing on disk, legacy port binary, or an older
/// `DukkanGamesLauncher.exe` in a different install directory).
/// Valid unrelated custom user shortcuts are preserved.
pub fn should_repair_shortcut_target(
    target_path: &str,
    target_exists: bool,
    current_exe: &Path,
) -> bool {
    let trimmed = target_path.trim().trim_matches('"');
    if trimmed.is_empty() {
        return true;
    }
    let basename = trimmed.rsplit(['\\', '/']).next().unwrap_or(trimmed);
    if is_legacy_port_exe_name(basename) {
        return true;
    }
    let norm_target = normalize_shortcut_path(trimmed);
    let norm_current = normalize_shortcut_path(&current_exe.to_string_lossy());
    if basename.eq_ignore_ascii_case("dukkangameslauncher.exe") && norm_target != norm_current {
        return true;
    }
    if norm_target == norm_current {
        return !target_exists;
    }
    !target_exists
}

#[cfg(windows)]
struct ComGuard {
    should_uninit: bool,
}

#[cfg(windows)]
impl ComGuard {
    fn init() -> Result<Self> {
        use windows::Win32::Foundation::RPC_E_CHANGED_MODE;
        use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
        // SAFETY: Initializes COM on the current thread and only balances successful init calls.
        let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        if hr.is_ok() {
            Ok(Self { should_uninit: true })
        } else if hr == RPC_E_CHANGED_MODE {
            Ok(Self { should_uninit: false })
        } else {
            Err(anyhow!("CoInitializeEx failed: 0x{:08x}", hr.0 as u32))
        }
    }
}

#[cfg(windows)]
impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.should_uninit {
            // SAFETY: Paired with a successful CoInitializeEx on this thread.
            unsafe { windows::Win32::System::Com::CoUninitialize() };
        }
    }
}

#[cfg(windows)]
fn to_wide_null(s: &std::ffi::OsStr) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    s.encode_wide().chain(std::iter::once(0)).collect()
}

#[cfg(windows)]
fn known_folder_path(folder_id: &windows::core::GUID) -> Result<PathBuf> {
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows::Win32::UI::Shell::{KNOWN_FOLDER_FLAG, SHGetKnownFolderPath};
    // SAFETY: Frees the returned CoTaskMem buffer unconditionally after decoding UTF-16.
    unsafe {
        let ptr = SHGetKnownFolderPath(folder_id, KNOWN_FOLDER_FLAG(0), None)
            .context("Resolving Windows Shell known folder path")?;
        let text = ptr.to_string();
        CoTaskMemFree(Some(ptr.0.cast()));
        Ok(PathBuf::from(text?))
    }
}

#[cfg(windows)]
fn has_unexpanded_env_token(text: &str) -> bool {
    let mut rest = text;
    while let Some(start) = rest.find('%') {
        let after = &rest[start + 1..];
        let Some(end) = after.find('%') else {
            break;
        };
        let token = &after[..end];
        if !token.is_empty()
            && !token.contains(['\\', '/', ' ', '\t'])
            && token
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'(' | b')' | b'-' | b'.'))
        {
            return true;
        }
        rest = &after[end + 1..];
    }
    false
}

#[cfg(windows)]
fn expand_env_vars_wide(raw: &str) -> (String, bool) {
    use windows::Win32::System::Environment::ExpandEnvironmentStringsW;
    use windows::core::PCWSTR;
    if !raw.contains('%') {
        return (raw.to_owned(), true);
    }
    let wide = to_wide_null(std::ffi::OsStr::new(raw));
    // SAFETY: Passing valid null-terminated UTF-16 input and sized output slice.
    let needed = unsafe { ExpandEnvironmentStringsW(PCWSTR(wide.as_ptr()), None) };
    if needed == 0 {
        return (raw.to_owned(), false);
    }
    let mut buf = vec![0u16; needed as usize];
    let written = unsafe { ExpandEnvironmentStringsW(PCWSTR(wide.as_ptr()), Some(&mut buf)) };
    if written == 0 || written > needed {
        return (raw.to_owned(), false);
    }
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    let expanded = String::from_utf16_lossy(&buf[..end]);
    let ok = !has_unexpanded_env_token(&expanded);
    (expanded, ok)
}

#[cfg(windows)]
fn strip_verbatim_prefix(path: &Path) -> PathBuf {
    let raw = path.to_string_lossy();
    if let Some(rest) = raw.strip_prefix(r"\\?\UNC\") {
        PathBuf::from(format!(r"\\{rest}"))
    } else if let Some(rest) = raw.strip_prefix(r"\\?\") {
        PathBuf::from(rest)
    } else {
        path.to_path_buf()
    }
}

#[cfg(windows)]
fn write_windows_shortcut_unicode(
    lnk_path: &Path,
    target_exe: &Path,
    args: &str,
    work_dir: &Path,
    description: &str,
    icon_path: &Path,
) -> Result<()> {
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, IPersistFile};
    use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};
    use windows::core::{Interface, PCWSTR};

    if let Some(parent) = lnk_path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("Creating shortcut parent directory {}", parent.display()))?;
    }
    let clean_target = strip_verbatim_prefix(target_exe);
    let clean_work = strip_verbatim_prefix(work_dir);
    let clean_icon = strip_verbatim_prefix(icon_path);
    let lnk_w = to_wide_null(lnk_path.as_os_str());
    let target_w = to_wide_null(clean_target.as_os_str());
    let args_w = to_wide_null(std::ffi::OsStr::new(args));
    let work_w = to_wide_null(clean_work.as_os_str());
    let desc_w = to_wide_null(std::ffi::OsStr::new(description));
    let icon_w = to_wide_null(clean_icon.as_os_str());

    // SAFETY: COM is initialized via ComGuard in the caller and all UTF-16 buffers outlive COM calls.
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)
            .context("Creating ShellLink COM object")?;
        link.SetPath(PCWSTR(target_w.as_ptr()))
            .context("Setting shortcut TargetPath")?;
        link.SetArguments(PCWSTR(args_w.as_ptr()))
            .context("Setting shortcut Arguments")?;
        link.SetWorkingDirectory(PCWSTR(work_w.as_ptr()))
            .context("Setting shortcut WorkingDirectory")?;
        link.SetDescription(PCWSTR(desc_w.as_ptr()))
            .context("Setting shortcut Description")?;
        link.SetIconLocation(PCWSTR(icon_w.as_ptr()), 0)
            .context("Setting shortcut IconLocation")?;
        let persist: IPersistFile = link
            .cast()
            .context("Querying IPersistFile on ShellLink")?;
        persist
            .Save(PCWSTR(lnk_w.as_ptr()), true)
            .with_context(|| format!("Saving shortcut {}", lnk_path.display()))?;
    }
    ensure!(
        lnk_path.is_file(),
        "Shortcut was not created: {}",
        lnk_path.display()
    );
    Ok(())
}

#[cfg(windows)]
fn read_windows_shortcut_target_unicode(lnk_path: &Path) -> Result<String> {
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, CoCreateInstance, IPersistFile, STGM_READ,
    };
    use windows::Win32::UI::Shell::{IShellLinkW, SLGP_RAWPATH, ShellLink};
    use windows::core::{Interface, PCWSTR};

    let lnk_w = to_wide_null(lnk_path.as_os_str());
    let mut path_buf = vec![0u16; 32_768];
    // SAFETY: COM is initialized via ComGuard in the caller and buffers outlive COM calls.
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)
            .context("Creating ShellLink COM object")?;
        let persist: IPersistFile = link
            .cast()
            .context("Querying IPersistFile on ShellLink")?;
        persist
            .Load(PCWSTR(lnk_w.as_ptr()), STGM_READ)
            .with_context(|| format!("Loading shortcut {}", lnk_path.display()))?;
        link.GetPath(&mut path_buf, std::ptr::null_mut(), SLGP_RAWPATH.0 as u32)
            .with_context(|| format!("Reading TargetPath from {}", lnk_path.display()))?;
    }
    let end = path_buf.iter().position(|&c| c == 0).unwrap_or(path_buf.len());
    Ok(String::from_utf16_lossy(&path_buf[..end]))
}

#[cfg(windows)]
pub fn create_windows_shortcuts(launcher_exe: &Path) -> Result<Vec<String>> {
    use windows::Win32::UI::Shell::{FOLDERID_Desktop, FOLDERID_Programs};

    let _com = ComGuard::init()?;
    let work_dir = launcher_exe.parent().unwrap_or_else(|| Path::new("."));
    let mut created = Vec::new();
    let mut targets = Vec::new();

    if let Ok(desk) = known_folder_path(&FOLDERID_Desktop) {
        let old_d = desk.join("Dukkan Port.lnk");
        if old_d.is_file() {
            let _ = fs::remove_file(old_d);
        }
        targets.push(desk.join("DukkanGames Launcher.lnk"));
    }
    if let Ok(progs) = known_folder_path(&FOLDERID_Programs) {
        let dir = progs.join("Dukkan Games");
        fs::create_dir_all(&dir)?;
        let old_s = dir.join("Dukkan Port.lnk");
        if old_s.is_file() {
            let _ = fs::remove_file(old_s);
        }
        targets.push(dir.join("DukkanGames Launcher.lnk"));
    }
    ensure!(
        !targets.is_empty(),
        "Could not resolve Desktop or Start Menu folders"
    );

    for lnk in targets {
        write_windows_shortcut_unicode(
            &lnk,
            launcher_exe,
            "",
            work_dir,
            "DukkanGames Launcher",
            launcher_exe,
        )?;
        created.push(lnk.to_string_lossy().into_owned());
    }
    Ok(created)
}

#[cfg(not(windows))]
pub fn create_windows_shortcuts(_launcher_exe: &Path) -> Result<Vec<String>> {
    Ok(Vec::new())
}

/// Extracts the bundled GTA VI game icon atomically into `dest_dir/game-icon.ico` if missing or changed in size.
pub fn ensure_game_icon_extracted(dest_dir: &Path) -> Result<PathBuf> {
    fs::create_dir_all(dest_dir)?;
    let icon_path = dest_dir.join("game-icon.ico");
    let needs_write = match fs::metadata(&icon_path) {
        Ok(meta) => meta.len() != GAME_ICON_BYTES.len() as u64,
        Err(_) => true,
    };
    if needs_write {
        ensure!(
            !has_reparse_component_local(&icon_path),
            "Refusing to write game icon through reparse point: {}",
            icon_path.display()
        );
        atomic_write_bytes(&icon_path, GAME_ICON_BYTES)?;
    }
    Ok(icon_path)
}

/// Creates a OneDrive- and Unicode-safe `Grand Theft Auto VI.lnk` quick-play shortcut on Desktop and Start Menu.
#[cfg(windows)]
pub fn create_gta_quickplay_shortcut(launcher_exe: &Path, icon_path: &Path) -> Result<Vec<String>> {
    use windows::Win32::UI::Shell::{FOLDERID_Desktop, FOLDERID_Programs};

    let _com = ComGuard::init()?;
    let work_dir = launcher_exe.parent().unwrap_or_else(|| Path::new("."));
    let effective_icon = if icon_path.is_file() { icon_path } else { launcher_exe };
    let mut targets = Vec::new();
    if let Ok(desk) = known_folder_path(&FOLDERID_Desktop) {
        targets.push(desk.join("Grand Theft Auto VI.lnk"));
    }
    if let Ok(progs) = known_folder_path(&FOLDERID_Programs) {
        let dir = progs.join("Dukkan Games");
        fs::create_dir_all(&dir)?;
        targets.push(dir.join("Grand Theft Auto VI.lnk"));
    }
    ensure!(
        !targets.is_empty(),
        "Could not resolve Desktop or Start Menu folders"
    );

    let mut created = Vec::new();
    for lnk in targets {
        write_windows_shortcut_unicode(
            &lnk,
            launcher_exe,
            "--quick-play",
            work_dir,
            "Grand Theft Auto VI",
            effective_icon,
        )?;
        created.push(lnk.to_string_lossy().into_owned());
    }
    Ok(created)
}

#[cfg(not(windows))]
pub fn create_gta_quickplay_shortcut(_launcher_exe: &Path, _icon_path: &Path) -> Result<Vec<String>> {
    Ok(Vec::new())
}

#[cfg(windows)]
fn ensure_gta_quickplay_shortcut_in_dirs(
    desktop_override: Option<&Path>,
    programs_override: Option<&Path>,
    launcher_exe: &Path,
    icon_path: &Path,
) -> Result<Vec<String>> {
    use windows::Win32::UI::Shell::{FOLDERID_Desktop, FOLDERID_Programs};

    let _com = ComGuard::init()?;
    let work_dir = launcher_exe.parent().unwrap_or_else(|| Path::new("."));
    let effective_icon = if icon_path.is_file() { icon_path } else { launcher_exe };

    let desk = match desktop_override {
        Some(p) => p.to_path_buf(),
        None => known_folder_path(&FOLDERID_Desktop)
            .context("Desktop KnownFolder resolved to an invalid path")?,
    };
    ensure!(
        desk.is_dir(),
        "Desktop directory missing or invalid: {}",
        desk.display()
    );
    let progs = match programs_override {
        Some(p) => Some(p.to_path_buf()),
        None => known_folder_path(&FOLDERID_Programs).ok(),
    };

    let should_rewrite = |lnk: &Path| -> bool {
        if !lnk.is_file() {
            return true;
        }
        match read_windows_shortcut_target_unicode(lnk) {
            Ok(raw_target) => {
                let (expanded, expand_ok) = expand_env_vars_wide(&raw_target);
                let clean = expanded.trim().trim_matches('"');
                let exists = if expand_ok {
                    !clean.is_empty() && Path::new(clean).is_file()
                } else {
                    // Guard against clobbering a custom shortcut when %VAR% failed or stayed unexpanded.
                    // Legacy port binaries and empty targets are still repaired by should_repair_shortcut_target.
                    true
                };
                should_repair_shortcut_target(&expanded, exists, launcher_exe)
            }
            // Only self-heal unreadable shortcuts when corrupt/0-byte; avoid clobbering
            // a valid custom shortcut during a transient lock or permission error.
            Err(_) => fs::metadata(lnk).is_ok_and(|m| m.len() == 0),
        }
    };

    let mut confirmed = Vec::new();
    let desk_lnk = desk.join("Grand Theft Auto VI.lnk");
    if should_rewrite(&desk_lnk) {
        write_windows_shortcut_unicode(
            &desk_lnk,
            launcher_exe,
            "--quick-play",
            work_dir,
            "Grand Theft Auto VI",
            effective_icon,
        )?;
    }
    ensure!(
        desk_lnk.is_file(),
        "Desktop shortcut was not created: {}",
        desk_lnk.display()
    );
    confirmed.push(desk_lnk.to_string_lossy().into_owned());

    if let Some(progs_dir) = progs
        && progs_dir.is_dir()
    {
        let sm_dir = progs_dir.join("Dukkan Games");
        fs::create_dir_all(&sm_dir)?;
        let sm_lnk = sm_dir.join("Grand Theft Auto VI.lnk");
        if should_rewrite(&sm_lnk) {
            write_windows_shortcut_unicode(
                &sm_lnk,
                launcher_exe,
                "--quick-play",
                work_dir,
                "Grand Theft Auto VI",
                effective_icon,
            )?;
        }
        if sm_lnk.is_file() {
            confirmed.push(sm_lnk.to_string_lossy().into_owned());
        }

        // Legacy top-level Start Menu shortcut: rewrite only if already present & repairable.
        let top_lnk = progs_dir.join("Grand Theft Auto VI.lnk");
        if top_lnk.is_file() && should_rewrite(&top_lnk) {
            write_windows_shortcut_unicode(
                &top_lnk,
                launcher_exe,
                "--quick-play",
                work_dir,
                "Grand Theft Auto VI",
                effective_icon,
            )?;
            confirmed.push(top_lnk.to_string_lossy().into_owned());
        }
    }

    Ok(confirmed)
}

/// Idempotently ensures `Grand Theft Auto VI.lnk` exists on Desktop and in Start Menu
/// (`Dukkan Games`), creating missing shortcuts and repairing empty/broken/legacy targets
/// while preserving valid custom user shortcuts.
/// Uses native Unicode `IShellLinkW` / `IPersistFile` / `SHGetKnownFolderPath` so
/// OneDrive-redirected and non-ASCII/Arabic Windows profiles work reliably.
#[cfg(windows)]
pub fn ensure_gta_quickplay_shortcut(launcher_exe: &Path, icon_path: &Path) -> Result<Vec<String>> {
    ensure_gta_quickplay_shortcut_in_dirs(None, None, launcher_exe, icon_path)
}

#[cfg(not(windows))]
pub fn ensure_gta_quickplay_shortcut(_launcher_exe: &Path, _icon_path: &Path) -> Result<Vec<String>> {
    Ok(Vec::new())
}

#[cfg(windows)]
fn shortcut_targets_launcher_exe(lnk: &Path) -> bool {
    if !lnk.is_file() || has_reparse_component_local(lnk) {
        return false;
    }
    let Ok(raw_target) = read_windows_shortcut_target_unicode(lnk) else {
        return false;
    };
    let (expanded, _) = expand_env_vars_wide(&raw_target);
    let clean = expanded.trim().trim_matches('"');
    let basename = clean.rsplit(['\\', '/']).next().unwrap_or(clean);
    basename.eq_ignore_ascii_case("DukkanGamesLauncher.exe")
}

#[cfg(windows)]
pub(crate) fn restore_previous_port_shortcuts_in_dirs(
    desktop_override: Option<&Path>,
    programs_override: Option<&Path>,
    port_exe: &Path,
    icon_path: &Path,
) -> Result<Vec<String>> {
    use windows::Win32::UI::Shell::{FOLDERID_Desktop, FOLDERID_Programs};

    ensure!(
        port_exe.is_file() && !has_reparse_component_local(port_exe),
        "Previous port executable is missing or unsafe: {}",
        port_exe.display()
    );
    let _com = ComGuard::init()?;
    let work_dir = port_exe.parent().unwrap_or_else(|| Path::new("."));
    let effective_icon = if icon_path.is_file() { icon_path } else { port_exe };
    let mut targets = Vec::new();
    let desk = match desktop_override {
        Some(p) => Ok(p.to_path_buf()),
        None => known_folder_path(&FOLDERID_Desktop),
    };
    if let Ok(d) = desk
        && d.is_dir()
    {
        targets.push(d.join("Grand Theft Auto VI.lnk"));
    }
    let progs = match programs_override {
        Some(p) => Some(p.to_path_buf()),
        None => known_folder_path(&FOLDERID_Programs).ok(),
    };
    if let Some(p) = progs
        && p.is_dir()
    {
        let dir = p.join("Dukkan Games");
        fs::create_dir_all(&dir)?;
        targets.push(dir.join("Grand Theft Auto VI.lnk"));

        // Rewrite an existing top-level Start Menu shortcut only when it targets
        // DukkanGamesLauncher.exe so unrelated custom user shortcuts stay untouched.
        let top_lnk = p.join("Grand Theft Auto VI.lnk");
        if top_lnk.is_file() && shortcut_targets_launcher_exe(&top_lnk) {
            targets.push(top_lnk);
        }
    }
    ensure!(
        !targets.is_empty(),
        "Could not resolve Desktop or Start Menu folders"
    );
    let mut restored = Vec::new();
    for lnk in targets {
        write_windows_shortcut_unicode(
            &lnk,
            port_exe,
            "",
            work_dir,
            "Grand Theft Auto VI (DukkanGames Port)",
            effective_icon,
        )?;
        restored.push(lnk.to_string_lossy().into_owned());
    }
    Ok(restored)
}

/// Rewrites Desktop and Start Menu `Grand Theft Auto VI.lnk` shortcuts to launch an intact
/// rolled-back `DukkanGamesPort.exe` installation cleanly via Unicode COM.
#[cfg(windows)]
pub fn restore_previous_port_shortcuts(port_exe: &Path, icon_path: &Path) -> Result<Vec<String>> {
    restore_previous_port_shortcuts_in_dirs(None, None, port_exe, icon_path)
}

#[cfg(not(windows))]
pub fn restore_previous_port_shortcuts(_port_exe: &Path, _icon_path: &Path) -> Result<Vec<String>> {
    Ok(Vec::new())
}

/// Safely opens an existing non-reparse directory in Windows Explorer.
pub fn open_folder_in_explorer(path: &Path) -> Result<()> {
    ensure!(
        !has_reparse_component_local(path),
        "Refusing to open folder containing a reparse point: {}",
        path.display()
    );
    ensure!(path.is_dir(), "Folder does not exist: {}", path.display());
    #[cfg(windows)]
    {
        std::process::Command::new("explorer.exe")
            .arg(path)
            .spawn()
            .with_context(|| format!("Opening folder {}", path.display()))?;
    }
    Ok(())
}

async fn fetch_bounded_bytes(
    client: &Client,
    url: &str,
    max_bytes: usize,
    timeout: Duration,
    label: &str,
) -> Result<Vec<u8>> {
    let resp = client
        .get(url)
        .header("User-Agent", format!("DukkanGamesLauncher/{SETUP_VERSION}"))
        .timeout(timeout)
        .send()
        .await
        .with_context(|| format!("Fetching {label} from {url}"))?
        .error_for_status()
        .with_context(|| format!("{label} endpoint returned HTTP error"))?;
    if let Some(len) = resp.content_length() {
        ensure!(
            len <= max_bytes as u64,
            "{label} exceeds maximum allowed size ({len} bytes > {max_bytes} bytes)"
        );
    }
    let mut buf = Vec::new();
    let mut stream = resp.bytes_stream();
    while let Some(chunk_res) = tokio::time::timeout(timeout, stream.next())
        .await
        .map_err(|_| anyhow!("Timed out reading {label} from {url}"))?
    {
        let chunk = chunk_res.with_context(|| format!("Reading {label} chunk"))?;
        ensure!(
            buf.len().saturating_add(chunk.len()) <= max_bytes,
            "{label} exceeded maximum allowed size ({max_bytes} bytes)"
        );
        buf.extend_from_slice(&chunk);
    }
    Ok(buf)
}

pub fn extract_tag_from_github_redirect(repo: &str, final_url: &str) -> Option<String> {
    let prefix = format!("https://github.com/{repo}/releases/tag/");
    let lower_url = final_url.to_ascii_lowercase();
    let lower_prefix = prefix.to_ascii_lowercase();
    if !lower_url.starts_with(&lower_prefix) {
        return None;
    }
    let rest = final_url.get(prefix.len()..)?;
    let tag = rest.split(['/', '?', '#']).next()?.trim();
    if !tag.is_empty() && tag.bytes().all(|b| b.is_ascii_alphanumeric() || b".-+_".contains(&b)) {
        Some(tag.to_owned())
    } else {
        None
    }
}

async fn resolve_release_via_github_redirect(client: &Client, repo: &str) -> Result<GitHubReleaseApi> {
    let latest_url = format!("https://github.com/{repo}/releases/latest");
    let resp = client
        .get(&latest_url)
        .header("User-Agent", format!("DukkanGamesLauncher/{SETUP_VERSION}"))
        .timeout(Duration::from_secs(20))
        .send()
        .await
        .with_context(|| format!("Resolving latest release redirect from {latest_url}"))?
        .error_for_status()
        .context("GitHub release page returned error")?;
    let final_url = resp.url().as_str().to_owned();
    let tag_name = extract_tag_from_github_redirect(repo, &final_url)
        .ok_or_else(|| anyhow!("Could not parse release tag from {final_url}"))?;
    let dl_base = format!("https://github.com/{repo}/releases/download/{tag_name}");
    Ok(GitHubReleaseApi {
        tag_name,
        assets: vec![
            GitHubAssetApi {
                name: PORT_ASSET_NAME.to_owned(),
                browser_download_url: format!("{dl_base}/{PORT_ASSET_NAME}"),
                size: 0,
            },
            GitHubAssetApi {
                name: CHECKSUMS_NAME.to_owned(),
                browser_download_url: format!("{dl_base}/{CHECKSUMS_NAME}"),
                size: 0,
            },
            GitHubAssetApi {
                name: CHECKSUMS_SIG_NAME.to_owned(),
                browser_download_url: format!("{dl_base}/{CHECKSUMS_SIG_NAME}"),
                size: 0,
            },
        ],
    })
}

pub async fn install_verified_port<F>(
    client: &Client,
    github_api_base: &str,
    repo: &str,
    install_dir: &Path,
    config_path: &Path,
    language: &str,
    game_path: Option<&str>,
    public_key: &[u8; 32],
    create_shortcuts_flag: bool,
    mut on_progress: F,
) -> Result<PortInstallResult>
where
    F: FnMut(InstallProgress),
{
    let clean_repo = repo.trim();
    ensure!(
        !clean_repo.is_empty() && clean_repo.contains('/'),
        "Invalid GitHub repository slug: {clean_repo}"
    );
    let allow_local_http = reqwest::Url::parse(github_api_base)
        .ok()
        .is_some_and(|u| u.scheme() == "http" && matches!(u.host_str(), Some("127.0.0.1" | "localhost")));
    let url = format!(
        "{}/repos/{}/releases/latest",
        github_api_base.trim_end_matches('/'),
        clean_repo
    );

    on_progress(InstallProgress {
        stage: "fetching_release".to_owned(),
        bytes_downloaded: 0,
        total_bytes: 0,
    });

    let api_result: Result<GitHubReleaseApi> = async {
        client
            .get(&url)
            .header("User-Agent", format!("DukkanGamesLauncher/{SETUP_VERSION}"))
            .header("Accept", "application/vnd.github+json")
            .timeout(Duration::from_secs(20))
            .send()
            .await
            .with_context(|| format!("Fetching release metadata from {url}"))?
            .error_for_status()
            .context("GitHub release API returned error")?
            .json()
            .await
            .context("Parsing GitHub release JSON")
    }
    .await;

    let release = match api_result {
        Ok(rel) => rel,
        Err(api_err) if !allow_local_http && github_api_base.eq_ignore_ascii_case("https://api.github.com") => {
            // Bypass unauthenticated 60 req/hr GitHub API rate limits (common on ISP CGNAT) via pinned tag redirect.
            resolve_release_via_github_redirect(client, clean_repo)
                .await
                .map_err(|_| api_err)?
        }
        Err(api_err) => return Err(api_err),
    };

    let zip_asset = release
        .assets
        .iter()
        .find(|a| a.name.eq_ignore_ascii_case(PORT_ASSET_NAME))
        .ok_or_else(|| anyhow!("Release {} missing {PORT_ASSET_NAME}", release.tag_name))?;
    let sums_asset = release
        .assets
        .iter()
        .find(|a| a.name.eq_ignore_ascii_case(CHECKSUMS_NAME))
        .ok_or_else(|| anyhow!("Release {} missing {CHECKSUMS_NAME}", release.tag_name))?;
    let sig_asset = release
        .assets
        .iter()
        .find(|a| a.name.eq_ignore_ascii_case(CHECKSUMS_SIG_NAME))
        .ok_or_else(|| anyhow!("Release {} missing {CHECKSUMS_SIG_NAME}", release.tag_name))?;

    validate_asset_url(
        &sums_asset.browser_download_url,
        clean_repo,
        &release.tag_name,
        CHECKSUMS_NAME,
        allow_local_http,
    )?;
    validate_asset_url(
        &sig_asset.browser_download_url,
        clean_repo,
        &release.tag_name,
        CHECKSUMS_SIG_NAME,
        allow_local_http,
    )?;
    validate_asset_url(
        &zip_asset.browser_download_url,
        clean_repo,
        &release.tag_name,
        PORT_ASSET_NAME,
        allow_local_http,
    )?;

    on_progress(InstallProgress {
        stage: "verifying_signature".to_owned(),
        bytes_downloaded: 0,
        total_bytes: 0,
    });

    let sums_bytes = fetch_bounded_bytes(
        client,
        &sums_asset.browser_download_url,
        MAX_CHECKSUMS_BYTES,
        Duration::from_secs(15),
        CHECKSUMS_NAME,
    )
    .await?;
    let sig_bytes = fetch_bounded_bytes(
        client,
        &sig_asset.browser_download_url,
        MAX_SIGNATURE_BYTES,
        Duration::from_secs(15),
        CHECKSUMS_SIG_NAME,
    )
    .await?;

    verify_checksums_ed25519(&sums_bytes, &sig_bytes, public_key)?;
    let sums_text = std::str::from_utf8(&sums_bytes).context("SHA256SUMS.txt is not valid UTF-8")?;
    verify_checksums_header(sums_text, clean_repo, &release.tag_name)?;
    let expected_zip_sha = extract_checksum_for_asset(sums_text, PORT_ASSET_NAME)?;

    fs::create_dir_all(install_dir)?;
    let sha_tag = &expected_zip_sha[..16];
    let part_zip = install_dir.join(format!(".tmp-dukkangames-port-{sha_tag}.zip.part"));

    let mut actual_zip_sha = String::new();
    for attempt in 0..2 {
        download_resumable_file(
            client,
            &zip_asset.browser_download_url,
            &part_zip,
            if zip_asset.size > 0 { Some(zip_asset.size) } else { None },
            Some(crate::updater::MAX_ARCHIVE_TOTAL_BYTES),
            "downloading_port",
            &mut on_progress,
        )
        .await?;

        on_progress(InstallProgress {
            stage: "verifying_archive".to_owned(),
            bytes_downloaded: zip_asset.size,
            total_bytes: zip_asset.size,
        });

        actual_zip_sha = sha256_file_hex(&part_zip)?;
        if actual_zip_sha == expected_zip_sha {
            break;
        }

        let quarantine_dir = install_dir.join(".quarantine");
        let _ = fs::create_dir_all(&quarantine_dir);
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0);
        let qdest = quarantine_dir.join(format!("{ts}-bad-dukkangames-port-win64.zip.part"));
        if fs::rename(&part_zip, &qdest).is_err() {
            let _ = fs::copy(&part_zip, &qdest);
            let _ = fs::remove_file(&part_zip);
        }
        if attempt == 1 {
            bail!(
                "Downloaded ZIP SHA-256 mismatch (expected {expected_zip_sha}, got {actual_zip_sha}); quarantined corrupt package"
            );
        }
    }

    on_progress(InstallProgress {
        stage: "extracting".to_owned(),
        bytes_downloaded: zip_asset.size,
        total_bytes: zip_asset.size,
    });

    let mut save_candidates = vec![install_dir.join("data")];
    if let Some(cfg_data) = read_configured_data_dir(install_dir) {
        save_candidates.push(cfg_data);
    }
    if let Some(gpath) = game_path.map(str::trim).filter(|s| !s.is_empty()) {
        save_candidates.push(PathBuf::from(gpath).join("data"));
    }
    let save_mirror = default_port_install_dir().join("save-backups");
    backup_saves_before_setup_extract_with_mirror(&save_candidates, Some(&save_mirror))
        .context("Creating pre-update backup of your existing game saves")?;

    let extracted = safe_extract_zip(&part_zip, install_dir)?;
    let _ = fs::remove_file(&part_zip);

    let launcher_exe = find_launcher_executable(install_dir, &extracted);
    save_port_config(config_path, Some(language), game_path)?;
    let _ = write_port_portable_launcher_config(install_dir, game_path);

    let shortcuts_created = if create_shortcuts_flag {
        let exe_for_shortcuts = launcher_exe.clone();
        tokio::task::spawn_blocking(move || create_windows_shortcuts(&exe_for_shortcuts))
            .await
            .ok()
            .and_then(Result::ok)
            .unwrap_or_default()
    } else {
        Vec::new()
    };

    on_progress(InstallProgress {
        stage: "done".to_owned(),
        bytes_downloaded: zip_asset.size,
        total_bytes: zip_asset.size,
    });

    Ok(PortInstallResult {
        version: release.tag_name,
        install_dir: install_dir.to_string_lossy().into_owned(),
        launcher_exe: launcher_exe.to_string_lossy().into_owned(),
        zip_sha256: actual_zip_sha,
        verified_ed25519: true,
        shortcuts_created,
    })
}

fn is_reparse_point_local(path: &Path) -> bool {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return false;
    };
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
    }
    #[cfg(not(windows))]
    {
        meta.file_type().is_symlink()
    }
}

fn has_reparse_component_local(path: &Path) -> bool {
    use std::path::Component;
    let mut cur = PathBuf::new();
    for comp in path.components() {
        cur.push(comp);
        if matches!(comp, Component::Prefix(_) | Component::RootDir) {
            continue;
        }
        if is_reparse_point_local(&cur) {
            return true;
        }
    }
    false
}

/// Real temp-file create + write + delete writability probe.
/// Catches Windows Controlled Folder Access (e.g. `Downloads\`) and read-only `Program Files`.
pub fn probe_dir_writable(dir: &Path) -> bool {
    if !dir.is_dir() || has_reparse_component_local(dir) {
        return false;
    }
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let pid = std::process::id();
    let probe_path = dir.join(format!(".dukkan-write-probe-{pid}-{nanos}.tmp"));
    let created = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe_path)
        .and_then(|mut f| {
            f.write_all(b"1")?;
            f.flush()
        });
    if created.is_err() {
        let _ = fs::remove_file(&probe_path);
        return false;
    }
    fs::remove_file(&probe_path).is_ok()
}

/// Relocates an installer/self-update target to `%LOCALAPPDATA%\Programs\DukkanGames\`
/// when `preferred` fails the CFA/writability probe.
pub fn resolve_writable_install_target(preferred: &Path) -> PathBuf {
    if probe_dir_writable(preferred) {
        return preferred.to_path_buf();
    }
    if let Some(local_app_data) = env::var_os("LOCALAPPDATA") {
        let fallback = PathBuf::from(local_app_data).join("Programs").join("DukkanGames");
        let _ = fs::create_dir_all(&fallback);
        return fallback;
    }
    preferred.to_path_buf()
}

/// Parsed allowlisted launcher startup CLI arguments.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CliArgs {
    pub migrate_from: Option<PathBuf>,
    pub consume_bridge_prefs: bool,
    pub wait_pid: Option<u32>,
    pub quick_play: bool,
    pub wizard: bool,
    pub from_steam: bool,
}

/// Returns `true` when `dir` contains a recognized DukkanGames Port installation marker.
pub fn has_port_marker(dir: &Path) -> bool {
    dir.join("DukkanGamesPort.exe").is_file()
        || dir.join("launcher-config.json").is_file()
        || dir.join("bridge-prefs.json").is_file()
        || dir.join("lmb.toml").is_file()
}

/// Strict CLI allowlist parser.
/// Accepts ONLY `--migrate-from <canonical-non-reparse-dir-with-port-marker>`, `--wait-pid <u32>`,
/// `--quick-play`, `--wizard`, and `--from-steam`.
pub fn parse_cli_args<I, S>(args: I) -> Result<CliArgs>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut parsed = CliArgs::default();
    let mut iter = args.into_iter();
    while let Some(raw_flag) = iter.next() {
        let flag = raw_flag.as_ref();
        match flag {
            "--quick-play" => {
                parsed.quick_play = true;
            }
            "--wizard" => {
                parsed.wizard = true;
            }
            "--from-steam" => {
                parsed.from_steam = true;
            }
            "--consume-bridge-prefs" => {
                parsed.consume_bridge_prefs = true;
            }
            "--migrate-from" => {
                ensure!(parsed.migrate_from.is_none(), "Duplicate --migrate-from flag");
                let raw_dir = iter
                    .next()
                    .context("Missing directory value for --migrate-from")?;
                let candidate = Path::new(raw_dir.as_ref());
                ensure!(
                    !candidate.as_os_str().is_empty(),
                    "--migrate-from path cannot be empty"
                );
                ensure!(
                    !has_reparse_component_local(candidate),
                    "--migrate-from must not traverse reparse points or symlinks"
                );
                ensure!(
                    candidate.is_dir(),
                    "--migrate-from directory does not exist: {}",
                    candidate.display()
                );
                let canon = fs::canonicalize(candidate)
                    .with_context(|| format!("Canonicalizing --migrate-from {}", candidate.display()))?;
                ensure!(
                    !has_reparse_component_local(&canon),
                    "--migrate-from canonical path must not traverse reparse points"
                );
                ensure!(
                    canon.is_dir() && has_port_marker(&canon),
                    "--migrate-from missing valid Port marker (DukkanGamesPort.exe, launcher-config.json, bridge-prefs.json, or lmb.toml)"
                );
                parsed.migrate_from = Some(canon);
            }
            "--wait-pid" => {
                ensure!(parsed.wait_pid.is_none(), "Duplicate --wait-pid flag");
                let raw_pid = iter
                    .next()
                    .context("Missing numeric value for --wait-pid")?;
                let pid: u32 = raw_pid
                    .as_ref()
                    .parse()
                    .with_context(|| format!("Invalid --wait-pid value: {}", raw_pid.as_ref()))?;
                ensure!(pid > 0, "--wait-pid must be a positive integer");
                parsed.wait_pid = Some(pid);
            }
            other => {
                bail!("Disallowed CLI argument: {other}");
            }
        }
    }
    Ok(parsed)
}

/// Waits for `pid` to exit using `OpenProcess(SYNCHRONIZE, false, pid)` with a 15s wait + 10s retry.
/// Treats `ERROR_INVALID_PARAMETER` (process already gone) as success (`Ok(true)`).
#[cfg(windows)]
pub fn wait_for_pid_exit(pid: u32) -> Result<bool> {
    use windows::Win32::Foundation::{CloseHandle, ERROR_INVALID_PARAMETER, WAIT_OBJECT_0, WAIT_TIMEOUT};
    use windows::Win32::System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject};

    // SAFETY: OpenProcess/WaitForSingleObject/CloseHandle are used with validated handle lifetimes.
    unsafe {
        let handle = match OpenProcess(PROCESS_SYNCHRONIZE, false, pid) {
            Ok(h) => h,
            Err(err) if err.code() == ERROR_INVALID_PARAMETER.to_hresult() => return Ok(true),
            Err(err) => return Err(anyhow!("OpenProcess({pid}) failed: {err}")),
        };
        let first = WaitForSingleObject(handle, 15_000);
        let exited = if first == WAIT_OBJECT_0 {
            true
        } else if first == WAIT_TIMEOUT {
            WaitForSingleObject(handle, 10_000) == WAIT_OBJECT_0
        } else {
            false
        };
        let _ = CloseHandle(handle);
        Ok(exited)
    }
}

#[cfg(not(windows))]
pub fn wait_for_pid_exit(_pid: u32) -> Result<bool> {
    Ok(true)
}

/// Creates a distinct `pre-v3-backup/` snapshot without ever touching or clobbering `classic-backup/`.
pub fn create_pre_v3_backup(port_dir: &Path, dest_root: &Path) -> Result<PathBuf> {
    ensure!(port_dir.is_dir(), "Port directory does not exist: {}", port_dir.display());
    ensure!(!has_reparse_component_local(port_dir), "Refusing reparse point in port_dir");
    let backup_dir = dest_root.join("pre-v3-backup");
    ensure!(
        !has_reparse_component_local(&backup_dir),
        "Refusing reparse point in pre-v3-backup target"
    );
    fs::create_dir_all(&backup_dir)?;

    for filename in [
        "launcher-config.json",
        "config.json",
        "bridge-prefs.json",
        "lmb.toml",
        "bindings.ini",
        "controls.ini",
        "shader-prep-receipt.json",
        "shader-prep-receipt-v07.json",
        "shader-prep-receipt-v08.json",
    ] {
        let src = port_dir.join(filename);
        if src.is_file() && !is_reparse_point_local(&src) {
            let bytes = fs::read(&src)?;
            atomic_write_bytes(&backup_dir.join(filename), &bytes)?;
        }
    }
    Ok(backup_dir)
}

/// Imports `bridge-prefs.json` from the migrated Port dir or `%APPDATA%\com.dukkangames.port\`.
/// Strips any receipt/secret fields and never reads `activation-receipt.json`.
pub fn import_bridge_prefs(
    migrated_port_dir: Option<&Path>,
    appdata_dir: Option<&Path>,
    dest_path: &Path,
) -> Result<bool> {
    const SECRET_KEYS: &[&str] = &[
        "activationReceipt",
        "activation_receipt",
        "receipt",
        "token",
        "secret",
        "licenseKey",
        "activationKey",
        "activation_key",
        "license_key",
        "auth_token",
        "api_key",
        "authToken",
        "apiKey",
    ];
    let mut candidates = Vec::new();
    if let Some(dir) = migrated_port_dir {
        candidates.push(dir.join("bridge-prefs.json"));
    }
    if let Some(appdata) = appdata_dir {
        let port_dir = if appdata.file_name().is_some_and(|n| n.eq_ignore_ascii_case("com.dukkangames.port")) {
            appdata.to_path_buf()
        } else {
            appdata.join("com.dukkangames.port")
        };
        candidates.push(port_dir.join("bridge-prefs.json"));
    }
    for src in candidates {
        if !src.is_file() || has_reparse_component_local(&src) {
            continue;
        }
        let raw = fs::read(&src)?;
        let stripped = raw.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&raw);
        let mut parsed: serde_json::Value = match serde_json::from_slice::<serde_json::Value>(stripped) {
            Ok(v) if v.is_object() => v,
            _ => continue,
        };
        if let Some(obj) = parsed.as_object_mut() {
            for key in SECRET_KEYS {
                obj.remove(*key);
            }
        }
        let out = serde_json::to_vec_pretty(&parsed)?;
        atomic_write_bytes(dest_path, &out)?;
        return Ok(true);
    }
    Ok(false)
}

const MAX_SETUP_CLEANUP_CANDIDATES: usize = 4;

fn cleanup_old_setup_binary_for(exe: &Path) {
    let suffixes = [".old", ".new", ".dl.part"];
    for suffix in suffixes.into_iter().take(MAX_SETUP_CLEANUP_CANDIDATES) {
        let mut s = exe.as_os_str().to_os_string();
        s.push(suffix);
        let p = PathBuf::from(s);
        if p.is_file() && !is_reparse_point_local(&p) {
            let _ = fs::remove_file(p);
        }
    }
}

/// Best-effort bounded off-UI-thread cleanup of leftover `.old` / staged setup binaries.
pub fn cleanup_old_setup_binary() {
    if let Ok(exe) = env::current_exe() {
        let _ = std::thread::Builder::new()
            .name("setup-cleanup".to_owned())
            .spawn(move || cleanup_old_setup_binary_for(&exe));
    }
}

pub async fn check_setup_update(
    client: &Client,
    github_api_base: &str,
    repo: &str,
    current_version: &str,
    public_key: &[u8; 32],
) -> Result<SetupSelfUpdateInfo> {
    let clean_repo = repo.trim();
    let allow_local_http = reqwest::Url::parse(github_api_base)
        .ok()
        .is_some_and(|u| u.scheme() == "http" && matches!(u.host_str(), Some("127.0.0.1" | "localhost")));
    let clean_current = current_version.trim().trim_start_matches(['v', 'V']);

    // Try CDN SHA256SUMS.txt + .sig first when hitting production GitHub API.
    if !allow_local_http && github_api_base.eq_ignore_ascii_case("https://api.github.com") {
        let cdn_res: Result<Option<SetupSelfUpdateInfo>> = async {
            let sums_bytes = fetch_bounded_bytes(
                client,
                LAUNCHER_SELF_UPDATE_SUMS_URL,
                MAX_CHECKSUMS_BYTES,
                Duration::from_secs(10),
                CHECKSUMS_NAME,
            )
            .await?;
            let sig_bytes = fetch_bounded_bytes(
                client,
                LAUNCHER_SELF_UPDATE_SIG_URL,
                MAX_SIGNATURE_BYTES,
                Duration::from_secs(10),
                CHECKSUMS_SIG_NAME,
            )
            .await?;
            verify_checksums_ed25519(&sums_bytes, &sig_bytes, public_key)?;
            let sums_text = std::str::from_utf8(&sums_bytes)?;
            let first_line = sums_text.lines().next().unwrap_or("").trim_end_matches('\r');
            let rest = first_line
                .strip_prefix("# DukkanGames Launcher ")
                .context("Missing launcher header in CDN SHA256SUMS.txt")?
                .trim();
            let (hdr_repo, hdr_tag) = rest
                .rsplit_once(' ')
                .context("Invalid launcher header in CDN SHA256SUMS.txt")?;
            ensure!(
                hdr_repo.trim().eq_ignore_ascii_case(clean_repo),
                "CDN SHA256SUMS repo mismatch"
            );
            let tag = hdr_tag.trim();
            let latest_clean = tag.trim_start_matches(['v', 'V']);
            let update_available = match (Version::parse(latest_clean), Version::parse(clean_current)) {
                (Ok(lat), Ok(cur)) => lat > cur,
                _ => false,
            };
            let release_url = format!("https://github.com/{clean_repo}/releases/tag/{tag}");
            if !update_available {
                return Ok(Some(SetupSelfUpdateInfo {
                    current_version: clean_current.to_owned(),
                    latest_version: latest_clean.to_owned(),
                    update_available: false,
                    release_url,
                    download_url: None,
                    expected_sha256: None,
                    verified_signature: true,
                }));
            }
            let expected_sha256 = extract_checksum_for_asset(sums_text, SETUP_ASSET_NAME)?;
            let dl_url = format!("https://cdn.dukkangames.com/downloads/{tag}/{SETUP_ASSET_NAME}");
            validate_asset_url(&dl_url, clean_repo, tag, SETUP_ASSET_NAME, false)?;
            Ok(Some(SetupSelfUpdateInfo {
                current_version: clean_current.to_owned(),
                latest_version: latest_clean.to_owned(),
                update_available: true,
                release_url,
                download_url: Some(dl_url),
                expected_sha256: Some(expected_sha256),
                verified_signature: true,
            }))
        }
        .await;
        if let Ok(Some(info)) = cdn_res {
            return Ok(info);
        }
    }

    let url = format!("{}/repos/{}/releases/latest", github_api_base.trim_end_matches('/'), clean_repo);

    let api_res: Result<GitHubReleaseApi> = async {
        client
            .get(&url)
            .header("User-Agent", format!("DukkanGamesLauncher/{SETUP_VERSION}"))
            .header("Accept", "application/vnd.github+json")
            .timeout(Duration::from_secs(12))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await
            .context("Parsing Setup release JSON")
    }
    .await;

    let release = match api_res {
        Ok(r) => r,
        Err(api_err) if !allow_local_http && github_api_base.eq_ignore_ascii_case("https://api.github.com") => {
            let latest_url = format!("https://github.com/{clean_repo}/releases/latest");
            let resp = client
                .get(&latest_url)
                .header("User-Agent", format!("DukkanGamesLauncher/{SETUP_VERSION}"))
                .timeout(Duration::from_secs(12))
                .send()
                .await
                .map_err(|_| api_err)?
                .error_for_status()?;
            let final_url = resp.url().as_str().to_owned();
            let tag_name = extract_tag_from_github_redirect(clean_repo, &final_url)
                .context("Parsing Setup release tag")?;
            let dl_base = format!("https://github.com/{clean_repo}/releases/download/{tag_name}");
            GitHubReleaseApi {
                tag_name,
                assets: vec![
                    GitHubAssetApi { name: SETUP_ASSET_NAME.to_owned(), browser_download_url: format!("{dl_base}/{SETUP_ASSET_NAME}"), size: 0 },
                    GitHubAssetApi { name: CHECKSUMS_NAME.to_owned(), browser_download_url: format!("{dl_base}/{CHECKSUMS_NAME}"), size: 0 },
                    GitHubAssetApi { name: CHECKSUMS_SIG_NAME.to_owned(), browser_download_url: format!("{dl_base}/{CHECKSUMS_SIG_NAME}"), size: 0 },
                ],
            }
        }
        Err(api_err) => return Err(api_err),
    };

    let clean_latest = release.tag_name.trim().trim_start_matches(['v', 'V']);
    let clean_current = current_version.trim().trim_start_matches(['v', 'V']);
    let update_available = match (Version::parse(clean_latest), Version::parse(clean_current)) {
        (Ok(lat), Ok(cur)) => lat > cur,
        _ => false,
    };
    let release_url = format!("https://github.com/{clean_repo}/releases/tag/{}", release.tag_name);
    if !update_available {
        return Ok(SetupSelfUpdateInfo {
            current_version: clean_current.to_owned(),
            latest_version: clean_latest.to_owned(),
            update_available: false,
            release_url,
            download_url: None,
            expected_sha256: None,
            verified_signature: false,
        });
    }

    let exe_asset = release.assets.iter().find(|a| a.name.eq_ignore_ascii_case(SETUP_ASSET_NAME));
    let sums_asset = release.assets.iter().find(|a| a.name.eq_ignore_ascii_case(CHECKSUMS_NAME));
    let sig_asset = release.assets.iter().find(|a| a.name.eq_ignore_ascii_case(CHECKSUMS_SIG_NAME));

    let (Some(exe_a), Some(sums_a), Some(sig_a)) = (exe_asset, sums_asset, sig_asset) else {
        return Ok(SetupSelfUpdateInfo {
            current_version: clean_current.to_owned(),
            latest_version: clean_latest.to_owned(),
            update_available: true,
            release_url,
            download_url: exe_asset.map(|a| a.browser_download_url.clone()),
            expected_sha256: None,
            verified_signature: false,
        });
    };

    validate_asset_url(&sums_a.browser_download_url, clean_repo, &release.tag_name, CHECKSUMS_NAME, allow_local_http)?;
    validate_asset_url(&sig_a.browser_download_url, clean_repo, &release.tag_name, CHECKSUMS_SIG_NAME, allow_local_http)?;
    validate_asset_url(&exe_a.browser_download_url, clean_repo, &release.tag_name, SETUP_ASSET_NAME, allow_local_http)?;

    let sums_bytes = fetch_bounded_bytes(client, &sums_a.browser_download_url, MAX_CHECKSUMS_BYTES, Duration::from_secs(12), CHECKSUMS_NAME).await?;
    let sig_bytes = fetch_bounded_bytes(client, &sig_a.browser_download_url, MAX_SIGNATURE_BYTES, Duration::from_secs(12), CHECKSUMS_SIG_NAME).await?;
    verify_checksums_ed25519(&sums_bytes, &sig_bytes, public_key)?;
    let sums_text = std::str::from_utf8(&sums_bytes)?;
    verify_checksums_header(sums_text, clean_repo, &release.tag_name)?;
    let expected_sha256 = extract_checksum_for_asset(sums_text, SETUP_ASSET_NAME)?;

    Ok(SetupSelfUpdateInfo {
        current_version: clean_current.to_owned(),
        latest_version: clean_latest.to_owned(),
        update_available: true,
        release_url,
        download_url: Some(exe_a.browser_download_url.clone()),
        expected_sha256: Some(expected_sha256),
        verified_signature: true,
    })
}

pub async fn install_setup_update<F>(
    client: &Client,
    info: &SetupSelfUpdateInfo,
    mut on_progress: F,
) -> Result<()>
where
    F: FnMut(&str, u64, u64),
{
    ensure!(info.verified_signature, "Setup update requires a verified Ed25519 signature");
    let dl_url = info.download_url.as_deref().context("Missing verified Setup download URL")?;
    let expected_sha = info.expected_sha256.as_deref().context("Missing verified Setup SHA-256")?;
    ensure!(
        expected_sha.len() == 64 && expected_sha.bytes().all(|b| b.is_ascii_hexdigit()),
        "Invalid expected Setup SHA-256"
    );
    let tag_with_v = if info.latest_version.starts_with(['v', 'V']) {
        info.latest_version.clone()
    } else {
        format!("v{}", info.latest_version)
    };
    validate_asset_url(dl_url, DEFAULT_SETUP_REPO, &tag_with_v, SETUP_ASSET_NAME, false)
        .or_else(|_| validate_asset_url(dl_url, DEFAULT_SETUP_REPO, &info.latest_version, SETUP_ASSET_NAME, false))?;

    let temp_dir = env::temp_dir().join("dukkangames-launcher-update");
    ensure!(
        !has_reparse_component_local(&temp_dir),
        "Refusing to stage update inside reparse-point path: {}",
        temp_dir.display()
    );
    fs::create_dir_all(&temp_dir).context("Creating temporary update directory")?;
    let sha_tag = &expected_sha[..16].to_ascii_lowercase();
    let installer_path = temp_dir.join(SETUP_ASSET_NAME);
    let part_path = temp_dir.join(format!("{SETUP_ASSET_NAME}.{sha_tag}.dl.part"));
    let relaunch_flag = temp_dir.join("relaunch.flag");
    for p in [&installer_path, &part_path, &relaunch_flag] {
        ensure!(
            !has_reparse_component_local(p),
            "Refusing to write through reparse-point update path: {}",
            p.display()
        );
    }

    let mut dl_candidates = vec![dl_url.to_owned()];
    if dl_url.starts_with("https://cdn.dukkangames.com/downloads/") {
        if !dl_candidates.contains(&LAUNCHER_SELF_UPDATE_URL.to_owned()) {
            dl_candidates.push(LAUNCHER_SELF_UPDATE_URL.to_owned());
        }
        let gh_fallback = format!(
            "https://github.com/{DEFAULT_SETUP_REPO}/releases/download/{tag_with_v}/{SETUP_ASSET_NAME}"
        );
        if !dl_candidates.contains(&gh_fallback) {
            dl_candidates.push(gh_fallback);
        }
    }
    let mut dl_ok = false;
    let mut last_dl_err = None;
    for candidate_url in &dl_candidates {
        match download_resumable_file(
            client,
            candidate_url,
            &part_path,
            None,
            Some(MAX_SETUP_EXE_BYTES),
            "downloading_setup",
            |p| {
                on_progress(&p.stage, p.bytes_downloaded, p.total_bytes);
            },
        )
        .await
        {
            Ok(()) => {
                dl_ok = true;
                break;
            }
            Err(err) => {
                let _ = fs::remove_file(&part_path);
                last_dl_err = Some(err);
            }
        }
    }
    if !dl_ok {
        return Err(last_dl_err.unwrap_or_else(|| anyhow!("Failed to download {SETUP_ASSET_NAME}")));
    }
    let actual_sha = sha256_file_hex(&part_path)?;
    if !actual_sha.eq_ignore_ascii_case(expected_sha) {
        let _ = fs::remove_file(&part_path);
        bail!("Downloaded {SETUP_ASSET_NAME} SHA-256 mismatch (expected {expected_sha}, got {actual_sha})");
    }
    let meta_len = fs::metadata(&part_path)?.len();
    ensure!(meta_len > 0 && meta_len <= MAX_SETUP_EXE_BYTES, "Setup executable size out of bounds");
    if installer_path.exists() {
        let _ = fs::remove_file(&installer_path);
    }
    fs::rename(&part_path, &installer_path)
        .with_context(|| format!("Staging {SETUP_ASSET_NAME} in {}", temp_dir.display()))?;
    fs::write(&relaunch_flag, b"1")
        .with_context(|| format!("Writing relaunch flag {}", relaunch_flag.display()))?;

    let wait_pid = std::process::id().to_string();
    #[cfg(windows)]
    let spawn_res = {
        use std::os::windows::process::CommandExt;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        std::process::Command::new(&installer_path)
            .args(["/S", "/WAITPID", &wait_pid])
            .creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP)
            .spawn()
    };
    #[cfg(not(windows))]
    let spawn_res = std::process::Command::new(&installer_path)
        .args(["/S", "/WAITPID", &wait_pid])
        .spawn();
    if let Err(err) = spawn_res {
        let _ = fs::remove_file(&relaunch_flag);
        return Err(err).with_context(|| format!("Launching {}", installer_path.display()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use zip::write::SimpleFileOptions;

    #[test]
    fn checksum_parser_and_config_roundtrip() {
        let sums = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa  dukkangames-port-win64.zip\n";
        let found = extract_checksum_for_asset(sums, PORT_ASSET_NAME).unwrap();
        assert_eq!(found, "a".repeat(64));

        let dir = tempfile::tempdir().unwrap();
        let cfg_path = dir.path().join("Port").join("config.json");
        let saved = save_port_config(&cfg_path, Some("ar-JO"), Some(r"D:\Games\Dukkan")).unwrap();
        assert_eq!(saved.language, "ar");
        assert_eq!(saved.game_path, r"D:\Games\Dukkan");

        // Updating only language preserves gamePath
        let saved2 = save_port_config(&cfg_path, Some("en"), None).unwrap();
        assert_eq!(saved2.language, "en");
        assert_eq!(saved2.game_path, r"D:\Games\Dukkan");
    }

    #[test]
    fn min_client_version_semver_gate_works() {
        assert!(!check_min_client_version("1.0.0", "1.0.0").unwrap().update_required);
        assert!(check_min_client_version("1.0.0", "1.1.0").unwrap().update_required);
        assert!(!check_min_client_version("1.2.0", "1.1.9").unwrap().update_required);
    }

    #[test]
    fn safe_extract_zip_rejects_zip_slip_traversal() {
        let dir = tempfile::tempdir().unwrap();
        let zip_path = dir.path().join("evil.zip");
        {
            let file = File::create(&zip_path).unwrap();
            let mut writer = zip::ZipWriter::new(file);
            writer
                .start_file("../escape.txt", SimpleFileOptions::default())
                .unwrap();
            writer.write_all(b"evil").unwrap();
            writer.finish().unwrap();
        }
        let dest = dir.path().join("out");
        let res = safe_extract_zip(&zip_path, &dest);
        assert!(res.is_err());
        assert!(!dir.path().join("escape.txt").exists());
    }

    #[test]
    fn safe_extract_zip_never_overwrites_saves_configs_or_mods_and_preserves_bom_config() {
        let dir = tempfile::tempdir().unwrap();
        let port = dir.path().join("Port");
        let save_file = port
            .join("data")
            .join("7952987A")
            .join("saves")
            .join("0009000000000001")
            .join("SARC0001~slot")
            .join("save.dat");
        fs::create_dir_all(save_file.parent().unwrap()).unwrap();
        fs::write(&save_file, b"untouched-save").unwrap();
        let receipt = port.join("activation-receipt.json");
        fs::write(&receipt, br#"{"codePrefix":"DKN-TEST"}"#).unwrap();
        let launcher_cfg = port.join("launcher-config.json");
        fs::write(
            &launcher_cfg,
            "\u{feff}{\"paths\":{\"dataDir\":\"G:\\\\CustomSaves\\\\data\"},\"launch\":{\"console\":\"series-x\"}}",
        )
        .unwrap();
        let mod_file = port.join("mods").join("GTA6_Arabic_Subs.asi");
        fs::create_dir_all(mod_file.parent().unwrap()).unwrap();
        fs::write(&mod_file, b"arabic-mod").unwrap();

        let mirror = dir.path().join("LocalMirrorBackups");
        let backups = backup_saves_before_setup_extract_with_mirror(&[port.join("data")], Some(&mirror)).unwrap();
        assert_eq!(backups.len(), 2);

        let zip_path = dir.path().join("port-update.zip");
        {
            let f = File::create(&zip_path).unwrap();
            let mut zw = zip::ZipWriter::new(f);
            let opts = SimpleFileOptions::default();
            for (name, bytes) in [
                ("DukkanGamesPort.exe", b"new-port".as_slice()),
                ("data/7952987A/saves/0009000000000001/SARC0001~slot/save.dat", b"WIPED".as_slice()),
                ("saves/slot.dat", b"WIPED".as_slice()),
                ("activation-receipt.json", b"WIPED".as_slice()),
                ("launcher-config.json", b"WIPED".as_slice()),
                ("mods/GTA6_Arabic_Subs.asi", b"WIPED".as_slice()),
            ] {
                zw.start_file(name, opts).unwrap();
                zw.write_all(bytes).unwrap();
            }
            zw.finish().unwrap();
        }

        safe_extract_zip(&zip_path, &port).unwrap();
        assert_eq!(fs::read(port.join("DukkanGamesPort.exe")).unwrap(), b"new-port");
        assert_eq!(fs::read(&save_file).unwrap(), b"untouched-save");
        assert_eq!(fs::read(&receipt).unwrap(), br#"{"codePrefix":"DKN-TEST"}"#);
        assert_eq!(fs::read(&mod_file).unwrap(), b"arabic-mod");

        write_port_portable_launcher_config(&port, Some(r"G:\GTA 6\Game Files")).unwrap();
        let cfg_after: serde_json::Value =
            serde_json::from_slice(&fs::read(&launcher_cfg).unwrap()).unwrap();
        assert_eq!(cfg_after["paths"]["dataDir"], r"G:\CustomSaves\data");
        assert_eq!(
            cfg_after["paths"]["cacheDir"],
            port.join("cache-v08").to_string_lossy().as_ref()
        );
        assert_eq!(cfg_after["launch"]["console"], "series-x");
    }

    #[test]
    fn write_port_portable_launcher_config_defaults_cache_v06_and_preserves_override() {
        let dir = tempfile::tempdir().unwrap();
        let port = dir.path().join("Port");
        fs::create_dir_all(&port).unwrap();

        // Fresh install without launcher-config.json -> writes cache-v08
        write_port_portable_launcher_config(&port, Some(r"G:\GTA 6\Game Files")).unwrap();
        let cfg_fresh: serde_json::Value =
            serde_json::from_slice(&fs::read(port.join("launcher-config.json")).unwrap()).unwrap();
        assert_eq!(
            cfg_fresh["paths"]["cacheDir"],
            port.join("cache-v08").to_string_lossy().as_ref()
        );

        // Empty/whitespace cacheDir -> writes cache-v08
        fs::write(
            port.join("launcher-config.json"),
            r#"{"paths":{"cacheDir":"   "}}"#,
        )
        .unwrap();
        write_port_portable_launcher_config(&port, Some(r"G:\GTA 6\Game Files")).unwrap();
        let cfg_empty: serde_json::Value =
            serde_json::from_slice(&fs::read(port.join("launcher-config.json")).unwrap()).unwrap();
        assert_eq!(
            cfg_empty["paths"]["cacheDir"],
            port.join("cache-v08").to_string_lossy().as_ref()
        );

        // Existing customer override -> preserved verbatim
        fs::write(
            port.join("launcher-config.json"),
            r#"{"paths":{"cacheDir":"D:\\CustomCache"}}"#,
        )
        .unwrap();
        write_port_portable_launcher_config(&port, Some(r"G:\GTA 6\Game Files")).unwrap();
        let cfg_override: serde_json::Value =
            serde_json::from_slice(&fs::read(port.join("launcher-config.json")).unwrap()).unwrap();
        assert_eq!(cfg_override["paths"]["cacheDir"], r"D:\CustomCache");
    }

    #[test]
    fn is_protected_user_path_protects_v24_paths_and_allows_engine_binaries() {
        for protected in [
            "cache-v06/shaders/shaders.data",
            "pipelines/created-pipelines.bin",
            "shaders/shaders.index",
            "dstorage/dstorage.dll",
            "dittosr/amd_fidelityfx_dx12.dll",
            "arabic_data/ar_strings_packed.bin",
            "bug-reports/dukkan-bug.zip",
            "mods/arabic_data/ar_strings_packed.bin",
            "mods/disabled/mod.dll",
            "options.ini",
            "env.ini",
            "controls.ini",
            "OPTIONS.INI",
            "Cache-V06/shaders/shaders.data",
        ] {
            assert!(
                is_protected_user_path(Path::new(protected)),
                "expected protected path: {protected}"
            );
        }

        for updatable in [
            "DukkanGamesEngine.exe",
            "DukkanGamesEngine-znver5.exe",
            "DukkanGamesPort.exe",
            "shader-replace/6_10/abc.compute.dxil",
            "subdir/options.ini",
        ] {
            assert!(
                !is_protected_user_path(Path::new(updatable)),
                "expected updatable (non-protected) path: {updatable}"
            );
        }
    }

    #[test]
    fn safe_extract_zip_preserves_v24_protected_files_and_updates_engine_and_shader_replace() {
        let dir = tempfile::tempdir().unwrap();
        let port = dir.path().join("Port");

        let protected_fixtures = [
            ("cache-v06/shaders/shaders.data", b"customer-cache-v06".as_slice()),
            ("mods/arabic_data/ar_strings_packed.bin", b"customer-arabic".as_slice()),
            ("mods/disabled/mod.dll", b"customer-disabled-mod".as_slice()),
            ("dittosr/amd_fidelityfx_dx12.dll", b"customer-dittosr".as_slice()),
            ("pipelines/blobs.data", b"customer-pipelines".as_slice()),
            ("shaders/shaders.index", b"customer-shaders".as_slice()),
            ("dstorage/dstorage.dll", b"customer-dstorage".as_slice()),
            ("arabic_data/ar_strings_packed.bin", b"customer-root-arabic".as_slice()),
            ("bug-reports/dukkan-bug.zip", b"customer-bug-report".as_slice()),
            ("options.ini", b"customer-options".as_slice()),
            ("env.ini", b"customer-env".as_slice()),
            ("controls.ini", b"customer-controls".as_slice()),
        ];

        for (rel, bytes) in protected_fixtures {
            let p = port.join(rel);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(&p, bytes).unwrap();
        }

        let updatable_fixtures = [
            ("DukkanGamesEngine.exe", b"new-engine-v061".as_slice()),
            ("DukkanGamesEngine-znver5.exe", b"new-engine-znver5".as_slice()),
            ("DukkanGamesPort.exe", b"new-port-v080".as_slice()),
            ("shader-replace/6_10/abc.compute.dxil", b"new-dxil".as_slice()),
        ];

        let zip_path = dir.path().join("port-v080.zip");
        {
            let f = File::create(&zip_path).unwrap();
            let mut zw = zip::ZipWriter::new(f);
            let opts = SimpleFileOptions::default();
            for (rel, _) in protected_fixtures {
                zw.start_file(rel, opts).unwrap();
                zw.write_all(b"OVERWRITTEN").unwrap();
            }
            for (rel, bytes) in updatable_fixtures {
                zw.start_file(rel, opts).unwrap();
                zw.write_all(bytes).unwrap();
            }
            zw.finish().unwrap();
        }

        safe_extract_zip(&zip_path, &port).unwrap();

        for (rel, expected) in protected_fixtures {
            assert_eq!(
                fs::read(port.join(rel)).unwrap(),
                expected,
                "protected file was modified during extraction: {rel}"
            );
        }
        for (rel, expected) in updatable_fixtures {
            assert_eq!(
                fs::read(port.join(rel)).unwrap(),
                expected,
                "updatable file was not extracted: {rel}"
            );
        }
    }

    #[test]
    fn safe_extract_zip_prunes_stale_shader_replace_when_absent_from_archive() {
        let dir = tempfile::tempdir().unwrap();
        let port = dir.path().join("port");
        let stale_file = port.join("shader-replace/6_10/stale-vodka.dxil");
        fs::create_dir_all(stale_file.parent().unwrap()).unwrap();
        fs::write(&stale_file, b"stale-dxil").unwrap();

        let protected_fixtures = [
            ("data/7952987A/saves/slot0.sav", b"save-data".as_slice()),
            ("launcher-config.json", br#"{"ok":true}"#.as_slice()),
            ("mods/sample.mod", b"mod-bytes".as_slice()),
            ("cache/pipeline.bin", b"old-cache".as_slice()),
            ("cache-v06/pipeline.bin", b"v06-cache".as_slice()),
        ];
        for (rel, content) in protected_fixtures {
            let p = port.join(rel);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, content).unwrap();
        }

        let zip_path = dir.path().join("update.zip");
        {
            let file = File::create(&zip_path).unwrap();
            let mut zip = zip::ZipWriter::new(file);
            let options = zip::write::SimpleFileOptions::default();
            zip.start_file("DukkanEngine.exe", options).unwrap();
            std::io::Write::write_all(&mut zip, b"new-exe").unwrap();
            zip.finish().unwrap();
        }

        safe_extract_zip(&zip_path, &port).unwrap();

        assert!(
            !stale_file.exists(),
            "stale shader-replace/6_10/stale-vodka.dxil should be removed"
        );
        assert!(
            !port.join("shader-replace").exists(),
            "stale shader-replace directory should be removed when absent from archive"
        );
        assert_eq!(fs::read(port.join("DukkanEngine.exe")).unwrap(), b"new-exe");
        for (rel, expected) in protected_fixtures {
            assert_eq!(
                fs::read(port.join(rel)).unwrap(),
                expected,
                "protected path was modified during extraction: {rel}"
            );
        }
    }

    #[test]
    fn github_redirect_tag_parser_binds_exact_repository() {
        assert_eq!(
            extract_tag_from_github_redirect(
                "Lhbsh12/dukkangames-port",
                "https://github.com/Lhbsh12/dukkangames-port/releases/tag/v0.2.0-dukkangames.1"
            )
            .as_deref(),
            Some("v0.2.0-dukkangames.1")
        );
        assert_eq!(
            extract_tag_from_github_redirect(
                "Lhbsh12/dukkangames-port",
                "https://github.com/Lhbsh12/dukkangames-port/releases/tag/v0.2.0_dukkangames.2"
            )
            .as_deref(),
            Some("v0.2.0_dukkangames.2")
        );
        assert_eq!(
            extract_tag_from_github_redirect(
                "Lhbsh12/dukkangames-port",
                "https://github.com/evil/repo/releases/tag/v9.9.9"
            ),
            None
        );
        assert_eq!(
            extract_tag_from_github_redirect("Lhbsh12/dukkangames-port", "https://github.com/Lhbsh12/دكّان"),
            None
        );
    }

    #[test]
    fn verifies_signed_header_and_pins_remote_github_asset_urls() {
        let valid = "# DukkanGames Port Lhbsh12/dukkangames-port v0.2.0-dukkangames.1\naaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa  dukkangames-port-win64.zip\n";
        verify_checksums_header(valid, "Lhbsh12/dukkangames-port", "v0.2.0-dukkangames.1").unwrap();
        verify_checksums_header(&valid.replace('\n', "\r\n"), "lhbsh12/dukkangames-port", "v0.2.0-dukkangames.1").unwrap();
        verify_checksums_header(
            "# Dukkan Port Lhbsh12/dukkan-port v0.1.1-dukkan.9\naaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa  dukkan-port-win64.zip\n",
            "Lhbsh12/dukkan-port",
            "v0.1.1-dukkan.9",
        )
        .unwrap();
        assert!(verify_checksums_header(valid, "Lhbsh12/dukkangames-port", "v0.2.0-dukkangames.2").is_err());
        assert!(verify_checksums_header(valid, "other/repo", "v0.2.0-dukkangames.1").is_err());

        let pinned = "https://github.com/Lhbsh12/dukkangames-port/releases/download/v0.2.0-dukkangames.1/dukkangames-port-win64.zip";
        validate_asset_url(pinned, "Lhbsh12/dukkangames-port", "v0.2.0-dukkangames.1", PORT_ASSET_NAME, false).unwrap();
        assert!(
            validate_asset_url(
                "https://evil.example.com/dukkangames-port-win64.zip",
                "Lhbsh12/dukkangames-port",
                "v0.2.0-dukkangames.1",
                PORT_ASSET_NAME,
                false
            )
            .is_err()
        );
        assert!(
            validate_asset_url(
                pinned,
                "Lhbsh12/dukkangames-port",
                "v0.2.0-dukkangames.2",
                PORT_ASSET_NAME,
                false
            )
            .is_err()
        );
    }

    #[test]
    fn load_saved_port_config_preserves_audio_muted() {
        let dir = tempfile::tempdir().unwrap();
        let primary = dir.path().join("Port").join("config.json");

        save_port_config_full(&primary, Some("ar"), Some(r"G:\GTA 6\Game Files"), Some(true)).unwrap();
        let loaded = load_saved_port_config_primary(&primary).unwrap();
        assert_eq!(loaded.language, "ar");
        assert_eq!(loaded.game_path, r"G:\GTA 6\Game Files");
        assert!(loaded.audio_muted);

        // Saving language later preserves existing gamePath and audioMuted
        save_port_config(&primary, Some("en"), None).unwrap();
        let merged = load_saved_port_config_primary(&primary).unwrap();
        assert_eq!(merged.language, "en");
        assert_eq!(merged.game_path, r"G:\GTA 6\Game Files");
        assert!(merged.audio_muted);

        // Launcher header signature check succeeds cleanly
        let sums = "# DukkanGames Launcher Lhbsh12/dukkangames-launcher v2.3.0\naaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa  DukkanGamesLauncher-Setup.exe\n";
        verify_checksums_header(sums, "Lhbsh12/dukkangames-launcher", "v2.3.0").unwrap();
    }

    #[tokio::test]
    async fn download_resumable_file_handles_416_when_expected_total_is_none() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let payload = b"0123456789abcdef".to_vec();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let payload_srv = payload.clone();
        let srv = tokio::spawn(async move {
            for _ in 0..4 {
                let Ok((mut s, _)) = listener.accept().await else { break };
                let p = payload_srv.clone();
                tokio::spawn(async move {
                    let mut buf = [0u8; 1024];
                    let n = s.read(&mut buf).await.unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    if req.contains("Range: bytes=") {
                        let header = format!(
                            "HTTP/1.1 416 Range Not Satisfiable\r\nContent-Range: bytes */{}\r\nContent-Length: 0\r\n\r\n",
                            p.len()
                        );
                        let _ = s.write_all(header.as_bytes()).await;
                    } else {
                        let header = format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n",
                            p.len()
                        );
                        let _ = s.write_all(header.as_bytes()).await;
                        let _ = s.write_all(&p).await;
                    }
                });
            }
        });

        let dir = tempfile::tempdir().unwrap();
        let url = format!("http://127.0.0.1:{port}/asset.zip");
        let client = Client::new();

        // Case 1: exact-size .part with expected_total = None -> accepts HTTP 416 bytes */len
        let exact_part = dir.path().join("exact.part");
        fs::write(&exact_part, &payload).unwrap();
        download_resumable_file(&client, &url, &exact_part, None, Some(MAX_SETUP_EXE_BYTES), "test", |_| {}).await.unwrap();
        assert_eq!(fs::read(&exact_part).unwrap(), payload);

        // Case 2: oversized/corrupt .part with expected_total = None -> clears .part and retries cleanly
        let over_part = dir.path().join("oversized.part");
        fs::write(&over_part, vec![b'z'; payload.len() + 10]).unwrap();
        download_resumable_file(&client, &url, &over_part, None, Some(MAX_SETUP_EXE_BYTES), "test", |_| {}).await.unwrap();
        assert_eq!(fs::read(&over_part).unwrap(), payload);

        srv.abort();
    }

    #[test]
    fn cfa_probe_accepts_writable_dir_and_rejects_nonexistent() {
        let dir = tempfile::tempdir().unwrap();
        assert!(probe_dir_writable(dir.path()));
        let missing = dir.path().join("does-not-exist");
        assert!(!probe_dir_writable(&missing));
    }

    #[test]
    fn cli_allowlist_accepts_valid_args_and_rejects_disallowed_or_unmarked() {
        let dir = tempfile::tempdir().unwrap();
        let port = dir.path().join("Port");
        fs::create_dir_all(&port).unwrap();

        // Missing port marker must be rejected.
        assert!(parse_cli_args(["--migrate-from", &port.to_string_lossy()]).is_err());

        // With valid Port marker, both allowed flags succeed.
        fs::write(port.join("launcher-config.json"), b"{}").unwrap();
        let parsed = parse_cli_args([
            "--migrate-from",
            &port.to_string_lossy(),
            "--wait-pid",
            "4242",
        ])
        .unwrap();
        assert_eq!(parsed.wait_pid, Some(4242));
        assert_eq!(parsed.migrate_from.unwrap(), fs::canonicalize(&port).unwrap());

        // Arbitrary flags, positional args, zero PID, and duplicates are rejected.
        assert!(parse_cli_args(["--exec", "calc.exe"]).is_err());
        assert!(parse_cli_args(["unexpected"]).is_err());
        assert!(parse_cli_args(["--wait-pid", "0"]).is_err());
        assert!(parse_cli_args(["--wait-pid", "abc"]).is_err());
        assert!(parse_cli_args(["--wait-pid", "1", "--wait-pid", "2"]).is_err());
    }

    #[test]
    fn cli_allowlist_accepts_mode_flags_and_combinations() {
        let qp = parse_cli_args(["--quick-play"]).unwrap();
        assert!(qp.quick_play);
        assert!(!qp.wizard);
        assert!(!qp.from_steam);

        let steam = parse_cli_args(["--quick-play", "--from-steam"]).unwrap();
        assert!(steam.quick_play);
        assert!(steam.from_steam);
        assert!(!steam.wizard);

        let wiz = parse_cli_args(["--wizard"]).unwrap();
        assert!(wiz.wizard);
        assert!(!wiz.quick_play);
        assert!(!wiz.from_steam);

        assert!(parse_cli_args(["--quick-play", "--unknown-flag"]).is_err());
    }

    #[test]
    fn pre_v3_backup_is_distinct_and_never_clobbers_classic_backup() {
        let dir = tempfile::tempdir().unwrap();
        let port = dir.path().join("Port");
        fs::create_dir_all(&port).unwrap();
        fs::write(port.join("launcher-config.json"), br#"{"v":2}"#).unwrap();

        let classic = dir.path().join("classic-backup");
        fs::create_dir_all(&classic).unwrap();
        fs::write(classic.join("launcher-config.json"), br#"{"classic":true}"#).unwrap();

        let backup = create_pre_v3_backup(&port, dir.path()).unwrap();
        assert_eq!(backup, dir.path().join("pre-v3-backup"));
        assert_eq!(
            fs::read(backup.join("launcher-config.json")).unwrap(),
            br#"{"v":2}"#
        );
        assert_eq!(
            fs::read(classic.join("launcher-config.json")).unwrap(),
            br#"{"classic":true}"#
        );
    }

    #[test]
    fn import_bridge_prefs_copies_cleanly_and_strips_secrets() {
        let dir = tempfile::tempdir().unwrap();
        let appdata = dir.path().join("AppData");
        let port_appdata = appdata.join("com.dukkangames.port");
        fs::create_dir_all(&port_appdata).unwrap();
        fs::write(
            port_appdata.join("bridge-prefs.json"),
            br#"{"theme":"dark","activationReceipt":"secret-val","token":"tok"}"#,
        )
        .unwrap();
        fs::write(port_appdata.join("activation-receipt.json"), br#"{"raw":"secret"}"#).unwrap();

        let dest = dir.path().join("dest").join("bridge-prefs.json");
        assert!(import_bridge_prefs(None, Some(&appdata), &dest).unwrap());
        let saved: serde_json::Value = serde_json::from_slice(&fs::read(&dest).unwrap()).unwrap();
        assert_eq!(saved["theme"], "dark");
        assert!(saved.get("activationReceipt").is_none());
        assert!(saved.get("token").is_none());
        assert!(port_appdata.join("activation-receipt.json").exists());
    }

    #[test]
    fn validate_asset_url_accepts_cdn_versioned_and_latest_and_rejects_query_or_userinfo() {
        assert!(validate_asset_url(
            "https://cdn.dukkangames.com/downloads/v3.0.0/DukkanGamesLauncher-Setup.exe",
            DEFAULT_SETUP_REPO,
            "v3.0.0",
            "DukkanGamesLauncher-Setup.exe",
            false,
        )
        .is_ok());
        assert!(validate_asset_url(
            "https://cdn.dukkangames.com/downloads/DukkanGamesLauncher-Setup.exe",
            DEFAULT_SETUP_REPO,
            "v3.0.0",
            "DukkanGamesLauncher-Setup.exe",
            false,
        )
        .is_ok());
        assert!(validate_asset_url(
            "https://cdn.dukkangames.com/downloads/v3.0.0/DukkanGamesLauncher-Setup.exe?token=1",
            DEFAULT_SETUP_REPO,
            "v3.0.0",
            "DukkanGamesLauncher-Setup.exe",
            false,
        )
        .is_err());
        assert!(validate_asset_url(
            "https://evil@cdn.dukkangames.com/downloads/v3.0.0/DukkanGamesLauncher-Setup.exe",
            DEFAULT_SETUP_REPO,
            "v3.0.0",
            "DukkanGamesLauncher-Setup.exe",
            false,
        )
        .is_err());
    }

    #[test]
    fn setup_latest_download_url_points_to_setup_installer() {
        assert!(SETUP_LATEST_DOWNLOAD_URL.ends_with("/DukkanGamesLauncher-Setup.exe"));
        assert_eq!(SETUP_LATEST_DOWNLOAD_URL, LAUNCHER_SELF_UPDATE_URL);
    }

    #[test]
    fn should_repair_shortcut_target_handles_all_cases() {
        let current = Path::new(r"C:\Users\Player\AppData\Local\DukkanGamesLauncher\DukkanGamesLauncher.exe");
        assert!(should_repair_shortcut_target("", false, current));
        assert!(should_repair_shortcut_target("   ", true, current));
        assert!(should_repair_shortcut_target(r"C:\Old\Missing.exe", false, current));
        assert!(should_repair_shortcut_target(r"G:\GTA 6\DukkanGames Port\DukkanGamesPort.exe", true, current));
        assert!(should_repair_shortcut_target(r"G:\GTA 6\DukkanGames Port\larp-launcher.exe", true, current));
        assert!(should_repair_shortcut_target(r"G:\GTA 6\DukkanPort.exe", true, current));
        assert!(should_repair_shortcut_target(r"C:\Program Files\OldDukkan\DukkanGamesLauncher.exe", false, current));
        assert!(should_repair_shortcut_target(r"C:\Program Files\OldDukkan\DukkanGamesLauncher.exe", true, current));
        assert!(should_repair_shortcut_target(&current.to_string_lossy(), false, current));
        assert!(!should_repair_shortcut_target(&current.to_string_lossy(), true, current));
        assert!(!should_repair_shortcut_target(r"C:\WINDOWS\System32\cmd.exe", true, current));
        assert!(!should_repair_shortcut_target(r#""C:\WINDOWS\System32\cmd.exe""#, true, current));
        assert!(should_repair_shortcut_target(r#""G:\GTA 6\DukkanGames Port\DukkanGamesPort.exe""#, true, current));
        assert!(!should_repair_shortcut_target(r"\\?\C:\Users\Player\AppData\Local\DukkanGamesLauncher\DukkanGamesLauncher.exe", true, current));
    }

    #[cfg(windows)]
    #[test]
    fn ensure_gta_quickplay_shortcut_in_dirs_roundtrips_arabic_path_and_propagates_errors() {
        use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, IPersistFile, STGM_READ};
        use windows::Win32::UI::Shell::{IShellLinkW, SLGP_RAWPATH, ShellLink};
        use windows::core::{Interface, PCWSTR};

        let _com = ComGuard::init().unwrap();
        let temp = tempfile::tempdir().unwrap();
        let arabic_root = temp.path().join("سطح المكتب تجريبي");
        let desk = arabic_root.join("Desktop");
        let progs = arabic_root.join("Programs");
        let app_dir = arabic_root.join("App");
        fs::create_dir_all(&desk).unwrap();
        fs::create_dir_all(&progs).unwrap();
        fs::create_dir_all(&app_dir).unwrap();

        let exe = app_dir.join("DukkanGamesLauncher.exe");
        let legacy_exe = app_dir.join("DukkanGamesPort.exe");
        fs::write(&exe, b"MZ-test").unwrap();
        fs::write(&legacy_exe, b"MZ-legacy").unwrap();
        let icon = ensure_game_icon_extracted(&app_dir).unwrap();

        let read_lnk = |lnk: &Path| -> (String, String, String, String) {
            let lnk_w = to_wide_null(lnk.as_os_str());
            let mut t_buf = vec![0u16; 4096];
            let mut a_buf = vec![0u16; 4096];
            let mut i_buf = vec![0u16; 4096];
            let mut d_buf = vec![0u16; 4096];
            let mut idx = 0i32;
            unsafe {
                let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).unwrap();
                let persist: IPersistFile = link.cast().unwrap();
                persist.Load(PCWSTR(lnk_w.as_ptr()), STGM_READ).unwrap();
                link.GetPath(&mut t_buf, std::ptr::null_mut(), SLGP_RAWPATH.0 as u32).unwrap();
                link.GetArguments(&mut a_buf).unwrap();
                link.GetIconLocation(&mut i_buf, &mut idx).unwrap();
                link.GetDescription(&mut d_buf).unwrap();
            }
            let s = |b: &[u16]| {
                let e = b.iter().position(|&c| c == 0).unwrap_or(b.len());
                String::from_utf16_lossy(&b[..e])
            };
            (s(&t_buf), s(&a_buf), s(&i_buf), s(&d_buf))
        };

        // 1. Creates missing Desktop & Start Menu shortcuts (not top-level Start Menu).
        let created = ensure_gta_quickplay_shortcut_in_dirs(Some(&desk), Some(&progs), &exe, &icon).unwrap();
        let desk_lnk = desk.join("Grand Theft Auto VI.lnk");
        let sm_lnk = progs.join("Dukkan Games").join("Grand Theft Auto VI.lnk");
        let top_lnk = progs.join("Grand Theft Auto VI.lnk");
        assert!(desk_lnk.is_file());
        assert!(sm_lnk.is_file());
        assert!(!top_lnk.exists());
        assert_eq!(created.len(), 2);

        let (t, a, i, d) = read_lnk(&desk_lnk);
        assert_eq!(t.to_lowercase(), exe.to_string_lossy().to_lowercase());
        assert_eq!(a, "--quick-play");
        assert_eq!(i.to_lowercase(), icon.to_string_lossy().to_lowercase());
        assert_eq!(d, "Grand Theft Auto VI");

        // 2. Preserves valid custom user shortcut on Desktop AND top-level Start Menu.
        let system_cmd = PathBuf::from(std::env::var("WINDIR").unwrap_or_else(|_| r"C:\Windows".into()))
            .join("System32")
            .join("cmd.exe");
        write_windows_shortcut_unicode(&desk_lnk, &system_cmd, "/k", &app_dir, "Custom", &system_cmd).unwrap();
        write_windows_shortcut_unicode(&top_lnk, &system_cmd, "/k", &app_dir, "CustomTop", &system_cmd).unwrap();
        let preserved = ensure_gta_quickplay_shortcut_in_dirs(Some(&desk), Some(&progs), &exe, &icon).unwrap();
        assert_eq!(preserved.len(), 2);
        assert_eq!(read_lnk(&desk_lnk).0.to_lowercase(), system_cmd.to_string_lossy().to_lowercase());
        assert_eq!(read_lnk(&top_lnk).0.to_lowercase(), system_cmd.to_string_lossy().to_lowercase());

        // 2b. Verbatim \\?\ prefix is stripped cleanly and %WINDIR% / unexpanded %VAR% custom shortcuts are preserved.
        let env_target = Path::new(r"%WINDIR%\System32\cmd.exe");
        write_windows_shortcut_unicode(&desk_lnk, env_target, "/k", &app_dir, "CustomEnv", env_target).unwrap();
        let _ = ensure_gta_quickplay_shortcut_in_dirs(Some(&desk), Some(&progs), &exe, &icon).unwrap();
        assert_eq!(read_lnk(&desk_lnk).0.to_ascii_lowercase(), r"%windir%\system32\cmd.exe");

        let unset_env_target = Path::new(r"%DKN_NONEXISTENT_CUSTOM_DIR%\MyGame.exe");
        write_windows_shortcut_unicode(&desk_lnk, unset_env_target, "/k", &app_dir, "CustomUnsetEnv", unset_env_target).unwrap();
        let saved_unset_raw = read_lnk(&desk_lnk).0.to_ascii_lowercase();
        assert!(saved_unset_raw.contains(r"%dkn_nonexistent_custom_dir%\mygame.exe"), "unexpected raw target: {saved_unset_raw}");
        let _ = ensure_gta_quickplay_shortcut_in_dirs(Some(&desk), Some(&progs), &exe, &icon).unwrap();
        assert_eq!(read_lnk(&desk_lnk).0.to_ascii_lowercase(), saved_unset_raw);
        assert!(!expand_env_vars_wide(r"%DKN_NONEXISTENT_CUSTOM_DIR%\MyGame.exe").1);
        assert!(expand_env_vars_wide(r"%WINDIR%\System32\cmd.exe").1);
        assert!(expand_env_vars_wide(r"C:\Apps\100% Real\game.exe").1);

        let unset_env_legacy = Path::new(r"%DKN_NONEXISTENT_CUSTOM_DIR%\DukkanGamesPort.exe");
        write_windows_shortcut_unicode(&desk_lnk, unset_env_legacy, "", &app_dir, "LegacyUnsetEnv", unset_env_legacy).unwrap();
        let _ = ensure_gta_quickplay_shortcut_in_dirs(Some(&desk), Some(&progs), &exe, &icon).unwrap();
        assert_eq!(read_lnk(&desk_lnk).0.to_lowercase(), exe.to_string_lossy().to_lowercase());

        let verbatim_exe = PathBuf::from(format!(r"\\?\{}", exe.to_string_lossy()));
        write_windows_shortcut_unicode(&desk_lnk, &verbatim_exe, "--quick-play", &app_dir, "Grand Theft Auto VI", &icon).unwrap();
        assert!(!read_lnk(&desk_lnk).0.starts_with(r"\\?\"));

        // 3. Repairs stale legacy DukkanGamesPort.exe shortcuts on both Desktop and top-level Start Menu.
        write_windows_shortcut_unicode(&desk_lnk, &legacy_exe, "", &app_dir, "Legacy", &legacy_exe).unwrap();
        write_windows_shortcut_unicode(&top_lnk, &legacy_exe, "", &app_dir, "LegacyTop", &legacy_exe).unwrap();
        let repaired = ensure_gta_quickplay_shortcut_in_dirs(Some(&desk), Some(&progs), &exe, &icon).unwrap();
        assert_eq!(repaired.len(), 3);
        assert_eq!(read_lnk(&desk_lnk).0.to_lowercase(), exe.to_string_lossy().to_lowercase());
        assert_eq!(read_lnk(&top_lnk).0.to_lowercase(), exe.to_string_lossy().to_lowercase());

        // 4. Propagates missing Desktop directory as Err.
        let missing_desk = arabic_root.join("does-not-exist-desktop");
        let err = ensure_gta_quickplay_shortcut_in_dirs(Some(&missing_desk), Some(&progs), &exe, &icon)
            .unwrap_err()
            .to_string();
        assert!(err.contains("Desktop directory missing or invalid"), "unexpected err: {err}");

        // 5. restore_previous_port_shortcuts_in_dirs repoints Desktop + Start Menu shortcuts
        // (including the existing top-level Start Menu shortcut pointing to DukkanGamesLauncher.exe)
        // cleanly back to DukkanGamesPort.exe with empty arguments.
        let restored = restore_previous_port_shortcuts_in_dirs(
            Some(&desk),
            Some(&progs),
            &legacy_exe,
            &icon,
        )
        .unwrap();
        assert_eq!(restored.len(), 3);
        let (rt, ra, ri, _rd) = read_lnk(&desk_lnk);
        assert_eq!(rt.to_lowercase(), legacy_exe.to_string_lossy().to_lowercase());
        assert_eq!(ra, "");
        assert_eq!(ri.to_lowercase(), icon.to_string_lossy().to_lowercase());
        let (smt, sma, _, _) = read_lnk(&sm_lnk);
        assert_eq!(smt.to_lowercase(), legacy_exe.to_string_lossy().to_lowercase());
        assert_eq!(sma, "");
        let (topt, topa, _, _) = read_lnk(&top_lnk);
        assert_eq!(topt.to_lowercase(), legacy_exe.to_string_lossy().to_lowercase());
        assert_eq!(topa, "");
    }

    #[cfg(windows)]
    #[test]
    fn restore_previous_port_shortcuts_rewrites_launcher_top_level_and_preserves_custom() {
        use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, IPersistFile, STGM_READ};
        use windows::Win32::UI::Shell::{IShellLinkW, SLGP_RAWPATH, ShellLink};
        use windows::core::{Interface, PCWSTR};

        let _com = ComGuard::init().unwrap();
        let temp = tempfile::tempdir().unwrap();
        let desk = temp.path().join("Desktop");
        let progs = temp.path().join("Programs");
        let app_dir = temp.path().join("App");
        fs::create_dir_all(&desk).unwrap();
        fs::create_dir_all(&progs).unwrap();
        fs::create_dir_all(&app_dir).unwrap();

        let launcher_exe = app_dir.join("DukkanGamesLauncher.exe");
        let port_exe = app_dir.join("DukkanGamesPort.exe");
        fs::write(&launcher_exe, b"MZ-v3").unwrap();
        fs::write(&port_exe, b"MZ-legacy").unwrap();
        let icon = ensure_game_icon_extracted(&app_dir).unwrap();

        let read_lnk = |lnk: &Path| -> (String, String) {
            let lnk_w = to_wide_null(lnk.as_os_str());
            let mut t_buf = vec![0u16; 4096];
            let mut a_buf = vec![0u16; 4096];
            unsafe {
                let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).unwrap();
                let persist: IPersistFile = link.cast().unwrap();
                persist.Load(PCWSTR(lnk_w.as_ptr()), STGM_READ).unwrap();
                link.GetPath(&mut t_buf, std::ptr::null_mut(), SLGP_RAWPATH.0 as u32).unwrap();
                link.GetArguments(&mut a_buf).unwrap();
            }
            let s = |b: &[u16]| {
                let e = b.iter().position(|&c| c == 0).unwrap_or(b.len());
                String::from_utf16_lossy(&b[..e])
            };
            (s(&t_buf), s(&a_buf))
        };

        let top_lnk = progs.join("Grand Theft Auto VI.lnk");

        // 1. When top-level Start Menu shortcut does not exist, rollback does not create it.
        let r1 = restore_previous_port_shortcuts_in_dirs(Some(&desk), Some(&progs), &port_exe, &icon).unwrap();
        assert_eq!(r1.len(), 2);
        assert!(!top_lnk.exists());

        // 2. When top-level Start Menu shortcut targets DukkanGamesLauncher.exe, rollback rewrites it.
        write_windows_shortcut_unicode(&top_lnk, &launcher_exe, "--quick-play", &app_dir, "GTA VI", &icon).unwrap();
        let r2 = restore_previous_port_shortcuts_in_dirs(Some(&desk), Some(&progs), &port_exe, &icon).unwrap();
        assert_eq!(r2.len(), 3);
        let (t2, a2) = read_lnk(&top_lnk);
        assert_eq!(t2.to_lowercase(), port_exe.to_string_lossy().to_lowercase());
        assert_eq!(a2, "");

        // 3. When top-level Start Menu shortcut targets an unrelated custom executable, rollback preserves it.
        let system_cmd = PathBuf::from(std::env::var("WINDIR").unwrap_or_else(|_| r"C:\Windows".into()))
            .join("System32")
            .join("cmd.exe");
        write_windows_shortcut_unicode(&top_lnk, &system_cmd, "/k echo custom", &app_dir, "Custom", &system_cmd).unwrap();
        let r3 = restore_previous_port_shortcuts_in_dirs(Some(&desk), Some(&progs), &port_exe, &icon).unwrap();
        assert_eq!(r3.len(), 2);
        let (t3, a3) = read_lnk(&top_lnk);
        assert_eq!(t3.to_lowercase(), system_cmd.to_string_lossy().to_lowercase());
        assert_eq!(a3, "/k echo custom");
    }
}
