use std::{
    env,
    fs::{self, File, OpenOptions},
    io::{Read, Seek, SeekFrom, Write},
    path::{Component, Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering as AtomicOrdering},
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
pub const DEFAULT_V1_TARGET_VERSION: &str = "1.0.0-dukkangames.1";
pub const DEFAULT_V1_FALLBACK_TAG: &str = "v1.0.0-dukkangames.1";
pub const MIN_COMPAT_PORT_VERSION: &str = "0.8.4";
pub const LEGACY_COMPAT_TAGS: &[&str] = &["v0.8.4-dukkangames.3", "v0.8.4-dukkangames.2"];
pub const PORT_ASSET_NAME: &str = "dukkangames-port-win64.zip";
pub const SETUP_ASSET_NAME: &str = "DukkanGamesLauncher.exe";
pub const CHECKSUMS_NAME: &str = "SHA256SUMS.txt";
pub const CHECKSUMS_SIG_NAME: &str = "SHA256SUMS.txt.sig";
pub const MAX_CHECKSUMS_BYTES: usize = 1024 * 1024; // 1 MB
pub const MAX_SIGNATURE_BYTES: usize = 64 * 1024; // 64 KB
pub const MAX_SETUP_EXE_BYTES: u64 = 128 * 1024 * 1024; // 128 MB
pub const SETUP_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const SETUP_LATEST_DOWNLOAD_URL: &str =
    "https://github.com/Lhbsh12/dukkangames-launcher/releases/latest/download/DukkanGamesLauncher.exe";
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

#[derive(Clone, Debug, Deserialize)]
struct GitHubReleaseApi {
    tag_name: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    assets: Vec<GitHubAssetApi>,
}

#[derive(Clone, Debug, Deserialize)]
struct GitHubAssetApi {
    name: String,
    browser_download_url: String,
    #[serde(default)]
    size: u64,
}

#[derive(Clone, Debug, Default)]
pub struct PortInstallOptions {
    /// `Some(true)` selects newest stable `v1.0+`; `Some(false)` selects newest `< v1.0` compatibility release (`v0.8.4`); `None` uses `releases/latest`.
    pub prefer_v1: Option<bool>,
    /// Blocks upgrading an existing `< v1.0` installation to `v1.0+` unless ReBAR is verified eligible.
    pub enforce_rebar_for_v1_upgrade: bool,
    /// Optional ReBAR override for deterministic tests.
    pub rebar_override: Option<crate::preflight::RebarStatus>,
    /// Optional minimum port version floor from the activation/release metadata.
    pub min_port_version: Option<String>,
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

fn dir_has_any_file(dir: &Path) -> bool {
    if !dir.is_dir() {
        return false;
    }
    let mut stack = vec![dir.to_path_buf()];
    while let Some(cur) = stack.pop() {
        let Ok(entries) = fs::read_dir(&cur) else {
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

fn has_saved_game_data(data_dir: &Path) -> bool {
    if data_dir.as_os_str().is_empty() {
        return false;
    }
    let title_dir = data_dir.join("7952987A");
    dir_has_any_file(&title_dir.join("saves"))
        || dir_has_any_file(&title_dir.join("save-profiles"))
        || dir_has_any_file(&title_dir.join("storage"))
}

fn collect_zip_entries_recursive(
    zip_prefix: &str,
    root: &Path,
    dir: &Path,
    out: &mut Vec<(String, PathBuf)>,
) -> Result<()> {
    if !dir.is_dir() {
        return Ok(());
    }
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let ft = entry.file_type()?;
        if ft.is_dir() {
            collect_zip_entries_recursive(zip_prefix, root, &path, out)?;
        } else if ft.is_file() {
            let rel = path
                .strip_prefix(root)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/");
            out.push((format!("{zip_prefix}/{rel}"), path));
        }
    }
    Ok(())
}

fn write_saves_zip(title_dir: &Path, dest_zip: &Path) -> Result<usize> {
    let mut files = Vec::new();
    for (folder, dir) in [
        ("saves", title_dir.join("saves")),
        ("save-profiles", title_dir.join("save-profiles")),
        ("storage", title_dir.join("storage")),
    ] {
        collect_zip_entries_recursive(folder, &dir, &dir, &mut files)?;
    }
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

        let title_dir = raw.join("7952987A");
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
        if write_saves_zip(&title_dir, &local_zip)? == 0 {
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

fn migrate_cache_dir_leaf(raw: &Path, target_is_v1: bool) -> Option<PathBuf> {
    let leaf = raw.file_name()?.to_str()?;
    let should_migrate = if target_is_v1 {
        leaf.eq_ignore_ascii_case("cache")
            || leaf.eq_ignore_ascii_case("cache-v06")
            || leaf.eq_ignore_ascii_case("cache-v07")
            || leaf.eq_ignore_ascii_case("cache-v08")
    } else {
        leaf.eq_ignore_ascii_case("cache")
            || leaf.eq_ignore_ascii_case("cache-native")
            || leaf.eq_ignore_ascii_case("cache-v07")
            || leaf.eq_ignore_ascii_case("cache-v08")
    };
    if !should_migrate {
        return None;
    }
    let target_leaf = if target_is_v1 {
        "cache-native"
    } else {
        "cache-v06"
    };
    if let Some(parent) = raw.parent()
        && !parent.as_os_str().is_empty()
    {
        Some(parent.join(target_leaf))
    } else {
        Some(PathBuf::from(target_leaf))
    }
}

pub fn write_port_portable_launcher_config(
    install_dir: &Path,
    game_path: Option<&str>,
    target_is_v1: bool,
) -> Result<()> {
    let Some(gpath) = game_path.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(());
    };
    let cfg_file = install_dir.join("launcher-config.json");
    let had_existing_config = cfg_file.is_file();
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
    let default_cache_dir = install_dir.join(if target_is_v1 {
        "cache-native"
    } else {
        "cache-v06"
    });
    let paths_val = obj
        .entry("paths")
        .or_insert_with(|| serde_json::json!({}));
    if !paths_val.is_object() {
        *paths_val = serde_json::json!({});
    }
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
        let existing_cache_dir = paths_obj
            .get("cacheDir")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty());
        match existing_cache_dir {
            None => {
                paths_obj.insert(
                    "cacheDir".to_owned(),
                    serde_json::Value::String(default_cache_dir.to_string_lossy().into_owned()),
                );
            }
            Some(raw_cache) => {
                if let Some(migrated) = migrate_cache_dir_leaf(Path::new(raw_cache), target_is_v1) {
                    paths_obj.insert(
                        "cacheDir".to_owned(),
                        serde_json::Value::String(migrated.to_string_lossy().into_owned()),
                    );
                }
            }
        }
    }
    if target_is_v1 {
        let has_bindings = install_dir.join("bindings.ini").is_file()
            || Path::new(gpath).join("bindings.ini").is_file();
        let default_controls_mode = if had_existing_config || has_bindings {
            "classic"
        } else {
            "jf_native"
        };
        let launch_val = obj
            .entry("launch")
            .or_insert_with(|| serde_json::json!({}));
        if !launch_val.is_object() {
            *launch_val = serde_json::json!({});
        }
        if let Some(launch_obj) = launch_val.as_object_mut() {
            let needs_controls = launch_obj
                .get("pcControlsMode")
                .and_then(|v| v.as_str())
                .is_none_or(|s| s.trim().is_empty());
            if needs_controls {
                launch_obj.insert(
                    "pcControlsMode".to_owned(),
                    serde_json::Value::String(default_controls_mode.to_owned()),
                );
            }
        }
    }
    obj.entry("simpleMode").or_insert(serde_json::Value::Bool(true));
    let mut encoded = serde_json::to_vec_pretty(&root)?;
    encoded.push(b'\n');
    atomic_write_bytes(&cfg_file, &encoded)?;
    Ok(())
}

fn has_existing_valid_portable_config(install_dir: &Path) -> bool {
    let Ok(bytes) = fs::read(install_dir.join("launcher-config.json")) else {
        return false;
    };
    let trimmed = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes);
    let Ok(root) = serde_json::from_slice::<serde_json::Value>(trimmed) else {
        return false;
    };
    root.get("paths")
        .and_then(|p| p.get("gameDir"))
        .and_then(|v| v.as_str())
        .is_some_and(|s| !s.trim().is_empty())
}

/// Prepares config and resolves the installed Port executable before launching.
/// When `preserve_existing_portable_config` is true (e.g. user clicked "Stay on Current Version"
/// in the v1.0 Upgrade Bridge modal), an existing valid `launcher-config.json` is left untouched
/// byte-for-byte so v0.8.4 settings, custom paths, and shaders are never altered.
pub fn prepare_port_launch_config(
    config_path: &Path,
    install_dir: &Path,
    language: &str,
    game_path: Option<&str>,
    preserve_existing_portable_config: bool,
) -> Result<PathBuf> {
    let gpath = game_path.map(str::trim).filter(|s| !s.is_empty());
    save_port_config(config_path, Some(language), gpath)?;
    if !preserve_existing_portable_config || !has_existing_valid_portable_config(install_dir) {
        let target_is_v1 = detect_installed_port_version(install_dir)
            .as_deref()
            .and_then(parse_port_major_minor_patch)
            .is_some_and(|(maj, _, _)| maj >= 1);
        let _ = write_port_portable_launcher_config(install_dir, gpath, target_is_v1);
    }
    detect_installed_port(install_dir).ok_or_else(|| {
        if language.eq_ignore_ascii_case("ar") {
            anyhow!(
                "لم يتم العثور على مشغّل دكّان الألعاب بورت في مجلد التثبيت. ارجع للخطوة 5 لإعادة التثبيت."
            )
        } else {
            anyhow!(
                "DukkanGames Port launcher was not found in the install folder. Re-run Step 5 first."
            )
        }
    })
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

/// Validates a resolved/installed Port release tag against `min_port_version`.
/// When Compatibility Mode (`want_v1 == false`) intentionally selects a `< v1.0` build (such as
/// `v0.8.4-dukkangames.3` on a non-ReBAR PC), a `>= 1.0` manifest minimum applies to Engine v1
/// only and clamps to `MIN_COMPAT_PORT_VERSION` (`0.8.4`) so Compatibility Edition installs succeed.
pub fn validate_installed_port_minimum(
    installed_tag: &str,
    min_port_version: Option<&str>,
    want_v1: bool,
) -> Result<()> {
    let Some(min_ver) = min_port_version.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(());
    };
    let effective_min = if !want_v1
        && parse_port_major_minor_patch(min_ver).is_some_and(|(maj, _, _)| maj >= 1)
    {
        MIN_COMPAT_PORT_VERSION
    } else {
        min_ver
    };
    if let Ok(false) = port_tag_meets_minimum(installed_tag, effective_min) {
        bail!(
            "Latest published DukkanGames Port release {} is still below minimum supported version {}. Please retry in a few minutes.",
            installed_tag,
            effective_min
        );
    }
    Ok(())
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
    let pinned_ok = url_str
        .strip_prefix("https://github.com/")
        .and_then(|path| path.strip_suffix(&format!("/releases/download/{tag}/{asset_name}")))
        .is_some_and(|owner_project| owner_project.eq_ignore_ascii_case(repo));
    ensure!(
        pinned_ok,
        "Refusing unpinned release asset URL for {asset_name}: {url_str}"
    );
    Ok(())
}

async fn download_resumable_file<F>(
    client: &Client,
    url: &str,
    part_path: &Path,
    expected_total: Option<u64>,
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
    if let Some(total) = expected_total {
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
            let mut f = OpenOptions::new().create(true).append(true).open(part_path)?;
            f.seek(SeekFrom::End(0))?;
            let remaining = resp.content_length().unwrap_or(0);
            let total = expected_total.unwrap_or_else(|| existing.saturating_add(remaining));
            (f, existing, total)
        } else if status.is_success() {
            let f = OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .open(part_path)?;
            let total = resp.content_length().or(expected_total).unwrap_or(0);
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
            file.write_all(&chunk)?;
            written = written.saturating_add(chunk.len() as u64);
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
    let mut parts = rel.components();
    let Some(std::path::Component::Normal(first)) = parts.next() else {
        return true;
    };
    let top = first.to_string_lossy().to_ascii_lowercase();
    let mut rest = Vec::new();
    for part in parts {
        match part {
            std::path::Component::Normal(p) => rest.push(p.to_string_lossy().to_ascii_lowercase()),
            _ => return true,
        }
    }
    if top == "native" {
        if rest.is_empty() {
            return true;
        }
        let norm = format!("native/{}", rest.join("/"));
        return !matches!(
            norm.as_str(),
            "native/tequila_native.dll"
                | "native/tequila-native.exe"
                | "native/d3d12/d3d12core.dll"
        );
    }
    let is_single = rest.is_empty();
    if matches!(
        top.as_str(),
        "data"
            | "saves"
            | "save-profiles"
            | "save-backups"
            | "savesvault"
            | "storage"
            | "profiles"
            | "classic-backup"
            | "previous-update-backup"
            | "pre-v3-backup"
            | "7952987a"
            | "cache"
            | "cache-native"
            | "cache-classic"
            | "cache-v06"
            | "cache-v07"
            | "cache-v08"
            | "native-controls"
            | "pipelines"
            | "shaders"
            | "logs"
            | "mods"
            | "arabic_data"
            | "bug-reports"
            | "webview"
            | "dlss"
            | "dlss-int8"
            | "fsr"
            | "xess"
            | "mfg"
            | "streamline"
            | "d3d12"
            | "dstorage"
            | "dittosr"
    ) {
        return true;
    }
    is_single
        && matches!(
            top.as_str(),
            "launcher-config.json"
                | "shader-prep-receipt.json"
                | "shader-prep-receipt-classic.json"
                | "shader-prep-receipt-classic.json.part"
                | "shader-prep-receipt-v07.json"
                | "shader-prep-receipt-v08.json"
                | "lmb.toml"
                | "experimental.flag"
                | "config.json"
                | "activation-receipt.json"
                | "game-icon.ico"
                | "achievements.json"
                | "settings.ini"
                | "bindings.ini"
                | "options.ini"
                | "env.ini"
                | "controls.ini"
                | "usermappings.json"
                | "mappings.json"
                | "controller-mappings.json"
                | "input-mappings.json"
                | "gamecontrollerdb.txt"
                | "keybinds.ini"
                | "rtx40mfg-ui.ini"
                | "truekeys.ini"
                | "dinput8.ini"
                | "xinput.ini"
                | "mod-order.txt"
                | "all-off.txt"
        )
}

pub fn safe_extract_zip(zip_path: &Path, dest_dir: &Path) -> Result<Vec<PathBuf>> {
    fs::create_dir_all(dest_dir)?;
    let stale_shader_replace = dest_dir.join("shader-replace");
    match fs::remove_dir_all(&stale_shader_replace) {
        Ok(()) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => {
            return Err(err).with_context(|| {
                format!(
                    "Removing stale shader-replace directory: {}",
                    stale_shader_replace.display()
                )
            });
        }
    }
    let file = File::open(zip_path)?;
    let mut archive = ZipArchive::new(file).context("Opening ZIP archive")?;
    let mut extracted = Vec::with_capacity(archive.len());

    for i in 0..archive.len() {
        let mut entry = archive.by_index(i)?;
        if entry.unix_mode().is_some_and(|mode| (mode & 0o170000) == 0o120000) {
            continue;
        }
        let enclosed = entry
            .enclosed_name()
            .ok_or_else(|| anyhow!("ZIP archive contains unsafe traversal path: {}", entry.name()))?;
        if enclosed
            .components()
            .any(|c| matches!(c, std::path::Component::Normal(p) if p.to_string_lossy().contains(':') || p.to_string_lossy().ends_with([' ', '.'])))
        {
            continue;
        }
        if is_protected_user_path(&enclosed) {
            continue;
        }
        let out_path = dest_dir.join(&enclosed);
        if entry.is_dir() {
            fs::create_dir_all(&out_path)?;
            continue;
        }
        if let Some(parent) = out_path.parent() {
            fs::create_dir_all(parent)?;
        }
        let parent_dir = out_path.parent().unwrap_or(dest_dir);
        let mut tmp = tempfile::Builder::new()
            .prefix(".tmp-extract-")
            .tempfile_in(parent_dir)
            .with_context(|| format!("Creating temp extract file for {}", out_path.display()))?;
        std::io::copy(&mut entry, &mut tmp)?;
        tmp.flush()?;
        match tmp.persist(&out_path) {
            Ok(_) => {}
            Err(persist_err) => {
                // On Windows, a running .exe cannot be overwritten directly, but it CAN be renamed to .old!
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
                    bail!(
                        "Could not update DukkanGames Port because its launcher files are currently open. Close DukkanGames Port first and try again."
                    );
                }
            }
        }
        extracted.push(out_path);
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

fn is_legacy_port_exe_name(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "larp-launcher.exe" | "dukkanport.exe" | "dukkangameslauncher.exe"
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
    if basename.eq_ignore_ascii_case("dukkangamesport.exe") && norm_target != norm_current {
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
fn read_windows_shortcut_details_unicode(lnk_path: &Path) -> Result<(String, String, String, i32)> {
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, CoCreateInstance, IPersistFile, STGM_READ,
    };
    use windows::Win32::UI::Shell::{IShellLinkW, SLGP_RAWPATH, ShellLink};
    use windows::core::{Interface, PCWSTR};

    let lnk_w = to_wide_null(lnk_path.as_os_str());
    let mut path_buf = vec![0u16; 32_768];
    let mut args_buf = vec![0u16; 4_096];
    let mut icon_buf = vec![0u16; 32_768];
    let mut icon_idx: i32 = 0;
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
        link.GetArguments(&mut args_buf)
            .with_context(|| format!("Reading Arguments from {}", lnk_path.display()))?;
        link.GetIconLocation(&mut icon_buf, &mut icon_idx)
            .with_context(|| format!("Reading IconLocation from {}", lnk_path.display()))?;
    }
    let slice_str = |buf: &[u16]| {
        let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        String::from_utf16_lossy(&buf[..end])
    };
    Ok((
        slice_str(&path_buf),
        slice_str(&args_buf),
        slice_str(&icon_buf),
        icon_idx,
    ))
}

#[cfg(windows)]
fn read_windows_shortcut_target_unicode(lnk_path: &Path) -> Result<String> {
    read_windows_shortcut_details_unicode(lnk_path).map(|(target, _, _, _)| target)
}

pub fn should_repair_shortcut_entry(
    target_path: &str,
    args: &str,
    icon_path: &str,
    icon_index: i32,
    target_exists: bool,
    current_exe: &Path,
    expected_args: &str,
    expected_icon: &Path,
    expected_icon_index: i32,
) -> bool {
    if should_repair_shortcut_target(target_path, target_exists, current_exe) {
        return true;
    }
    if args.trim() != expected_args.trim() {
        return true;
    }
    if icon_index != expected_icon_index {
        return true;
    }
    let norm_icon = normalize_shortcut_path(icon_path);
    let norm_expected_icon = normalize_shortcut_path(&expected_icon.to_string_lossy());
    norm_icon.is_empty() || norm_icon != norm_expected_icon
}

/// Extracts the bundled GTA 6 game icon atomically into `dest_dir/game-icon.ico` if missing or changed in size.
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

#[cfg(windows)]
fn remove_legacy_port_shortcuts(dir: &Path) {
    for legacy_name in ["Dukkan Port.lnk", "Grand Theft Auto VI.lnk"] {
        let legacy_lnk = dir.join(legacy_name);
        if legacy_lnk.is_file() {
            let _ = fs::remove_file(legacy_lnk);
        }
    }
}

#[cfg(windows)]
fn create_windows_shortcuts_in_dirs(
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
        Some(p) => Some(p.to_path_buf()),
        None => known_folder_path(&FOLDERID_Desktop).ok(),
    };
    let progs = match programs_override {
        Some(p) => Some(p.to_path_buf()),
        None => known_folder_path(&FOLDERID_Programs).ok(),
    };

    let should_rewrite = |lnk: &Path, expected_args: &str, expected_icon: &Path| -> bool {
        if !lnk.is_file() {
            return true;
        }
        match read_windows_shortcut_details_unicode(lnk) {
            Ok((raw_target, raw_args, raw_icon, icon_idx)) => {
                let (expanded_target, expand_ok) = expand_env_vars_wide(&raw_target);
                let (expanded_icon, icon_expand_ok) = expand_env_vars_wide(&raw_icon);
                let clean = expanded_target.trim().trim_matches('"');
                let exists = if expand_ok {
                    !clean.is_empty() && Path::new(clean).is_file()
                } else {
                    true
                };
                if !icon_expand_ok {
                    return true;
                }
                should_repair_shortcut_entry(
                    &expanded_target,
                    &raw_args,
                    &expanded_icon,
                    icon_idx,
                    exists,
                    launcher_exe,
                    expected_args,
                    expected_icon,
                    0,
                )
            }
            Err(_) => fs::metadata(lnk).is_ok_and(|m| m.len() == 0),
        }
    };

    let ensure_pair_in_dir = |dir: &Path, confirmed: &mut Vec<String>| -> Result<()> {
        remove_legacy_port_shortcuts(dir);

        let specs = [
            (
                "Grand Theft Auto 6.lnk",
                "--quick-play",
                "Grand Theft Auto 6 (DukkanGames Port)",
                effective_icon,
            ),
            (
                "DukkanGames Port.lnk",
                "",
                "DukkanGames Port",
                launcher_exe,
            ),
        ];

        for (file_name, args, desc, ico) in specs {
            let lnk = dir.join(file_name);
            if should_rewrite(&lnk, args, ico) {
                write_windows_shortcut_unicode(&lnk, launcher_exe, args, work_dir, desc, ico)?;
            }
            if lnk.is_file() {
                confirmed.push(lnk.to_string_lossy().into_owned());
            }
        }
        Ok(())
    };

    let mut confirmed = Vec::new();
    if let Some(desk_dir) = desk.filter(|d| d.is_dir()) {
        ensure_pair_in_dir(&desk_dir, &mut confirmed)?;
    }

    if let Some(progs_dir) = progs.filter(|p| p.is_dir()) {
        let sm_dir = progs_dir.join("Dukkan Games");
        fs::create_dir_all(&sm_dir)?;
        ensure_pair_in_dir(&sm_dir, &mut confirmed)?;
    }

    ensure!(
        !confirmed.is_empty(),
        "Could not resolve Desktop or Start Menu folders"
    );
    Ok(confirmed)
}

#[cfg(windows)]
pub fn create_windows_shortcuts(launcher_exe: &Path) -> Result<Vec<String>> {
    let work_dir = launcher_exe.parent().unwrap_or_else(|| Path::new("."));
    let icon_path = ensure_game_icon_extracted(work_dir).unwrap_or_else(|_| launcher_exe.to_path_buf());
    create_windows_shortcuts_in_dirs(None, None, launcher_exe, &icon_path)
}

#[cfg(not(windows))]
pub fn create_windows_shortcuts(_launcher_exe: &Path) -> Result<Vec<String>> {
    Ok(Vec::new())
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

fn release_has_required_port_assets(rel: &GitHubReleaseApi) -> bool {
    rel.assets
        .iter()
        .any(|a| a.name.eq_ignore_ascii_case(PORT_ASSET_NAME))
        && rel
            .assets
            .iter()
            .any(|a| a.name.eq_ignore_ascii_case(CHECKSUMS_NAME))
        && rel
            .assets
            .iter()
            .any(|a| a.name.eq_ignore_ascii_case(CHECKSUMS_SIG_NAME))
}

fn is_experimental_port_tag(tag: &str) -> bool {
    let lower = tag.trim().to_ascii_lowercase();
    lower.contains("-exp.") || lower.ends_with("-exp")
}

fn port_tag_sort_key(tag: &str) -> Option<(u64, u64, u64, u64)> {
    let (maj, min, pat) = parse_port_major_minor_patch(tag)?;
    let lower = tag.trim().to_ascii_lowercase();
    let rev = lower
        .split("-dukkangames.")
        .nth(1)
        .and_then(|s| s.split(['-', '+']).next())
        .and_then(|n| n.parse::<u64>().ok())
        .unwrap_or(0);
    Some((maj, min, pat, rev))
}

fn select_target_port_release(
    releases: Vec<GitHubReleaseApi>,
    want_v1: bool,
) -> Option<GitHubReleaseApi> {
    releases
        .into_iter()
        .filter(|rel| !rel.draft && !rel.prerelease && !is_experimental_port_tag(&rel.tag_name))
        .filter(release_has_required_port_assets)
        .filter_map(|rel| {
            let key = port_tag_sort_key(&rel.tag_name)?;
            let matches_track = if want_v1 { key.0 >= 1 } else { key.0 < 1 };
            matches_track.then_some((key, rel))
        })
        .max_by_key(|(key, _)| *key)
        .map(|(_, rel)| rel)
}

fn pinned_port_release_for_tag(repo: &str, tag_name: &str) -> GitHubReleaseApi {
    let dl_base = format!("https://github.com/{repo}/releases/download/{tag_name}");
    GitHubReleaseApi {
        tag_name: tag_name.to_owned(),
        draft: false,
        prerelease: false,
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
    Ok(pinned_port_release_for_tag(repo, &tag_name))
}

async fn verify_pinned_release_tag_exists(
    client: &Client,
    repo: &str,
    tag_name: &str,
) -> Option<GitHubReleaseApi> {
    let rel = pinned_port_release_for_tag(repo, tag_name);
    let sums_url = format!("https://github.com/{repo}/releases/download/{tag_name}/{CHECKSUMS_NAME}");
    // Use GET (not HEAD) because GitHub's signed S3/Azure release-asset redirects can reject HEAD with 403/405.
    let ok = client
        .get(&sums_url)
        .header("User-Agent", format!("DukkanGamesLauncher/{SETUP_VERSION}"))
        .header("Range", "bytes=0-63")
        .timeout(Duration::from_secs(12))
        .send()
        .await
        .is_ok_and(|r| r.status().is_success() || r.status().as_u16() == 206);
    ok.then_some(rel)
}

async fn resolve_port_release(
    client: &Client,
    github_api_base: &str,
    clean_repo: &str,
    allow_local_http: bool,
    prefer_v1: Option<bool>,
) -> Result<GitHubReleaseApi> {
    let api_trimmed = github_api_base.trim_end_matches('/');
    let is_public_github = !allow_local_http && github_api_base.eq_ignore_ascii_case("https://api.github.com");

    if let Some(want_v1) = prefer_v1 {
        let list_url = format!("{api_trimmed}/repos/{clean_repo}/releases?per_page=30");
        if let Ok(resp) = client
            .get(&list_url)
            .header("User-Agent", format!("DukkanGamesLauncher/{SETUP_VERSION}"))
            .header("Accept", "application/vnd.github+json")
            .timeout(Duration::from_secs(20))
            .send()
            .await
            && let Ok(ok_resp) = resp.error_for_status()
            && let Ok(releases) = ok_resp.json::<Vec<GitHubReleaseApi>>().await
            && let Some(selected) = select_target_port_release(releases, want_v1)
        {
            return Ok(selected);
        }

        if is_public_github {
            if want_v1 {
                if let Ok(latest) = resolve_release_via_github_redirect(client, clean_repo).await
                    && parse_port_major_minor_patch(&latest.tag_name).is_some_and(|(m, _, _)| m >= 1)
                    && !is_experimental_port_tag(&latest.tag_name)
                {
                    return Ok(latest);
                }
                if let Some(pinned) =
                    verify_pinned_release_tag_exists(client, clean_repo, DEFAULT_V1_FALLBACK_TAG).await
                {
                    return Ok(pinned);
                }
            } else {
                for compat_tag in LEGACY_COMPAT_TAGS {
                    if let Some(pinned) =
                        verify_pinned_release_tag_exists(client, clean_repo, compat_tag).await
                    {
                        return Ok(pinned);
                    }
                }
                if let Ok(latest) = resolve_release_via_github_redirect(client, clean_repo).await
                    && parse_port_major_minor_patch(&latest.tag_name).is_some_and(|(m, _, _)| m < 1)
                {
                    return Ok(latest);
                }
            }
        }
    }

    let url = format!("{api_trimmed}/repos/{clean_repo}/releases/latest");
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

    let resolved = match api_result {
        Ok(rel) => Ok(rel),
        Err(api_err) if is_public_github => {
            // Bypass unauthenticated 60 req/hr GitHub API rate limits (common on ISP CGNAT) via pinned tag redirect.
            resolve_release_via_github_redirect(client, clean_repo)
                .await
                .map_err(|_| api_err)
        }
        Err(api_err) => Err(api_err),
    }?;

    // Never silently install a v1.0+ release onto a non-ReBAR PC when Compatibility Mode (< v1.0) was explicitly requested.
    if prefer_v1 == Some(false)
        && parse_port_major_minor_patch(&resolved.tag_name).is_some_and(|(maj, _, _)| maj >= 1)
    {
        bail!(
            "Could not locate a v0.8.4 Compatibility Edition release for this PC (latest release {} requires Resizable BAR). Please check your internet connection or try again in a moment.",
            resolved.tag_name
        );
    }

    Ok(resolved)
}

#[allow(clippy::too_many_arguments)]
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
    on_progress: F,
) -> Result<PortInstallResult>
where
    F: FnMut(InstallProgress),
{
    install_verified_port_with_options(
        client,
        github_api_base,
        repo,
        install_dir,
        config_path,
        language,
        game_path,
        public_key,
        create_shortcuts_flag,
        PortInstallOptions::default(),
        on_progress,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub async fn install_verified_port_with_options<F>(
    client: &Client,
    github_api_base: &str,
    repo: &str,
    install_dir: &Path,
    config_path: &Path,
    language: &str,
    game_path: Option<&str>,
    public_key: &[u8; 32],
    create_shortcuts_flag: bool,
    options: PortInstallOptions,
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

    on_progress(InstallProgress {
        stage: "fetching_release".to_owned(),
        bytes_downloaded: 0,
        total_bytes: 0,
    });

    // Dual-Engine v1.0.0 serves ALL PCs (ready, dev_mode_needed, compat_only).
    // Only fall back to legacy v0.8.4 when explicitly requested with Some(false).
    let _rebar = options
        .rebar_override
        .clone()
        .unwrap_or_else(crate::preflight::detect_rebar_status);
    let effective_prefer_v1 = options.prefer_v1.or(Some(true));

    let release = resolve_port_release(
        client,
        github_api_base,
        clean_repo,
        allow_local_http,
        effective_prefer_v1,
    )
    .await?;

    validate_installed_port_minimum(
        &release.tag_name,
        options.min_port_version.as_deref(),
        effective_prefer_v1.unwrap_or(true),
    )?;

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

    // Capture strict v0.8.4 -> v1 rollback snapshot before extracting v1 files.
    // Never overwrite an existing v0.8.4 backup if install_dir is already on v1 (major >= 1).
    let existing_ver = detect_installed_port_version(install_dir);
    let existing_pre_v1 = existing_ver
        .as_deref()
        .and_then(parse_port_major_minor_patch)
        .is_some_and(|(maj, _, _)| maj < 1);
    let target_v1_plus = parse_port_major_minor_patch(&release.tag_name)
        .is_some_and(|(maj, _, _)| maj >= 1);
    if existing_pre_v1 && target_v1_plus {
        let prev_ver = existing_ver.as_deref().unwrap_or("0.8.4-dukkangames.2");
        let target_ver = release.tag_name.trim().trim_start_matches(['v', 'V']);
        capture_bridge_previous_update_snapshot(install_dir, prev_ver, target_ver)
            .context("Capturing pre-v1 rollback snapshot")?;
    }

    let extracted = safe_extract_zip(&part_zip, install_dir)?;
    let _ = fs::remove_file(&part_zip);

    let bundled_classic = install_dir
        .join("presets")
        .join("classic-engine")
        .join("DukkanGamesClassic.exe");
    if bundled_classic.is_file() {
        let classic_dest = install_dir.join("DukkanGamesClassic.exe");
        let mut src = File::open(&bundled_classic)
            .context("Opening bundled DukkanGamesClassic.exe from classic-engine preset")?;
        let mut tmp = tempfile::NamedTempFile::new_in(install_dir)
            .context("Creating temp file for DukkanGamesClassic.exe")?;
        std::io::copy(&mut src, tmp.as_file_mut())
            .context("Staging DukkanGamesClassic.exe from bundled classic-engine preset")?;
        tmp.as_file()
            .sync_all()
            .context("Syncing staged DukkanGamesClassic.exe")?;
        tmp.persist(&classic_dest)
            .map_err(|err| err.error)
            .context("Atomically materializing DukkanGamesClassic.exe")?;
    }

    let launcher_exe = find_launcher_executable(install_dir, &extracted);
    save_port_config(config_path, Some(language), game_path)?;
    let _ = write_port_portable_launcher_config(install_dir, game_path, target_v1_plus);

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

pub fn cleanup_old_setup_binary() {
    if let Ok(exe) = env::current_exe() {
        for suffix in [".old", ".new"] {
            let mut s = exe.as_os_str().to_os_string();
            s.push(suffix);
            let p = PathBuf::from(s);
            if p.is_file() {
                let _ = fs::remove_file(p);
            }
        }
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
                draft: false,
                prerelease: false,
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
        _ => clean_latest != clean_current && !clean_latest.is_empty(),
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

pub async fn install_setup_update(client: &Client, info: &SetupSelfUpdateInfo) -> Result<PathBuf> {
    ensure!(info.verified_signature, "Setup update requires a verified Ed25519 signature");
    let dl_url = info.download_url.as_deref().context("Missing verified Setup download URL")?;
    let expected_sha = info.expected_sha256.as_deref().context("Missing verified Setup SHA-256")?;
    let current_exe = env::current_exe().context("Locating current DukkanGamesLauncher.exe")?;
    let parent = current_exe.parent().context("Setup exe has no parent folder")?;
    let mut staged_os = current_exe.as_os_str().to_os_string();
    staged_os.push(".new");
    let staged_path = PathBuf::from(staged_os);
    let mut part_os = current_exe.as_os_str().to_os_string();
    part_os.push(".dl.part");
    let part_path = PathBuf::from(part_os);

    download_resumable_file(client, dl_url, &part_path, None, "downloading_setup", |_| {}).await?;
    let actual_sha = sha256_file_hex(&part_path)?;
    if actual_sha != expected_sha {
        let _ = fs::remove_file(&part_path);
        bail!("Downloaded DukkanGamesLauncher.exe SHA-256 mismatch (expected {expected_sha}, got {actual_sha})");
    }
    let meta_len = fs::metadata(&part_path)?.len();
    ensure!(meta_len > 0 && meta_len <= MAX_SETUP_EXE_BYTES, "Setup executable size out of bounds");
    if staged_path.exists() {
        let _ = fs::remove_file(&staged_path);
    }
    fs::rename(&part_path, &staged_path)?;

    let mut backup_os = current_exe.as_os_str().to_os_string();
    backup_os.push(".old");
    let backup_path = PathBuf::from(backup_os);
    if backup_path.exists() {
        let _ = fs::remove_file(&backup_path);
    }
    fs::rename(&current_exe, &backup_path)
        .with_context(|| format!("Staging running executable in {}", parent.display()))?;
    if let Err(err) = fs::rename(&staged_path, &current_exe) {
        let _ = fs::rename(&backup_path, &current_exe);
        let _ = fs::remove_file(&staged_path);
        return Err(err).context("Installing updated DukkanGamesLauncher.exe");
    }
    Ok(current_exe)
}

pub fn discover_existing_port_dir_with_candidates(
    preferred_game_dir: Option<&Path>,
    drive_port_dirs: &[PathBuf],
    appdata_port_dir: &Path,
    shortcut_targets: &[PathBuf],
) -> Option<PathBuf> {
    if let Some(gdir) = preferred_game_dir.filter(|p| !p.as_os_str().is_empty()) {
        let (_, _, sibling_port) = crate::preflight::derive_gta6_layout(&gdir.to_string_lossy());
        if !sibling_port.is_empty() {
            let p = PathBuf::from(&sibling_port);
            if detect_installed_port(&p).is_some() {
                return Some(p);
            }
        }
    }

    for drive_port in drive_port_dirs {
        if !drive_port.as_os_str().is_empty() && detect_installed_port(drive_port).is_some() {
            return Some(drive_port.clone());
        }
    }

    if !appdata_port_dir.as_os_str().is_empty() && detect_installed_port(appdata_port_dir).is_some() {
        return Some(appdata_port_dir.to_path_buf());
    }

    for target in shortcut_targets {
        if let Some(parent) = target.parent().filter(|p| !p.as_os_str().is_empty())
            && detect_installed_port(parent).is_some()
        {
            return Some(parent.to_path_buf());
        }
    }

    None
}

pub fn discover_existing_port_dir(preferred_game_dir: Option<&Path>) -> Option<PathBuf> {
    let drive_port_dirs: Vec<PathBuf> = crate::preflight::list_fixed_drives(0)
        .into_iter()
        .map(|d| PathBuf::from(d.port_dir))
        .collect();
    let appdata_port_dir = default_port_install_dir();

    #[cfg(windows)]
    let shortcut_targets: Vec<PathBuf> = {
        use windows::Win32::UI::Shell::FOLDERID_Desktop;
        let mut targets = Vec::new();
        if let Ok(_com) = ComGuard::init()
            && let Ok(desk) = known_folder_path(&FOLDERID_Desktop)
        {
            for lnk_name in [
                "Grand Theft Auto 6.lnk",
                "DukkanGames Port.lnk",
                "Dukkan Port.lnk",
            ] {
                let lnk_path = desk.join(lnk_name);
                if lnk_path.is_file()
                    && let Ok(raw_target) = read_windows_shortcut_target_unicode(&lnk_path)
                {
                    let (expanded, ok) = expand_env_vars_wide(&raw_target);
                    let clean = expanded.trim().trim_matches('"');
                    if ok && !clean.is_empty() {
                        targets.push(PathBuf::from(clean));
                    }
                }
            }
        }
        targets
    };
    #[cfg(not(windows))]
    let shortcut_targets: Vec<PathBuf> = Vec::new();

    discover_existing_port_dir_with_candidates(
        preferred_game_dir,
        &drive_port_dirs,
        &appdata_port_dir,
        &shortcut_targets,
    )
}

pub fn parse_port_major_minor_patch(raw: &str) -> Option<(u64, u64, u64)> {
    let stripped = raw.trim().trim_start_matches(['v', 'V']);
    let core = stripped.split(['-', '+']).next().unwrap_or("").trim();
    if core.is_empty() {
        return None;
    }
    let mut parts = core.split('.');
    let major = parts.next()?.parse::<u64>().ok()?;
    let minor = parts.next().unwrap_or("0").parse::<u64>().ok()?;
    let patch = parts.next().unwrap_or("0").parse::<u64>().ok()?;
    let _fourth = parts.next();
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch))
}

#[cfg(windows)]
fn read_pe_version_info(exe_path: &Path) -> Option<String> {
    use std::ffi::c_void;

    #[link(name = "version")]
    unsafe extern "system" {
        fn GetFileVersionInfoSizeW(lptstr_filename: *const u16, lpdw_handle: *mut u32) -> u32;
        fn GetFileVersionInfoW(
            lptstr_filename: *const u16,
            dw_handle: u32,
            dw_len: u32,
            lp_data: *mut c_void,
        ) -> i32;
        fn VerQueryValueW(
            p_block: *const c_void,
            lp_sub_block: *const u16,
            lplp_buffer: *mut *mut c_void,
            pu_len: *mut u32,
        ) -> i32;
    }

    #[repr(C)]
    struct VsFixedFileInfo {
        dw_signature: u32,
        dw_struc_version: u32,
        dw_file_version_ms: u32,
        dw_file_version_ls: u32,
        _rest: [u32; 9],
    }

    if !exe_path.is_file() {
        return None;
    }
    let wide_path = to_wide_null(exe_path.as_os_str());
    let mut handle = 0u32;
    let size = unsafe { GetFileVersionInfoSizeW(wide_path.as_ptr(), &mut handle) };
    if size == 0 {
        return None;
    }
    let mut buf = vec![0u8; size as usize];
    let ok = unsafe {
        GetFileVersionInfoW(
            wide_path.as_ptr(),
            handle,
            size,
            buf.as_mut_ptr() as *mut c_void,
        )
    };
    if ok == 0 {
        return None;
    }

    let query_string = |sub_block: &str| -> Option<String> {
        let wide_sub = to_wide_null(std::ffi::OsStr::new(sub_block));
        let mut ptr: *mut c_void = std::ptr::null_mut();
        let mut len = 0u32;
        let qok = unsafe {
            VerQueryValueW(
                buf.as_ptr() as *const c_void,
                wide_sub.as_ptr(),
                &mut ptr,
                &mut len,
            )
        };
        if qok == 0 || ptr.is_null() || len == 0 {
            return None;
        }
        let slice = unsafe { std::slice::from_raw_parts(ptr as *const u16, len as usize) };
        let end = slice.iter().position(|&c| c == 0).unwrap_or(slice.len());
        let text = String::from_utf16_lossy(&slice[..end]).trim().to_owned();
        (!text.is_empty()).then_some(text)
    };

    let mut codepages: Vec<(u16, u16)> = Vec::new();
    {
        let wide_trans = to_wide_null(std::ffi::OsStr::new(r"\VarFileInfo\Translation"));
        let mut ptr: *mut c_void = std::ptr::null_mut();
        let mut bytes_len = 0u32;
        let qok = unsafe {
            VerQueryValueW(
                buf.as_ptr() as *const c_void,
                wide_trans.as_ptr(),
                &mut ptr,
                &mut bytes_len,
            )
        };
        if qok != 0 && !ptr.is_null() && bytes_len >= 4 {
            let count = (bytes_len as usize) / 4;
            let pairs = unsafe { std::slice::from_raw_parts(ptr as *const [u16; 2], count) };
            for pair in pairs {
                codepages.push((pair[0], pair[1]));
            }
        }
    }
    for fallback in [(0x0409, 0x04B0), (0x0409, 0x04E4), (0x0000, 0x04B0)] {
        if !codepages.contains(&fallback) {
            codepages.push(fallback);
        }
    }

    for (lang, cp) in codepages {
        for field in ["ProductVersion", "FileVersion"] {
            let sub = format!(r"\StringFileInfo\{lang:04x}{cp:04x}\{field}");
            if let Some(val) = query_string(&sub)
                && parse_port_major_minor_patch(&val).is_some()
            {
                return Some(val.trim_start_matches(['v', 'V']).to_owned());
            }
        }
    }

    let wide_root = to_wide_null(std::ffi::OsStr::new(r"\"));
    let mut ptr: *mut c_void = std::ptr::null_mut();
    let mut len = 0u32;
    let qok = unsafe {
        VerQueryValueW(
            buf.as_ptr() as *const c_void,
            wide_root.as_ptr(),
            &mut ptr,
            &mut len,
        )
    };
    if qok != 0 && !ptr.is_null() && len as usize >= std::mem::size_of::<VsFixedFileInfo>() {
        let info = unsafe { &*(ptr as *const VsFixedFileInfo) };
        if info.dw_signature == 0xFEEF_04BD {
            let maj = (info.dw_file_version_ms >> 16) & 0xFFFF;
            let min = info.dw_file_version_ms & 0xFFFF;
            let build = (info.dw_file_version_ls >> 16) & 0xFFFF;
            let rev = info.dw_file_version_ls & 0xFFFF;
            if maj > 0 || min > 0 || build > 0 {
                return Some(if rev > 0 {
                    format!("{maj}.{min}.{build}.{rev}")
                } else {
                    format!("{maj}.{min}.{build}")
                });
            }
        }
    }
    None
}

fn parse_changelog_top_version(changelog_path: &Path) -> Option<String> {
    let raw = fs::read_to_string(changelog_path).ok()?;
    for line in raw.lines() {
        let trimmed = line.trim();
        let Some(rest) = trimmed.strip_prefix("## ") else {
            continue;
        };
        let token = rest
            .split_whitespace()
            .next()
            .unwrap_or("")
            .trim_matches(|c| matches!(c, '[' | ']' | '(' | ')' | ':' | ','));
        let clean = token.trim_start_matches(['v', 'V']);
        if parse_port_major_minor_patch(clean).is_some() {
            return Some(clean.to_owned());
        }
    }
    None
}

pub fn detect_installed_port_version(install_dir: &Path) -> Option<String> {
    if detect_installed_port(install_dir).is_none() {
        return None;
    }

    #[cfg(windows)]
    {
        for candidate in ["DukkanGamesPort.exe", "larp-launcher.exe", "DukkanPort.exe"] {
            let exe = install_dir.join(candidate);
            if let Some(ver) = read_pe_version_info(&exe) {
                return Some(ver);
            }
        }
    }

    if let Some(ver) = parse_changelog_top_version(&install_dir.join("CHANGELOG.md")) {
        return Some(ver);
    }

    if install_dir.join("DukkanGamesEngine.exe").is_file()
        && !install_dir.join("native").join("tequila_native.dll").is_file()
    {
        return Some("0.8.4-dukkangames.2".to_owned());
    }

    None
}

pub const BRIDGE_SAME_DRIVE_BYTES: u64 = 12 * 1024 * 1024 * 1024; // 12 GiB (Native)
pub const BRIDGE_PORT_DRIVE_BYTES: u64 = 7 * 1024 * 1024 * 1024; // 7 GiB
pub const BRIDGE_CACHE_DRIVE_BYTES: u64 = 9 * 1024 * 1024 * 1024; // 9 GiB (Native)
pub const BRIDGE_CLASSIC_SAME_DRIVE_BYTES: u64 = 7 * 1024 * 1024 * 1024; // 7 GiB (Classic)
pub const BRIDGE_CLASSIC_CACHE_DRIVE_BYTES: u64 = 3_758_096_384; // 3.5 GiB for cache-classic/
pub const BRIDGE_SAVE_MIRROR_BYTES: u64 = 256 * 1024 * 1024; // 256 MiB
pub const BRIDGE_COUNTDOWN_SECONDS: u64 = 5;

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BridgeUpgradePreflight {
    pub bridge_required: bool,
    pub existing_version: Option<String>,
    pub target_version: String,
    pub port_drive_label: String,
    pub port_free_bytes: u64,
    pub port_required_bytes: u64,
    pub cache_dir: String,
    pub cache_drive_label: String,
    pub cache_free_bytes: u64,
    pub cache_required_bytes: u64,
    pub save_mirror_drive_label: String,
    pub save_mirror_free_bytes: u64,
    pub save_mirror_required_bytes: u64,
    pub shortage_bytes: u64,
    pub failing_drive_label: Option<String>,
    pub space_ok: bool,
    pub rebar: crate::preflight::RebarStatus,
    pub countdown_seconds: u64,
    pub has_existing_saves: bool,
    pub has_old_shaders: bool,
}

fn resolve_v06_cache_dir_path(raw: &Path) -> PathBuf {
    if raw.as_os_str().is_empty() {
        return PathBuf::new();
    }
    if let Some(name) = raw.file_name().and_then(|n| n.to_str()) {
        if name.eq_ignore_ascii_case("cache-v06") {
            return raw.to_path_buf();
        }
        if name.eq_ignore_ascii_case("cache") || name.eq_ignore_ascii_case("cache-v07") {
            if let Some(parent) = raw.parent()
                && !parent.as_os_str().is_empty()
            {
                return parent.join("cache-v06");
            }
            return PathBuf::from("cache-v06");
        }
    }
    raw.join("cache-v06")
}

fn read_configured_cache_and_game_dirs(install_dir: &Path) -> (Option<PathBuf>, Option<PathBuf>) {
    let Ok(raw) = fs::read(install_dir.join("launcher-config.json")) else {
        return (None, None);
    };
    let stripped = raw.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&raw);
    let Ok(parsed) = serde_json::from_slice::<serde_json::Value>(stripped) else {
        return (None, None);
    };
    let paths = parsed.get("paths");
    let cache_dir = paths
        .and_then(|p| p.get("cacheDir"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| resolve_v06_cache_dir_path(Path::new(s)));
    let game_dir = paths
        .and_then(|p| p.get("gameDir"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    (cache_dir, game_dir)
}

fn drive_label_for_path(path: &Path) -> String {
    let raw = path.to_string_lossy();
    let trimmed = raw.trim();
    let without_verbatim = trimmed.strip_prefix(r"\\?\").unwrap_or(trimmed);
    let bytes = without_verbatim.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return format!("{}:", (bytes[0] as char).to_ascii_uppercase());
    }
    if let Some(Component::Prefix(prefix)) = path.components().next() {
        return prefix.as_os_str().to_string_lossy().to_ascii_uppercase();
    }
    "LOCAL".to_owned()
}

pub fn inspect_port_bridge_upgrade_with_provider(
    port_dir: &Path,
    target_version_hint: Option<&str>,
    save_mirror_dir: &Path,
    disk: &dyn crate::preflight::DiskSpaceProvider,
) -> BridgeUpgradePreflight {
    inspect_port_bridge_upgrade_with_rebar(
        port_dir,
        target_version_hint,
        save_mirror_dir,
        disk,
        crate::preflight::detect_rebar_status(),
    )
}

pub fn inspect_port_bridge_upgrade_with_rebar(
    port_dir: &Path,
    target_version_hint: Option<&str>,
    save_mirror_dir: &Path,
    disk: &dyn crate::preflight::DiskSpaceProvider,
    rebar: crate::preflight::RebarStatus,
) -> BridgeUpgradePreflight {
    let target_version = target_version_hint
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.trim_start_matches(['v', 'V']).to_owned())
        .unwrap_or_else(|| DEFAULT_V1_TARGET_VERSION.to_owned());

    let existing_version = if port_dir.as_os_str().is_empty() {
        None
    } else {
        detect_installed_port_version(port_dir)
    };
    let bridge_required = existing_version
        .as_deref()
        .and_then(parse_port_major_minor_patch)
        .is_some_and(|(maj, _, _)| maj < 1);

    let (cfg_cache_dir, cfg_game_dir) = read_configured_cache_and_game_dirs(port_dir);
    let cache_dir = cfg_cache_dir
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| port_dir.join("cache-v06"));

    let port_drive_label = drive_label_for_path(port_dir);
    let cache_drive_label = drive_label_for_path(&cache_dir);
    let same_port_and_cache_drive = port_drive_label.eq_ignore_ascii_case(&cache_drive_label);

    let mut save_candidates = vec![port_dir.join("data")];
    if let Some(cfg_data) = read_configured_data_dir(port_dir) {
        save_candidates.push(cfg_data);
    }
    if let Some(gdir) = cfg_game_dir {
        save_candidates.push(gdir.join("data"));
    }
    let (_, sibling_game, _) = crate::preflight::derive_gta6_layout(&port_dir.to_string_lossy());
    if !sibling_game.is_empty() {
        save_candidates.push(PathBuf::from(sibling_game).join("data"));
    }
    save_candidates.push(default_port_install_dir().join("data"));
    let has_existing_saves = save_candidates.iter().any(|d| has_saved_game_data(d));

    let has_old_shaders = port_dir.join("cache-v06").is_dir()
        || port_dir.join("cache-v07").is_dir()
        || port_dir.join("cache-v08").is_dir()
        || cache_dir.is_dir()
        || port_dir.join("shader-prep-receipt.json").is_file()
        || port_dir.join("shader-prep-receipt-v07.json").is_file()
        || port_dir.join("shader-prep-receipt-v08.json").is_file();

    let native_ready = rebar.eligible && rebar.status == "ready";
    let (port_required_bytes, cache_required_bytes) = if native_ready {
        if same_port_and_cache_drive {
            (BRIDGE_SAME_DRIVE_BYTES, BRIDGE_SAME_DRIVE_BYTES)
        } else {
            (BRIDGE_PORT_DRIVE_BYTES, BRIDGE_CACHE_DRIVE_BYTES)
        }
    } else if same_port_and_cache_drive {
        (BRIDGE_CLASSIC_SAME_DRIVE_BYTES, BRIDGE_CLASSIC_SAME_DRIVE_BYTES)
    } else {
        (BRIDGE_PORT_DRIVE_BYTES, BRIDGE_CLASSIC_CACHE_DRIVE_BYTES)
    };

    let port_free_bytes = if port_dir.as_os_str().is_empty() {
        0
    } else {
        disk.available_bytes(port_dir).unwrap_or(0)
    };
    let cache_free_bytes = if same_port_and_cache_drive {
        port_free_bytes
    } else {
        disk.available_bytes(&cache_dir).unwrap_or(0)
    };

    let save_mirror_drive_label = drive_label_for_path(save_mirror_dir);
    let save_mirror_distinct = !save_mirror_drive_label.eq_ignore_ascii_case(&port_drive_label)
        && !save_mirror_drive_label.eq_ignore_ascii_case(&cache_drive_label);
    let save_mirror_required_bytes = if has_existing_saves && save_mirror_distinct {
        BRIDGE_SAVE_MIRROR_BYTES
    } else {
        0
    };
    let save_mirror_free_bytes = if save_mirror_required_bytes > 0 {
        disk.available_bytes(save_mirror_dir).unwrap_or(0)
    } else if save_mirror_drive_label.eq_ignore_ascii_case(&port_drive_label) {
        port_free_bytes
    } else {
        cache_free_bytes
    };

    let mut checks: Vec<(&str, u64, u64)> = vec![(&port_drive_label, port_free_bytes, port_required_bytes)];
    if !same_port_and_cache_drive {
        checks.push((&cache_drive_label, cache_free_bytes, cache_required_bytes));
    }
    if save_mirror_required_bytes > 0 {
        checks.push((
            &save_mirror_drive_label,
            save_mirror_free_bytes,
            save_mirror_required_bytes,
        ));
    }

    let mut max_shortage = 0u64;
    let mut failing_drive_label = None;
    for (label, free, req) in checks {
        let deficit = req.saturating_sub(free);
        if deficit > max_shortage {
            max_shortage = deficit;
            failing_drive_label = Some(label.to_owned());
        }
    }

    BridgeUpgradePreflight {
        bridge_required,
        existing_version,
        target_version,
        port_drive_label,
        port_free_bytes,
        port_required_bytes,
        cache_dir: cache_dir.to_string_lossy().into_owned(),
        cache_drive_label,
        cache_free_bytes,
        cache_required_bytes,
        save_mirror_drive_label,
        save_mirror_free_bytes,
        save_mirror_required_bytes,
        shortage_bytes: max_shortage,
        failing_drive_label,
        space_ok: max_shortage == 0,
        rebar,
        countdown_seconds: BRIDGE_COUNTDOWN_SECONDS,
        has_existing_saves,
        has_old_shaders,
    }
}

pub fn inspect_port_bridge_upgrade(
    port_dir: &Path,
    target_version_hint: Option<&str>,
) -> BridgeUpgradePreflight {
    let save_mirror_dir = default_port_install_dir().join("save-backups");
    inspect_port_bridge_upgrade_with_provider(
        port_dir,
        target_version_hint,
        &save_mirror_dir,
        &crate::preflight::OsSystemProvider,
    )
}

const BRIDGE_SHADOW_OD_FILE: &str = "191ecaed66eea3b1.compute.dxil";
const BRIDGE_MAX_SNAPSHOT_MEMBER_BYTES: u64 = 128 * 1024 * 1024; // 128 MiB
const BRIDGE_MAX_SNAPSHOT_TOTAL_BYTES: u64 = 512 * 1024 * 1024; // 512 MiB
static BRIDGE_TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct BridgePreviousUpdateFile {
    pub rel_path: String,
    pub sha256: String,
    pub size: u64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct BridgePreviousUpdateManifest {
    pub schema_version: u32,
    pub previous_version: String,
    pub target_version: String,
    pub captured_at_unix: u64,
    pub files: Vec<BridgePreviousUpdateFile>,
}

fn bridge_shader_extension(name: &str) -> Option<&str> {
    let mut parts = name.split('.');
    let hash = parts.next()?;
    if hash.len() != 16
        || !hash.bytes().all(|b| b.is_ascii_hexdigit())
        || !matches!(parts.next()?, "compute" | "pixel" | "vertex" | "mesh")
    {
        return None;
    }
    let ext = parts.next()?;
    parts.next().is_none().then_some(ext)
}

fn bridge_update_shader_name(name: &str) -> bool {
    let Some(ext) = bridge_shader_extension(name) else {
        return false;
    };
    !ext.is_empty()
        && ext.len() <= 12
        && ext
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        && !matches!(
            ext,
            "bak"
                | "tmp"
                | "old"
                | "new"
                | "exe"
                | "dll"
                | "bat"
                | "cmd"
                | "lnk"
                | "vbs"
                | "scr"
                | "com"
                | "msi"
                | "pif"
                | "reg"
                | "sh"
                | "py"
                | "js"
                | "ps1"
                | "hlsl"
                | "txt"
        )
}

pub fn bridge_allowed_release_entry(raw: &str) -> Option<PathBuf> {
    let normalized = raw.replace('\\', "/");
    let trimmed = normalized.trim_start_matches("./");
    if trimmed.is_empty() || trimmed.ends_with('/') || trimmed.contains(':') {
        return None;
    }
    let path = Path::new(trimmed);
    let mut clean = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::Normal(part) if !part.to_string_lossy().ends_with([' ', '.']) => {
                clean.push(part);
            }
            _ => return None,
        }
    }
    if is_protected_user_path(&clean) {
        return None;
    }
    let file_lower = clean.file_name()?.to_str()?.to_ascii_lowercase();
    if file_lower.ends_with(".mappings.json")
        || matches!(
            file_lower.as_str(),
            "bindings.ini" | "launcher-config.json" | "usermappings.json"
        )
    {
        return None;
    }
    let mut iter = clean.components();
    let first = iter.next()?.as_os_str().to_str()?;
    let second = iter.next();
    match (first, second) {
        (
            "DukkanGamesEngine.exe"
                | "DukkanGamesEngine-znver5.exe"
                | "DukkanGamesEngine-alderlake.exe"
                | "DukkanGamesPort.exe"
                | "DukkanGamesMods.exe"
                | "LICENSE"
                | "ATTRIBUTION.md"
                | "README.md"
                | "CHANGELOG.md"
                | "THIRD-PARTY.txt",
            None,
        ) => Some(clean),
        ("scripts" | "licenses" | "presets" | "docs", Some(_)) => Some(clean),
        ("native", Some(_)) => {
            let norm = clean.to_string_lossy().replace('\\', "/").to_ascii_lowercase();
            matches!(
                norm.as_str(),
                "native/tequila_native.dll"
                    | "native/tequila-native.exe"
                    | "native/d3d12/d3d12core.dll"
            )
            .then_some(clean)
        }
        ("shader-replace", Some(part)) => {
            let name = part.as_os_str().to_str()?;
            if name == "nvidia-od" {
                let nested = iter.next()?.as_os_str().to_str()?;
                if nested == "heap-2097152" {
                    let leaf = iter.next()?.as_os_str().to_str()?;
                    if leaf != BRIDGE_SHADOW_OD_FILE {
                        return None;
                    }
                } else if nested != BRIDGE_SHADOW_OD_FILE {
                    return None;
                }
            } else if matches!(name, "6_10" | "heap-2097152") {
                let nested = iter.next()?.as_os_str().to_str()?;
                if name == "6_10" && nested == "heap-2097152" {
                    let leaf = iter.next()?.as_os_str().to_str()?;
                    if !bridge_update_shader_name(leaf) {
                        return None;
                    }
                } else if !bridge_update_shader_name(nested) {
                    return None;
                }
            } else if !bridge_update_shader_name(name) {
                return None;
            }
            iter.next().is_none().then_some(clean)
        }
        _ => None,
    }
}

fn checked_regular_metadata(path: &Path) -> Result<Option<fs::Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(m) => {
            let is_link = m.is_symlink() || {
                #[cfg(windows)]
                {
                    use std::os::windows::fs::MetadataExt;
                    (m.file_attributes() & 0x0400) != 0
                }
                #[cfg(not(windows))]
                {
                    false
                }
            };
            ensure!(!is_link, "Refusing to access linked path: {}", path.display());
            Ok(Some(m))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn bridge_collect_release_files(install_dir: &Path) -> Result<Vec<(PathBuf, PathBuf)>> {
    let mut out = Vec::new();
    let Ok(rd) = fs::read_dir(install_dir) else {
        return Ok(out);
    };
    for entry in rd {
        let entry = entry?;
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        let path = entry.path();
        if matches!(
            name_str.to_ascii_lowercase().as_str(),
            "scripts" | "licenses" | "presets" | "docs" | "shader-replace" | "native"
        ) {
            let Some(meta) = checked_regular_metadata(&path)? else {
                continue;
            };
            if !meta.is_dir() {
                continue;
            }
            let mut stack = vec![path];
            while let Some(dir) = stack.pop() {
                for child in fs::read_dir(&dir)
                    .with_context(|| format!("Reading {}", dir.display()))?
                {
                    let child = child?;
                    let child_path = child.path();
                    let Some(cmeta) = checked_regular_metadata(&child_path)? else {
                        continue;
                    };
                    let rel = child_path
                        .strip_prefix(install_dir)
                        .context("Computing relative release path")?;
                    if cmeta.is_dir() {
                        let rel_lower = rel.to_string_lossy().replace('\\', "/").to_ascii_lowercase();
                        if !is_protected_user_path(rel) || rel_lower == "native/d3d12" {
                            stack.push(child_path);
                        }
                    } else if cmeta.is_file() {
                        let rel_str = rel.to_string_lossy().replace('\\', "/");
                        if let Some(clean_rel) = bridge_allowed_release_entry(&rel_str)
                            && !is_protected_user_path(&clean_rel)
                        {
                            out.push((child_path, clean_rel));
                        }
                    }
                }
            }
            continue;
        }
        if is_protected_user_path(Path::new(&*name_str)) {
            continue;
        }
        if bridge_allowed_release_entry(&name_str).is_some() {
            let Some(meta) = checked_regular_metadata(&path)? else {
                continue;
            };
            if meta.is_file() {
                out.push((path, PathBuf::from(&*name_str)));
            }
        }
    }
    Ok(out)
}

fn unique_bridge_temp_name(kind: &str) -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let seq = BRIDGE_TEMP_SEQ.fetch_add(1, AtomicOrdering::Relaxed);
    format!(".previous-update-{kind}-{}-{nanos}-{seq}", std::process::id())
}

pub fn capture_bridge_previous_update_snapshot(
    install_dir: &Path,
    previous_version: &str,
    target_version: &str,
) -> Result<bool> {
    if previous_version.trim().is_empty() {
        return Ok(false);
    }
    let engine_path = install_dir.join("DukkanGamesEngine.exe");
    let port_path = install_dir.join("DukkanGamesPort.exe");
    if !checked_regular_metadata(&engine_path)?.is_some_and(|m| m.is_file())
        || !checked_regular_metadata(&port_path)?.is_some_and(|m| m.is_file())
    {
        return Ok(false);
    }

    let release_files = bridge_collect_release_files(install_dir)?;
    let has_engine = release_files
        .iter()
        .any(|(_, rel)| rel == Path::new("DukkanGamesEngine.exe"));
    let has_port = release_files
        .iter()
        .any(|(_, rel)| rel == Path::new("DukkanGamesPort.exe"));
    if !has_engine || !has_port {
        return Ok(false);
    }

    let staging_dir = install_dir.join(unique_bridge_temp_name("staging"));
    fs::create_dir_all(&staging_dir)
        .with_context(|| format!("Creating {}", staging_dir.display()))?;

    let staged_result = (|| -> Result<()> {
        let mut files = Vec::with_capacity(release_files.len());
        let mut remaining = BRIDGE_MAX_SNAPSHOT_TOTAL_BYTES;
        for (src_path, clean_rel) in release_files {
            let rel_str = clean_rel.to_string_lossy().replace('\\', "/");
            ensure!(
                bridge_allowed_release_entry(&rel_str).is_some()
                    && !is_protected_user_path(&clean_rel),
                "Refusing to snapshot non-release or protected file: {}",
                src_path.display()
            );
            let meta = checked_regular_metadata(&src_path)?
                .with_context(|| format!("Missing snapshot source {}", src_path.display()))?;
            ensure!(
                meta.len() <= BRIDGE_MAX_SNAPSHOT_MEMBER_BYTES.min(remaining),
                "Snapshot file {} exceeds size cap",
                rel_str
            );
            let mut bytes = Vec::with_capacity(meta.len().min(BRIDGE_MAX_SNAPSHOT_MEMBER_BYTES) as usize);
            File::open(&src_path)?
                .take(BRIDGE_MAX_SNAPSHOT_MEMBER_BYTES + 1)
                .read_to_end(&mut bytes)
                .with_context(|| format!("Reading {} for rollback snapshot", src_path.display()))?;
            let size = bytes.len() as u64;
            ensure!(
                size <= BRIDGE_MAX_SNAPSHOT_MEMBER_BYTES,
                "Snapshot file {} exceeded 128 MiB cap",
                rel_str
            );
            remaining = remaining
                .checked_sub(size)
                .context("Rollback snapshot exceeded 512 MiB cap")?;
            let sha256 = hex::encode(Sha256::digest(&bytes));
            let dest = staging_dir.join(&clean_rel);
            if let Some(parent) = dest.parent() {
                fs::create_dir_all(parent)
                    .with_context(|| format!("Creating {}", parent.display()))?;
            }
            let mut out = File::create(&dest)
                .with_context(|| format!("Creating snapshot file {}", dest.display()))?;
            out.write_all(&bytes)?;
            out.flush()?;
            out.sync_all()?;
            files.push(BridgePreviousUpdateFile {
                rel_path: rel_str,
                sha256,
                size,
            });
        }
        files.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));

        // Capture pre-v1 launcher-config.json byte-for-byte outside manifest.json.files
        let cfg_src = install_dir.join("launcher-config.json");
        if checked_regular_metadata(&cfg_src)?.is_some_and(|m| m.is_file()) {
            let cfg_bytes = fs::read(&cfg_src)
                .with_context(|| format!("Reading {}", cfg_src.display()))?;
            let cfg_dest = staging_dir.join("pre-v1-launcher-config.json");
            let mut cf = File::create(&cfg_dest)
                .with_context(|| format!("Creating {}", cfg_dest.display()))?;
            cf.write_all(&cfg_bytes)?;
            cf.flush()?;
            cf.sync_all()?;
        }

        let captured_at_unix = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let manifest = BridgePreviousUpdateManifest {
            schema_version: 1,
            previous_version: previous_version.trim().to_owned(),
            target_version: target_version.trim().to_owned(),
            captured_at_unix,
            files,
        };
        let mut manifest_bytes = serde_json::to_vec_pretty(&manifest)
            .context("Serializing previous-update manifest")?;
        manifest_bytes.push(b'\n');
        let manifest_dest = staging_dir.join("manifest.json");
        let mut mf = File::create(&manifest_dest)
            .with_context(|| format!("Creating {}", manifest_dest.display()))?;
        mf.write_all(&manifest_bytes)?;
        mf.flush()?;
        mf.sync_all()?;
        Ok(())
    })();

    if let Err(err) = staged_result {
        let _ = fs::remove_dir_all(&staging_dir);
        return Err(err);
    }

    let backup_dir = install_dir.join("previous-update-backup");
    let old_dir = if checked_regular_metadata(&backup_dir)?.is_some() {
        let candidate = install_dir.join(unique_bridge_temp_name("old"));
        if let Err(err) = fs::rename(&backup_dir, &candidate) {
            let _ = fs::remove_dir_all(&staging_dir);
            return Err(err).context("Rotating previous update snapshot");
        }
        Some(candidate)
    } else {
        None
    };

    if let Err(err) = fs::rename(&staging_dir, &backup_dir) {
        if let Some(old) = &old_dir {
            let _ = fs::rename(old, &backup_dir);
        }
        let _ = fs::remove_dir_all(&staging_dir);
        return Err(err).context("Activating previous update snapshot");
    }

    if let Some(old) = old_dir {
        let _ = fs::remove_dir_all(&old);
    }
    Ok(true)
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

        write_port_portable_launcher_config(&port, Some(r"G:\GTA 6\Game Files"), false).unwrap();
        let cfg_after: serde_json::Value =
            serde_json::from_slice(&fs::read(&launcher_cfg).unwrap()).unwrap();
        assert_eq!(cfg_after["paths"]["dataDir"], r"G:\CustomSaves\data");
        assert_eq!(
            cfg_after["paths"]["cacheDir"],
            port.join("cache-v06").to_string_lossy().as_ref()
        );
        assert_eq!(cfg_after["launch"]["console"], "series-x");
    }

    #[test]
    fn write_port_portable_launcher_config_defaults_cache_v06_and_preserves_override() {
        let dir = tempfile::tempdir().unwrap();
        let port = dir.path().join("Port");
        fs::create_dir_all(&port).unwrap();

        // Fresh v0.8.4 install without launcher-config.json -> writes cache-v06
        write_port_portable_launcher_config(&port, Some(r"G:\GTA 6\Game Files"), false).unwrap();
        let cfg_fresh: serde_json::Value =
            serde_json::from_slice(&fs::read(port.join("launcher-config.json")).unwrap()).unwrap();
        assert_eq!(
            cfg_fresh["paths"]["cacheDir"],
            port.join("cache-v06").to_string_lossy().as_ref()
        );
        assert!(cfg_fresh.get("launch").and_then(|l| l.get("pcControlsMode")).is_none());

        // Fresh v1 install without launcher-config.json or bindings.ini -> cache-native + jf_native
        let port_v1_fresh = dir.path().join("PortV1Fresh");
        let game_v1_fresh = dir.path().join("GameV1Fresh");
        fs::create_dir_all(&port_v1_fresh).unwrap();
        fs::create_dir_all(&game_v1_fresh).unwrap();
        write_port_portable_launcher_config(
            &port_v1_fresh,
            Some(&game_v1_fresh.to_string_lossy()),
            true,
        )
        .unwrap();
        let cfg_v1_fresh: serde_json::Value =
            serde_json::from_slice(&fs::read(port_v1_fresh.join("launcher-config.json")).unwrap())
                .unwrap();
        assert_eq!(
            cfg_v1_fresh["paths"]["cacheDir"],
            port_v1_fresh.join("cache-native").to_string_lossy().as_ref()
        );
        assert_eq!(cfg_v1_fresh["launch"]["pcControlsMode"], "jf_native");

        // Fresh v1 install when bindings.ini already exists beside game dir -> classic
        let port_v1_bind = dir.path().join("PortV1Bind");
        let game_v1_bind = dir.path().join("GameV1Bind");
        fs::create_dir_all(&port_v1_bind).unwrap();
        fs::create_dir_all(&game_v1_bind).unwrap();
        fs::write(game_v1_bind.join("bindings.ini"), b"bind=1").unwrap();
        write_port_portable_launcher_config(
            &port_v1_bind,
            Some(&game_v1_bind.to_string_lossy()),
            true,
        )
        .unwrap();
        let cfg_v1_bind: serde_json::Value =
            serde_json::from_slice(&fs::read(port_v1_bind.join("launcher-config.json")).unwrap())
                .unwrap();
        assert_eq!(cfg_v1_bind["launch"]["pcControlsMode"], "classic");

        // Upgrading existing config: cache-v06 -> sibling cache-native, pcControlsMode -> classic
        fs::write(
            port.join("launcher-config.json"),
            r#"{"paths":{"cacheDir":"D:\\Port\\cache-v06"}}"#,
        )
        .unwrap();
        write_port_portable_launcher_config(&port, Some(r"G:\GTA 6\Game Files"), true).unwrap();
        let cfg_up_v1: serde_json::Value =
            serde_json::from_slice(&fs::read(port.join("launcher-config.json")).unwrap()).unwrap();
        assert_eq!(cfg_up_v1["paths"]["cacheDir"], r"D:\Port\cache-native");
        assert_eq!(cfg_up_v1["launch"]["pcControlsMode"], "classic");

        // Switching back to 0.8.4 Compat: cache-native -> sibling cache-v06
        write_port_portable_launcher_config(&port, Some(r"G:\GTA 6\Game Files"), false).unwrap();
        let cfg_back_compat: serde_json::Value =
            serde_json::from_slice(&fs::read(port.join("launcher-config.json")).unwrap()).unwrap();
        assert_eq!(cfg_back_compat["paths"]["cacheDir"], r"D:\Port\cache-v06");

        // Empty/whitespace cacheDir -> writes cache-v06 (compat)
        fs::write(
            port.join("launcher-config.json"),
            r#"{"paths":{"cacheDir":"   "}}"#,
        )
        .unwrap();
        write_port_portable_launcher_config(&port, Some(r"G:\GTA 6\Game Files"), false).unwrap();
        let cfg_empty: serde_json::Value =
            serde_json::from_slice(&fs::read(port.join("launcher-config.json")).unwrap()).unwrap();
        assert_eq!(
            cfg_empty["paths"]["cacheDir"],
            port.join("cache-v06").to_string_lossy().as_ref()
        );

        // Existing customer override -> preserved verbatim
        fs::write(
            port.join("launcher-config.json"),
            r#"{"paths":{"cacheDir":"D:\\CustomCache"}}"#,
        )
        .unwrap();
        write_port_portable_launcher_config(&port, Some(r"G:\GTA 6\Game Files"), false).unwrap();
        let cfg_override: serde_json::Value =
            serde_json::from_slice(&fs::read(port.join("launcher-config.json")).unwrap()).unwrap();
        assert_eq!(cfg_override["paths"]["cacheDir"], r"D:\CustomCache");
        write_port_portable_launcher_config(&port, Some(r"G:\GTA 6\Game Files"), true).unwrap();
        let cfg_override_v1: serde_json::Value =
            serde_json::from_slice(&fs::read(port.join("launcher-config.json")).unwrap()).unwrap();
        assert_eq!(cfg_override_v1["paths"]["cacheDir"], r"D:\CustomCache");
    }

    #[test]
    fn is_protected_user_path_protects_v24_paths_and_allows_engine_binaries() {
        for protected in [
            "cache-v06/shaders/shaders.data",
            "cache-native/shaders/shaders.data",
            "native-controls/profile.json",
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
            ("cache-classic/shaders/shaders.data", b"customer-cache-classic".as_slice()),
            ("shader-prep-receipt-classic.json", b"customer-classic-receipt".as_slice()),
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
        let sums = "# DukkanGames Launcher Lhbsh12/dukkangames-launcher v2.3.0\naaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa  DukkanGamesLauncher.exe\n";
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
        download_resumable_file(&client, &url, &exact_part, None, "test", |_| {}).await.unwrap();
        assert_eq!(fs::read(&exact_part).unwrap(), payload);

        // Case 2: oversized/corrupt .part with expected_total = None -> clears .part and retries cleanly
        let over_part = dir.path().join("oversized.part");
        fs::write(&over_part, vec![b'z'; payload.len() + 10]).unwrap();
        download_resumable_file(&client, &url, &over_part, None, "test", |_| {}).await.unwrap();
        assert_eq!(fs::read(&over_part).unwrap(), payload);

        srv.abort();
    }

    #[test]
    fn p0_13_is_protected_user_path_native_and_v1_paths() {
        for allowed in [
            "native/tequila_native.dll",
            "native/tequila-native.exe",
            "native/d3d12/d3d12core.dll",
            "native/D3D12/D3D12Core.dll",
        ] {
            assert!(
                !is_protected_user_path(Path::new(allowed)),
                "expected shipped native file to be updatable: {allowed}"
            );
        }

        for protected in [
            "native",
            "native/d3d12",
            "native/render.pack",
            "native/render.pack.0.part",
            "native/render.pipelines",
            "native/render.pipelines.tmp.part",
            "native/tequila.exe",
            "native/prepared.txt",
            "native/preparing.lock",
            "native/preparing.stop",
            "native/making/render.pack-1-b9/0",
            "native/vcruntime140.dll",
            "native/vcruntime140_1.dll",
            "native/msvcp140.dll",
            "native/unknown.bin",
            "save-profiles",
            "save-profiles/main/saves/s.dat",
            "storage",
            "storage/settings.bin",
            "game-icon.ico",
            "achievements.json",
            "mods/removed/old-mod.dll",
            "previous-update-backup",
            "classic-backup",
            "profiles",
            "savesvault",
            "cache-v07",
            "cache-v08",
            "experimental.flag",
            "shader-prep-receipt-v07.json",
            "shader-prep-receipt-v08.json",
            "lmb.toml",
            "all-off.txt",
            "mod-order.txt",
        ] {
            assert!(
                is_protected_user_path(Path::new(protected)),
                "expected P0-13 protected path: {protected}"
            );
        }
    }

    #[test]
    fn p0_13_backup_saves_before_setup_includes_save_profiles_and_storage() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        let title = data.join("7952987A");
        fs::create_dir_all(title.join("save-profiles/slot1/saves")).unwrap();
        fs::create_dir_all(title.join("storage")).unwrap();
        fs::write(title.join("save-profiles/slot1/saves/save.dat"), b"profile-data").unwrap();
        fs::write(title.join("storage/state.bin"), b"storage-data").unwrap();

        let mirror = dir.path().join("mirror");
        let created = backup_saves_before_setup_extract_with_mirror(&[data], Some(&mirror)).unwrap();
        assert_eq!(created.len(), 2);

        let f = File::open(&created[0]).unwrap();
        let mut zip = ZipArchive::new(f).unwrap();
        let mut names = Vec::new();
        for i in 0..zip.len() {
            names.push(zip.by_index(i).unwrap().name().to_owned());
        }
        assert!(names.contains(&"save-profiles/slot1/saves/save.dat".to_owned()), "{names:?}");
        assert!(names.contains(&"storage/state.bin".to_owned()), "{names:?}");
    }

    #[cfg(windows)]
    #[test]
    fn shortcuts_create_gta_quickplay_and_remove_legacy_links() {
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

        let exe = app_dir.join("DukkanGamesPort.exe");
        fs::write(&exe, b"MZ-port").unwrap();
        let icon = ensure_game_icon_extracted(&app_dir).unwrap();
        assert_eq!(fs::read(&icon).unwrap().len(), GAME_ICON_BYTES.len());

        // Seed ONLY legacy shortcuts that must be cleaned up
        fs::write(desk.join("Dukkan Port.lnk"), b"old1").unwrap();
        fs::write(desk.join("Grand Theft Auto VI.lnk"), b"old_vi_desk").unwrap();
        let sm_dir = progs.join("Dukkan Games");
        fs::create_dir_all(&sm_dir).unwrap();
        fs::write(sm_dir.join("Dukkan Port.lnk"), b"old3").unwrap();
        fs::write(sm_dir.join("Grand Theft Auto VI.lnk"), b"old_vi_sm").unwrap();

        let created = create_windows_shortcuts_in_dirs(Some(&desk), Some(&progs), &exe, &icon).unwrap();
        assert_eq!(created.len(), 4);
        assert!(!desk.join("Dukkan Port.lnk").exists());
        assert!(!desk.join("Grand Theft Auto VI.lnk").exists());
        assert!(!sm_dir.join("Dukkan Port.lnk").exists());
        assert!(!sm_dir.join("Grand Theft Auto VI.lnk").exists());

        let desk_gta = desk.join("Grand Theft Auto 6.lnk");
        let desk_port = desk.join("DukkanGames Port.lnk");
        let sm_gta = sm_dir.join("Grand Theft Auto 6.lnk");
        let sm_port = sm_dir.join("DukkanGames Port.lnk");
        for lnk in [&desk_gta, &desk_port, &sm_gta, &sm_port] {
            assert!(lnk.is_file(), "expected shortcut to exist: {}", lnk.display());
        }

        let read_lnk = |lnk_path: &Path| -> (String, String, String, i32) {
            let lnk_w = to_wide_null(lnk_path.as_os_str());
            let mut t_buf = vec![0u16; 4096];
            let mut a_buf = vec![0u16; 4096];
            let mut i_buf = vec![0u16; 4096];
            let mut idx = -1i32;
            unsafe {
                let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).unwrap();
                let persist: IPersistFile = link.cast().unwrap();
                persist.Load(PCWSTR(lnk_w.as_ptr()), STGM_READ).unwrap();
                link.GetPath(&mut t_buf, std::ptr::null_mut(), SLGP_RAWPATH.0 as u32).unwrap();
                link.GetArguments(&mut a_buf).unwrap();
                link.GetIconLocation(&mut i_buf, &mut idx).unwrap();
            }
            let s = |b: &[u16]| {
                let e = b.iter().position(|&c| c == 0).unwrap_or(b.len());
                String::from_utf16_lossy(&b[..e])
            };
            (s(&t_buf), s(&a_buf), s(&i_buf), idx)
        };

        let norm_path = |p: &Path| -> String {
            let resolved = fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
            let s = resolved.to_string_lossy();
            s.strip_prefix(r"\\?\").unwrap_or(&s).to_lowercase()
        };

        for gta_lnk in [&desk_gta, &sm_gta] {
            let (target, args, ico, idx) = read_lnk(gta_lnk);
            assert_eq!(norm_path(Path::new(&target)), norm_path(&exe));
            assert_eq!(args, "--quick-play");
            assert_eq!(norm_path(Path::new(&ico)), norm_path(&icon));
            assert_eq!(idx, 0);
        }
        for port_lnk in [&desk_port, &sm_port] {
            let (target, args, ico, idx) = read_lnk(port_lnk);
            assert_eq!(norm_path(Path::new(&target)), norm_path(&exe));
            assert_eq!(args, "");
            assert_eq!(norm_path(Path::new(&ico)), norm_path(&exe));
            assert_eq!(idx, 0);
        }

        // Corrupt arguments & icon on both Desktop shortcuts, then verify repair fixes them
        write_windows_shortcut_unicode(&desk_gta, &exe, "", &app_dir, "stale", &exe).unwrap();
        write_windows_shortcut_unicode(&desk_port, &exe, "--quick-play", &app_dir, "stale", &icon).unwrap();
        create_windows_shortcuts_in_dirs(Some(&desk), Some(&progs), &exe, &icon).unwrap();

        let (t1, a1, i1, _) = read_lnk(&desk_gta);
        assert_eq!(norm_path(Path::new(&t1)), norm_path(&exe));
        assert_eq!(a1, "--quick-play");
        assert_eq!(norm_path(Path::new(&i1)), norm_path(&icon));

        let (t2, a2, i2, _) = read_lnk(&desk_port);
        assert_eq!(norm_path(Path::new(&t2)), norm_path(&exe));
        assert_eq!(a2, "");
        assert_eq!(norm_path(Path::new(&i2)), norm_path(&exe));
    }

    #[test]
    fn discover_existing_port_dir_checks_sibling_drives_appdata_and_shortcuts() {
        let temp = tempfile::tempdir().unwrap();
        let game_dir = temp.path().join("GTA 6").join("Game Files");
        let sibling_port = temp.path().join("GTA 6").join("DukkanGames Port");
        let drive_port = temp.path().join("DriveD").join("GTA 6").join("DukkanGames Port");
        let appdata_port = temp.path().join("AppDataPort");
        let shortcut_dir = temp.path().join("ShortcutPort");
        for d in [&game_dir, &drive_port, &appdata_port, &shortcut_dir] {
            fs::create_dir_all(d).unwrap();
        }
        let shortcut_exe = shortcut_dir.join("DukkanGamesPort.exe");
        fs::write(&shortcut_exe, b"MZ").unwrap();

        // 4) Fallback to shortcut target parent
        let found_shortcut = discover_existing_port_dir_with_candidates(
            Some(&game_dir),
            std::slice::from_ref(&drive_port),
            &appdata_port,
            std::slice::from_ref(&shortcut_exe),
        );
        assert_eq!(found_shortcut.as_deref(), Some(shortcut_dir.as_path()));

        // 3) AppData Port takes precedence over shortcut
        fs::write(appdata_port.join("DukkanGamesPort.exe"), b"MZ").unwrap();
        let found_appdata = discover_existing_port_dir_with_candidates(
            Some(&game_dir),
            std::slice::from_ref(&drive_port),
            &appdata_port,
            std::slice::from_ref(&shortcut_exe),
        );
        assert_eq!(found_appdata.as_deref(), Some(appdata_port.as_path()));

        // 2) Fixed drive GTA 6\DukkanGames Port takes precedence over AppData
        fs::write(drive_port.join("DukkanGamesPort.exe"), b"MZ").unwrap();
        let found_drive = discover_existing_port_dir_with_candidates(
            Some(&game_dir),
            std::slice::from_ref(&drive_port),
            &appdata_port,
            std::slice::from_ref(&shortcut_exe),
        );
        assert_eq!(found_drive.as_deref(), Some(drive_port.as_path()));

        // 1) Sibling DukkanGames Port beside preferred Game Files wins first
        fs::create_dir_all(&sibling_port).unwrap();
        fs::write(sibling_port.join("DukkanGamesPort.exe"), b"MZ").unwrap();
        let found_sibling = discover_existing_port_dir_with_candidates(
            Some(&game_dir),
            std::slice::from_ref(&drive_port),
            &appdata_port,
            std::slice::from_ref(&shortcut_exe),
        );
        assert_eq!(found_sibling.as_deref(), Some(sibling_port.as_path()));
    }

    #[test]
    fn detect_installed_port_version_uses_changelog_and_structural_fallbacks() {
        let temp = tempfile::tempdir().unwrap();
        let port = temp.path().join("Port");
        fs::create_dir_all(&port).unwrap();
        assert!(detect_installed_port_version(&port).is_none());

        fs::write(port.join("DukkanGamesPort.exe"), b"MZ-synthetic").unwrap();
        fs::write(port.join("DukkanGamesEngine.exe"), b"MZ-engine").unwrap();
        assert_eq!(
            detect_installed_port_version(&port).as_deref(),
            Some("0.8.4-dukkangames.2")
        );

        fs::write(
            port.join("CHANGELOG.md"),
            "# Changelog\n\n## v0.8.4-dukkangames.2 - 2026-11-01\n- Fixes\n",
        )
        .unwrap();
        assert_eq!(
            detect_installed_port_version(&port).as_deref(),
            Some("0.8.4-dukkangames.2")
        );

        fs::write(
            port.join("CHANGELOG.md"),
            "# Changelog\n\n## 1.0.0-exp.1\n- Native PC engine\n",
        )
        .unwrap();
        assert_eq!(
            detect_installed_port_version(&port).as_deref(),
            Some("1.0.0-exp.1")
        );
    }

    #[test]
    fn bridge_preflight_checks_same_drive_and_split_drive_space_and_blocks_shortage() {
        struct MockDisk(Vec<(String, u64)>);
        impl crate::preflight::DiskSpaceProvider for MockDisk {
            fn available_bytes(&self, path: &Path) -> Result<u64> {
                let s = path.to_string_lossy().to_ascii_lowercase();
                for (needle, bytes) in &self.0 {
                    if s.contains(&needle.to_ascii_lowercase()) {
                        return Ok(*bytes);
                    }
                }
                Ok(0)
            }
        }

        let temp = tempfile::tempdir().unwrap();
        let port = temp.path().join("SameDrive").join("DukkanGames Port");
        fs::create_dir_all(&port).unwrap();
        fs::write(port.join("DukkanGamesPort.exe"), b"MZ").unwrap();
        fs::write(port.join("DukkanGamesEngine.exe"), b"MZ").unwrap();
        fs::create_dir_all(port.join("cache-v06")).unwrap();

        let ready_rebar = crate::preflight::RebarStatus {
            status: "ready".to_owned(),
            eligible: true,
            windows_build: 26100,
            needs_dev_mode: false,
            dev_mode_enabled: true,
            gpu_name: Some("NVIDIA GeForce RTX 4070".to_owned()),
            adapter_luid: None,
            driver_version: None,
            reason: String::new(),
        };

        // Same-drive case: 11.9 GiB free -> blocked (needs 12 GiB)
        let mirror_same = temp.path().join("SameDrive").join("save-backups");
        let low_disk = MockDisk(vec![("SameDrive".to_owned(), 11 * 1024 * 1024 * 1024)]);
        let low_rep = inspect_port_bridge_upgrade_with_rebar(
            &port,
            Some("v1.0.0-exp.1"),
            &mirror_same,
            &low_disk,
            ready_rebar.clone(),
        );
        assert!(low_rep.bridge_required);
        assert_eq!(low_rep.existing_version.as_deref(), Some("0.8.4-dukkangames.2"));
        assert_eq!(low_rep.target_version, "1.0.0-exp.1");
        assert_eq!(low_rep.port_required_bytes, 12 * 1024 * 1024 * 1024);
        assert_eq!(low_rep.cache_required_bytes, 12 * 1024 * 1024 * 1024);
        assert!(!low_rep.space_ok);
        assert_eq!(low_rep.shortage_bytes, 1024 * 1024 * 1024);
        assert!(low_rep.has_old_shaders);

        // Same-drive case: 12 GiB free -> passes
        let ok_disk = MockDisk(vec![("SameDrive".to_owned(), 12 * 1024 * 1024 * 1024)]);
        let ok_rep = inspect_port_bridge_upgrade_with_rebar(
            &port,
            None,
            &mirror_same,
            &ok_disk,
            ready_rebar.clone(),
        );
        assert!(ok_rep.space_ok);
        assert_eq!(ok_rep.shortage_bytes, 0);

        // Split-drive case: simulate G:\DukkanGames Port + D:\Cache\cache-v06 + C:\Local\save-backups
        // Using drive-prefixed paths on Windows (or distinct drive_label_for_path strings)
        let g_port = temp.path().join("G_Port");
        fs::create_dir_all(g_port.join("data/7952987A/saves")).unwrap();
        fs::write(g_port.join("data/7952987A/saves/slot.dat"), b"save").unwrap();
        fs::write(g_port.join("DukkanGamesPort.exe"), b"MZ").unwrap();
        fs::write(g_port.join("DukkanGamesEngine.exe"), b"MZ").unwrap();
        fs::write(
            g_port.join("launcher-config.json"),
            r#"{"paths":{"cacheDir":"D:\\CustomCache\\cache"}}"#,
        )
        .unwrap();

        let split_disk = MockDisk(vec![
            ("G_Port".to_owned(), 8 * 1024 * 1024 * 1024),
            ("CustomCache".to_owned(), 8 * 1024 * 1024 * 1024), // short of 9 GiB!
            ("E_Mirror".to_owned(), 512 * 1024 * 1024),
        ]);
        let e_mirror = PathBuf::from(r"E:\E_Mirror\save-backups");
        let split_rep = inspect_port_bridge_upgrade_with_rebar(
            &g_port,
            None,
            &e_mirror,
            &split_disk,
            ready_rebar.clone(),
        );
        assert!(split_rep.bridge_required);
        assert!(split_rep.has_existing_saves);
        assert_eq!(split_rep.port_required_bytes, 7 * 1024 * 1024 * 1024);
        assert_eq!(split_rep.cache_required_bytes, 9 * 1024 * 1024 * 1024);
        assert_eq!(split_rep.save_mirror_required_bytes, 256 * 1024 * 1024);
        assert_eq!(split_rep.cache_drive_label, "D:");
        assert_eq!(split_rep.save_mirror_drive_label, "E:");
        assert!(!split_rep.space_ok);
        assert_eq!(split_rep.failing_drive_label.as_deref(), Some("D:"));
        assert_eq!(split_rep.shortage_bytes, 1024 * 1024 * 1024);

        let mirror_short_disk = MockDisk(vec![
            ("G_Port".to_owned(), 7 * 1024 * 1024 * 1024),
            ("CustomCache".to_owned(), 9 * 1024 * 1024 * 1024),
            ("E_Mirror".to_owned(), 100 * 1024 * 1024), // short of 256 MiB!
        ]);
        let mirror_short_rep = inspect_port_bridge_upgrade_with_rebar(
            &g_port,
            None,
            &e_mirror,
            &mirror_short_disk,
            ready_rebar.clone(),
        );
        assert!(!mirror_short_rep.space_ok);
        assert_eq!(mirror_short_rep.failing_drive_label.as_deref(), Some("E:"));
        assert_eq!(mirror_short_rep.shortage_bytes, 156 * 1024 * 1024);

        let split_ok_disk = MockDisk(vec![
            ("G_Port".to_owned(), 7 * 1024 * 1024 * 1024),
            ("CustomCache".to_owned(), 9 * 1024 * 1024 * 1024),
            ("E_Mirror".to_owned(), 256 * 1024 * 1024),
        ]);
        let split_ok_rep = inspect_port_bridge_upgrade_with_rebar(
            &g_port,
            None,
            &e_mirror,
            &split_ok_disk,
            ready_rebar,
        );
        assert!(split_ok_rep.space_ok);
    }

    #[test]
    fn bridge_snapshot_captures_strict_allowlist_and_pre_v1_config_without_clobbering_on_v1() {
        let temp = tempfile::tempdir().unwrap();
        let port = temp.path().join("Port");
        fs::create_dir_all(port.join("shader-replace/6_10")).unwrap();
        fs::create_dir_all(port.join("shader-replace/nvidia-od")).unwrap();
        fs::create_dir_all(port.join("scripts")).unwrap();
        fs::create_dir_all(port.join("cache-v06/shaders")).unwrap();
        fs::create_dir_all(port.join("data/7952987A/saves")).unwrap();

        // Allowed v0.8.4 release files
        fs::write(port.join("DukkanGamesPort.exe"), b"port-084").unwrap();
        fs::write(port.join("DukkanGamesEngine.exe"), b"engine-084").unwrap();
        fs::write(port.join("CHANGELOG.md"), "## v0.8.4-dukkangames.2\n").unwrap();
        fs::write(port.join("scripts/helper.ps1"), b"echo ok").unwrap();
        fs::write(
            port.join("shader-replace/6_10/0123456789abcdef.compute.dxil"),
            b"dxil-084",
        )
        .unwrap();
        fs::write(
            port.join("shader-replace/nvidia-od/191ecaed66eea3b1.compute.dxil"),
            b"od-084",
        )
        .unwrap();

        // Excluded files that MUST NOT appear in manifest.json or snapshot
        fs::write(port.join("SDL3.dll"), b"sdl3").unwrap();
        fs::write(port.join("bindings.ini"), b"bind=1").unwrap();
        fs::write(port.join("custom.mappings.json"), b"{}").unwrap();
        fs::write(port.join("shader-replace/notes.txt"), b"txt").unwrap();
        fs::write(port.join("shader-replace/bad.hlsl"), b"hlsl").unwrap();
        fs::write(port.join("shader-replace/.shader-pack-version"), b"1").unwrap();
        fs::write(port.join("engine-meta.json"), b"{}").unwrap();
        fs::write(port.join("shader-manifest.json"), b"{}").unwrap();
        fs::write(port.join("shader-prep-receipt.json"), b"{}").unwrap();
        fs::write(port.join("lmb.toml"), b"x=1").unwrap();
        fs::write(port.join("cache-v06/shaders/shaders.data"), b"old-shaders").unwrap();
        fs::write(port.join("data/7952987A/saves/slot0.sav"), b"player-save").unwrap();

        let original_cfg = br#"{"launch":{"engine":"classic","autoTuneMode":"dukkan-enhanced-2","dualsenseSpeaker":true}}"#;
        fs::write(port.join("launcher-config.json"), original_cfg).unwrap();

        let captured = capture_bridge_previous_update_snapshot(
            &port,
            "0.8.4-dukkangames.2",
            "1.0.0-exp.1",
        )
        .unwrap();
        assert!(captured);

        let backup_dir = port.join("previous-update-backup");
        let manifest_raw = fs::read_to_string(backup_dir.join("manifest.json")).unwrap();
        let manifest: BridgePreviousUpdateManifest = serde_json::from_str(&manifest_raw).unwrap();
        assert_eq!(manifest.schema_version, 1);
        assert_eq!(manifest.previous_version, "0.8.4-dukkangames.2");
        assert_eq!(manifest.target_version, "1.0.0-exp.1");

        let rels: Vec<&str> = manifest.files.iter().map(|f| f.rel_path.as_str()).collect();
        assert!(rels.contains(&"DukkanGamesPort.exe"));
        assert!(rels.contains(&"DukkanGamesEngine.exe"));
        assert!(rels.contains(&"CHANGELOG.md"));
        assert!(rels.contains(&"scripts/helper.ps1"));
        assert!(rels.contains(&"shader-replace/6_10/0123456789abcdef.compute.dxil"));
        assert!(rels.contains(&"shader-replace/nvidia-od/191ecaed66eea3b1.compute.dxil"));

        for excluded in [
            "SDL3.dll",
            "bindings.ini",
            "custom.mappings.json",
            "launcher-config.json",
            "pre-v1-launcher-config.json",
            "shader-replace/notes.txt",
            "shader-replace/bad.hlsl",
            "shader-replace/.shader-pack-version",
            "engine-meta.json",
            "shader-manifest.json",
            "shader-prep-receipt.json",
            "lmb.toml",
        ] {
            assert!(!rels.contains(&excluded), "unexpected file in snapshot manifest: {excluded}");
        }
        assert!(!backup_dir.join("SDL3.dll").exists());
        assert!(!backup_dir.join("bindings.ini").exists());
        assert!(!backup_dir.join("shader-replace/notes.txt").exists());

        // pre-v1-launcher-config.json must be captured byte-for-byte outside manifest.json.files
        assert_eq!(
            fs::read(backup_dir.join("pre-v1-launcher-config.json")).unwrap(),
            original_cfg
        );

        // Now simulate v1 extraction: saves & old shaders stay intact, and v1 reinstall does not clobber v0.8.4 backup
        let zip_path = temp.path().join("v1.zip");
        {
            let f = File::create(&zip_path).unwrap();
            let mut zw = zip::ZipWriter::new(f);
            let opts = SimpleFileOptions::default();
            zw.start_file("DukkanGamesPort.exe", opts).unwrap();
            zw.write_all(b"port-v1").unwrap();
            zw.start_file("DukkanGamesEngine.exe", opts).unwrap();
            zw.write_all(b"engine-v1").unwrap();
            zw.start_file("CHANGELOG.md", opts).unwrap();
            zw.write_all(b"## 1.0.0-exp.1\n").unwrap();
            zw.start_file("native/tequila_native.dll", opts).unwrap();
            zw.write_all(b"native-dll").unwrap();
            zw.start_file("cache-v06/shaders/shaders.data", opts).unwrap();
            zw.write_all(b"WIPED").unwrap();
            zw.start_file("data/7952987A/saves/slot0.sav", opts).unwrap();
            zw.write_all(b"WIPED").unwrap();
            zw.finish().unwrap();
        }
        safe_extract_zip(&zip_path, &port).unwrap();
        assert_eq!(
            fs::read(port.join("cache-v06/shaders/shaders.data")).unwrap(),
            b"old-shaders"
        );
        assert_eq!(
            fs::read(port.join("data/7952987A/saves/slot0.sav")).unwrap(),
            b"player-save"
        );

        // On v1 already, detect_installed_port_version reports 1.0.0-exp.1 (major >= 1), so bridge is NOT re-triggered
        let ver_after = detect_installed_port_version(&port).unwrap();
        assert_eq!(parse_port_major_minor_patch(&ver_after), Some((1, 0, 0)));
        assert_eq!(
            fs::read(backup_dir.join("DukkanGamesPort.exe")).unwrap(),
            b"port-084"
        );
    }

    #[test]
    fn select_target_port_release_splits_v1_and_compat_tracks_cleanly() {
        let mk = |tag: &str, draft: bool, prerelease: bool| GitHubReleaseApi {
            tag_name: tag.to_owned(),
            draft,
            prerelease,
            assets: vec![
                GitHubAssetApi {
                    name: PORT_ASSET_NAME.to_owned(),
                    browser_download_url: format!("https://github.com/Lhbsh12/dukkangames-port/releases/download/{tag}/{PORT_ASSET_NAME}"),
                    size: 100,
                },
                GitHubAssetApi {
                    name: CHECKSUMS_NAME.to_owned(),
                    browser_download_url: format!("https://github.com/Lhbsh12/dukkangames-port/releases/download/{tag}/{CHECKSUMS_NAME}"),
                    size: 50,
                },
                GitHubAssetApi {
                    name: CHECKSUMS_SIG_NAME.to_owned(),
                    browser_download_url: format!("https://github.com/Lhbsh12/dukkangames-port/releases/download/{tag}/{CHECKSUMS_SIG_NAME}"),
                    size: 50,
                },
            ],
        };
        let list = vec![
            mk("v0.8.4-dukkangames.2", false, false),
            mk("v0.8.4-dukkangames.3", false, false),
            mk("v1.0.0-exp.1", false, true),
            mk("v1.0.0-dukkangames.1", false, false),
            mk("v1.1.0-dukkangames.1", true, false),
        ];

        let v1 = select_target_port_release(list.clone(), true).unwrap();
        assert_eq!(v1.tag_name, "v1.0.0-dukkangames.1");

        let compat = select_target_port_release(list, false).unwrap();
        assert_eq!(compat.tag_name, "v0.8.4-dukkangames.3");
    }

    #[test]
    fn bridge_preflight_reports_rebar_ineligibility_and_default_v1_target() {
        struct MockDisk(u64);
        impl crate::preflight::DiskSpaceProvider for MockDisk {
            fn available_bytes(&self, _path: &Path) -> Result<u64> {
                Ok(self.0)
            }
        }
        let temp = tempfile::tempdir().unwrap();
        let port = temp.path().join("DukkanGames Port");
        fs::create_dir_all(&port).unwrap();
        fs::write(port.join("DukkanGamesPort.exe"), b"MZ").unwrap();
        fs::write(port.join("DukkanGamesEngine.exe"), b"MZ").unwrap();
        let blocked_rebar = crate::preflight::classify_rebar_status(
            "NVIDIA GeForce RTX 4070",
            0x10de,
            26100,
            true,
            crate::preflight::RebarProbe::NvapiSmallAperture(256 << 20),
        );
        let rep = inspect_port_bridge_upgrade_with_rebar(
            &port,
            None,
            &temp.path().join("mirror"),
            &MockDisk(40 * 1024 * 1024 * 1024),
            blocked_rebar,
        );
        assert!(rep.bridge_required);
        assert_eq!(rep.target_version, DEFAULT_V1_TARGET_VERSION);
        assert!(rep.space_ok);
        assert!(!rep.rebar.eligible);
        assert_eq!(rep.rebar.status, "compat_only");
        // Compat-only PCs build cache-classic/ (~2.65 GB) instead of Native cache-native/
        assert_eq!(rep.port_required_bytes, BRIDGE_CLASSIC_SAME_DRIVE_BYTES);
        assert_eq!(rep.cache_required_bytes, BRIDGE_CLASSIC_SAME_DRIVE_BYTES);

        // Same-drive compat_only passes at 7 GiB (would fail Native 12 GiB) and fails below 7 GiB
        let compat_7g = inspect_port_bridge_upgrade_with_rebar(
            &port,
            None,
            &temp.path().join("mirror"),
            &MockDisk(BRIDGE_CLASSIC_SAME_DRIVE_BYTES),
            rep.rebar.clone(),
        );
        assert!(compat_7g.bridge_required);
        assert!(compat_7g.space_ok);
        assert_eq!(compat_7g.shortage_bytes, 0);

        let compat_6g = inspect_port_bridge_upgrade_with_rebar(
            &port,
            None,
            &temp.path().join("mirror"),
            &MockDisk(6 * 1024 * 1024 * 1024),
            rep.rebar.clone(),
        );
        assert!(compat_6g.bridge_required);
        assert!(!compat_6g.space_ok);
        assert_eq!(compat_6g.shortage_bytes, 1024 * 1024 * 1024);

        // dev_mode_needed PCs also scale to Classic headroom until Dev Mode is enabled
        let dev_needed_rebar = crate::preflight::classify_rebar_status(
            "NVIDIA GeForce RTX 4070",
            0x10de,
            22631,
            false,
            crate::preflight::RebarProbe::PciLargeBar(8 << 30),
        );
        assert_eq!(dev_needed_rebar.status, "dev_mode_needed");
        let dev_rep = inspect_port_bridge_upgrade_with_rebar(
            &port,
            None,
            &temp.path().join("mirror"),
            &MockDisk(BRIDGE_CLASSIC_SAME_DRIVE_BYTES),
            dev_needed_rebar.clone(),
        );
        assert!(dev_rep.bridge_required);
        assert!(dev_rep.space_ok);
        assert_eq!(dev_rep.port_required_bytes, BRIDGE_CLASSIC_SAME_DRIVE_BYTES);

        // Split-drive compat_only scales cache drive requirement to 3.5 GiB (matching bridge-084)
        fs::write(
            port.join("launcher-config.json"),
            r#"{"paths":{"cacheDir":"D:\\ClassicCache\\cache"}}"#,
        )
        .unwrap();
        struct SplitMockDisk(u64, u64);
        impl crate::preflight::DiskSpaceProvider for SplitMockDisk {
            fn available_bytes(&self, path: &Path) -> Result<u64> {
                if path.to_string_lossy().to_ascii_lowercase().contains("classiccache") {
                    Ok(self.1)
                } else {
                    Ok(self.0)
                }
            }
        }
        let split_ok = inspect_port_bridge_upgrade_with_rebar(
            &port,
            None,
            &temp.path().join("mirror"),
            &SplitMockDisk(BRIDGE_PORT_DRIVE_BYTES, BRIDGE_CLASSIC_CACHE_DRIVE_BYTES),
            rep.rebar.clone(),
        );
        assert!(split_ok.space_ok);
        assert_eq!(split_ok.port_required_bytes, BRIDGE_PORT_DRIVE_BYTES);
        assert_eq!(split_ok.cache_required_bytes, BRIDGE_CLASSIC_CACHE_DRIVE_BYTES);

        let split_short = inspect_port_bridge_upgrade_with_rebar(
            &port,
            None,
            &temp.path().join("mirror"),
            &SplitMockDisk(BRIDGE_PORT_DRIVE_BYTES, 3 * 1024 * 1024 * 1024),
            rep.rebar,
        );
        assert!(!split_short.space_ok);
        assert_eq!(split_short.failing_drive_label.as_deref(), Some("D:"));
        assert_eq!(
            split_short.shortage_bytes,
            BRIDGE_CLASSIC_CACHE_DRIVE_BYTES - 3 * 1024 * 1024 * 1024
        );
    }

    #[test]
    fn validate_installed_port_minimum_allows_v084_compat_when_manifest_min_is_v1() {
        // Compatibility Edition (want_v1 = false) must NOT fail when minPortVersion is bumped to 1.0.0
        assert!(
            validate_installed_port_minimum("v0.8.4-dukkangames.3", Some("1.0.0"), false).is_ok()
        );
        assert!(
            validate_installed_port_minimum("v0.8.4-dukkangames.2", Some("1.0.0-dukkangames.1"), false)
                .is_ok()
        );
        // Still rejects ancient builds below the 0.8.4 compat floor
        assert!(validate_installed_port_minimum("v0.7.0", Some("1.0.0"), false).is_err());
        assert!(validate_installed_port_minimum("v0.8.3", Some("0.8.4"), false).is_err());
        // Engine v1 track (want_v1 = true) still enforces 1.0.0 strictly
        assert!(
            validate_installed_port_minimum("v0.8.4-dukkangames.3", Some("1.0.0"), true).is_err()
        );
        assert!(
            validate_installed_port_minimum("v1.0.0-dukkangames.1", Some("1.0.0"), true).is_ok()
        );
        assert!(validate_installed_port_minimum("v0.8.4-dukkangames.3", None, false).is_ok());
    }

    #[test]
    fn bridge_stay_finalize_preserves_existing_v084_config_and_launches_cleanly() {
        let temp = tempfile::tempdir().unwrap();
        let cfg_path = temp.path().join("setup-config.json");
        let port_dir = temp.path().join("DukkanGames Port");
        let game_dir = temp.path().join("Game Files");
        fs::create_dir_all(port_dir.join("data/7952987A/saves")).unwrap();
        fs::create_dir_all(port_dir.join("cache-v06/shaders")).unwrap();
        fs::create_dir_all(&game_dir).unwrap();

        let port_exe = port_dir.join("DukkanGamesPort.exe");
        fs::write(&port_exe, b"MZ-v084-port").unwrap();
        fs::write(port_dir.join("DukkanGamesEngine.exe"), b"MZ-v084-engine").unwrap();
        fs::write(port_dir.join("data/7952987A/saves/slot0.sav"), b"v084-save").unwrap();
        fs::write(port_dir.join("cache-v06/shaders/shaders.data"), b"v084-shaders").unwrap();

        let existing_cfg = br#"{
  "autoTuneMode": "dukkan-enhanced-2",
  "paths": {
    "gameDir": "G:\\GTA 6\\Game Files",
    "dataDir": "G:\\GTA 6\\DukkanGames Port\\data",
    "cacheDir": "E:\\CustomCache\\cache-v06"
  },
  "launch": {
    "streamBudget": 4096
  }
}
"#;
        let portable_cfg_path = port_dir.join("launcher-config.json");
        fs::write(&portable_cfg_path, existing_cfg).unwrap();

        // Simulate Stay on Current Version -> Close & Open GTA 6 in DukkanGames Port
        let exe = prepare_port_launch_config(
            &cfg_path,
            &port_dir,
            "en",
            Some(&game_dir.to_string_lossy()),
            true,
        )
        .unwrap();
        assert_eq!(exe, port_exe);
        // Existing v0.8.4 portable config must be untouched byte-for-byte
        assert_eq!(fs::read(&portable_cfg_path).unwrap(), existing_cfg);
        assert_eq!(
            fs::read(port_dir.join("data/7952987A/saves/slot0.sav")).unwrap(),
            b"v084-save"
        );
        assert_eq!(
            fs::read(port_dir.join("cache-v06/shaders/shaders.data")).unwrap(),
            b"v084-shaders"
        );

        // If an older v0.8.4 install had no launcher-config.json yet, staying and launching still links Game Files cleanly
        fs::remove_file(&portable_cfg_path).unwrap();
        let exe2 = prepare_port_launch_config(
            &cfg_path,
            &port_dir,
            "ar",
            Some(&game_dir.to_string_lossy()),
            true,
        )
        .unwrap();
        assert_eq!(exe2, port_exe);
        let written: serde_json::Value =
            serde_json::from_slice(&fs::read(&portable_cfg_path).unwrap()).unwrap();
        assert_eq!(
            written["paths"]["gameDir"].as_str(),
            Some(game_dir.to_string_lossy().as_ref())
        );
    }
}
