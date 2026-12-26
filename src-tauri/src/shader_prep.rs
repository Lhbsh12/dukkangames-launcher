//! Mandatory pre-compiled shader verification and completion receipt storage.
//!
//! Pre-compilation (`DukkanGamesEngine.exe prepare-shaders --pipelines`) warms
//! the two-level disk cache `<cacheDir>/shaders/<2-hex>/<62-hex>`. Completion is
//! recorded atomically in `<base>/shader-prep-receipt-v08.json` and re-required only
//! when GPU/driver, Port engine build, `shader-replace/`, game files, or cache
//! paths change, or when the shader cache folder becomes empty.
//! Note: per-shader PostFX toggles (`depth_of_field`, `vignette`, `dark_edges`,
//! `heat_haze`) are keyed lazily at runtime and do NOT invalidate this receipt.

use std::{
    fs::{self, File},
    io::Read,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{
    config::{self, Config, GAME_EXE},
    hardware::GpuDriverInfo,
    pcsetup, settings,
};

pub const RECEIPT_SCHEMA_VERSION: u32 = 2;
pub const RECEIPT_FILENAME: &str = "shader-prep-receipt-v08.json";
const SHADER_ABI_SIG: &str = concat!("lmb-v070-packfile-v4:", env!("DUKKAN_SHADER_ABI_SIG"));
const PACKFILE_HEADER_BYTES: u64 = 52;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShaderPrepFingerprint {
    pub schema_version: u32,
    pub gpu: String,
    pub driver_id: String,
    pub build_id: String,
    pub engine_identity: String,
    pub shader_replace_sig: String,
    pub game_sig: String,
    pub cache_dir: String,
    #[serde(default)]
    pub shader_abi_sig: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub engine_shader_abi: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShaderPrepReceipt {
    pub fingerprint: ShaderPrepFingerprint,
    pub completed_at_unix: u64,
    pub translated: Option<u64>,
    pub total: Option<u64>,
    pub pipelines: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ShaderPrepStatus {
    pub verified: bool,
    pub reason: &'static str,
    pub cache_has_entries: bool,
    pub completed_at_unix: Option<u64>,
    pub space_ok: bool,
    pub space_drive: Option<String>,
    pub space_free_bytes: Option<u64>,
    pub space_required_bytes: Option<u64>,
    pub space_shortage_bytes: Option<u64>,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct LocalGameMeta {
    data_version: String,
    roots_hash: String,
}

pub fn receipt_path(base: &Path) -> PathBuf {
    base.join(RECEIPT_FILENAME)
}

fn strip_verbatim_prefix(raw: &str) -> std::borrow::Cow<'_, str> {
    if let Some(rest) = raw
        .strip_prefix(r"\\?\UNC\")
        .or_else(|| raw.strip_prefix(r"\\?\unc\"))
    {
        std::borrow::Cow::Owned(format!(r"\\{rest}"))
    } else if let Some(rest) = raw.strip_prefix(r"\\?\") {
        std::borrow::Cow::Borrowed(rest)
    } else {
        std::borrow::Cow::Borrowed(raw)
    }
}

fn normalize_path_key(path: &Path) -> String {
    let resolved = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let lossy = resolved.to_string_lossy();
    strip_verbatim_prefix(lossy.as_ref())
        .trim_end_matches(['\\', '/'])
        .to_ascii_lowercase()
}

fn embedded_shader_abi(exe: &Path) -> Option<String> {
    const PREFIX: &[u8] = b"DUKKAN-SHADER-ABI:";
    const HEX_LEN: usize = 64;
    const MAX_SCAN_BYTES: u64 = 128 * 1024 * 1024;
    let mut file = File::open(exe).ok()?;
    let mut carry: Vec<u8> = Vec::new();
    let mut buf = [0u8; 64 * 1024];
    let mut total_read = 0u64;
    let window_need = PREFIX.len() + HEX_LEN + 1;
    loop {
        let remaining = MAX_SCAN_BYTES.saturating_sub(total_read);
        if remaining == 0 {
            return None;
        }
        let to_read = (buf.len() as u64).min(remaining) as usize;
        let n = file.read(&mut buf[..to_read]).ok()?;
        if n == 0 {
            return None;
        }
        total_read += n as u64;
        carry.extend_from_slice(&buf[..n]);
        let mut idx = 0usize;
        while let Some(pos) = carry[idx..]
            .windows(PREFIX.len())
            .position(|w| w == PREFIX)
        {
            let abs = idx + pos + PREFIX.len();
            if let Some(tail) = carry.get(abs..abs + HEX_LEN + 1) {
                if tail[..HEX_LEN].iter().all(u8::is_ascii_hexdigit) && tail[HEX_LEN] == b';' {
                    return std::str::from_utf8(&tail[..HEX_LEN])
                        .ok()
                        .map(str::to_ascii_lowercase);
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

fn file_stamp(path: &Path) -> (u64, u64) {
    let Ok(meta) = fs::metadata(path) else {
        return (0, 0);
    };
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs());
    (meta.len(), mtime)
}

fn collect_shader_replace_entries(
    base: &Path,
    dir: &Path,
    depth: usize,
    out: &mut Vec<(String, PathBuf)>,
) {
    let Ok(read_dir) = fs::read_dir(dir) else {
        return;
    };
    for entry in read_dir.flatten() {
        let path = entry.path();
        let Ok(sym_meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if sym_meta.is_symlink() {
            continue;
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            if sym_meta.file_attributes() & 0x400 != 0 {
                continue;
            }
        }
        if sym_meta.is_dir() {
            if depth < 2 {
                collect_shader_replace_entries(base, &path, depth + 1, out);
            }
            continue;
        }
        let Ok(meta) = fs::metadata(&path) else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let rel = path
            .strip_prefix(base)
            .unwrap_or(&path)
            .to_string_lossy()
            .replace('\\', "/")
            .to_ascii_lowercase();
        out.push((rel, path));
    }
}

fn shader_replace_signature(config: &Config, root: &Path) -> String {
    if config.launch.shader_replace_mode == "native" {
        return String::from("native:LARP_SHADER_REPLACE=0");
    }
    let Some(dir) = pcsetup::resolve_shader_replace_dir(config, root) else {
        return String::from("native:LARP_SHADER_REPLACE=0");
    };
    let dir_key = normalize_path_key(&dir);
    let mut entries: Vec<(String, PathBuf)> = Vec::new();
    collect_shader_replace_entries(&dir, &dir, 0, &mut entries);
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    if config.launch.shader_replace_mode != "pack"
        && !entries.iter().any(|(name, _)| name.ends_with(".dxil"))
    {
        return String::from("native:LARP_SHADER_REPLACE=0");
    }
    let mut hasher = Sha256::new();
    hasher.update(dir_key.as_bytes());
    let mut buf = [0u8; 64 * 1024];
    for (name, path) in entries {
        hasher.update(b"\0");
        hasher.update(name.as_bytes());
        let Ok(mut file) = File::open(&path) else {
            return format!("!READ_ERR:{name}");
        };
        let mut total_len = 0u64;
        loop {
            match file.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    total_len += n as u64;
                    hasher.update(&buf[..n]);
                }
                Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => return format!("!READ_ERR:{name}"),
            }
        }
        hasher.update(total_len.to_le_bytes());
    }
    format!("{dir_key}|{:x}", hasher.finalize())
}

fn game_signature(game_dir: &Path) -> String {
    let dir_key = normalize_path_key(game_dir);
    let (exe_len, exe_mtime) = file_stamp(&game_dir.join(GAME_EXE));
    let meta: LocalGameMeta = fs::read(game_dir.join(".dukkan-game-meta.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default();
    format!(
        "{dir_key}|{}|{}|{exe_len}:{exe_mtime}",
        meta.data_version.trim(),
        meta.roots_hash.trim()
    )
}

pub fn effective_cache_dir(config: &Config, root: &Path) -> PathBuf {
    if let Ok(doc) = crate::lmb_settings::load_doc(root) {
        if let Some(meta_dir) = doc
            .get("meta", "cache_dir")
            .and_then(larp_settings_core::toml::LmbValue::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
        {
            if config::validate_path("cacheDir", &meta_dir).is_ok()
                && !crate::storage::has_reparse_component(&meta_dir)
            {
                return meta_dir;
            }
        }
    }
    config.paths.cache_dir.clone()
}

/// Computes the deterministic shader-preparation fingerprint for `config`.
pub fn compute_fingerprint_with_hardware(
    config: &Config,
    root: &Path,
    hw: &GpuDriverInfo,
) -> ShaderPrepFingerprint {
    let resolved_exe = crate::process::resolve_cpu_variant_exe(&config.paths.larp_exe);
    let exe_key = normalize_path_key(&resolved_exe);
    let (exe_len, exe_mtime) = file_stamp(&resolved_exe);
    let raw_cache = effective_cache_dir(config, root);
    let resolved_cache = config::resolve_v07_cache_dir(&raw_cache);
    let cache_abs = config::absolute(&resolved_cache).unwrap_or(resolved_cache);
    ShaderPrepFingerprint {
        schema_version: RECEIPT_SCHEMA_VERSION,
        gpu: hw.gpu.trim().to_owned(),
        driver_id: hw.driver_id.trim().to_owned(),
        build_id: env!("DUKKAN_PORT_BUILD_ID").to_owned(),
        engine_identity: format!("{exe_key}|{exe_len}:{exe_mtime}"),
        shader_replace_sig: shader_replace_signature(config, root),
        game_sig: game_signature(&config.paths.game_dir),
        cache_dir: normalize_path_key(&cache_abs),
        shader_abi_sig: SHADER_ABI_SIG.to_owned(),
        engine_shader_abi: embedded_shader_abi(&resolved_exe).unwrap_or_default(),
    }
}

#[allow(dead_code)]
pub fn compute_fingerprint(config: &Config, root: &Path) -> ShaderPrepFingerprint {
    let hw = crate::hardware::detect_gpu_driver();
    compute_fingerprint_with_hardware(config, root, &hw)
}

/// Checks whether `<cache-v08>/shaders` contains either a non-empty LMB v0.7.0
/// packfile (`shaders.data` + `shaders.index` strictly larger than the 52-byte header)
/// or committed 2-level fanout entries (`<cache-v08>/shaders/<2-hex>/<62-hex>` when
/// `LARP_PACKFILE_CACHE=0`), ignoring temporary `.tmp-*` files, lock files, and stubs.
pub fn shader_cache_has_entries(cache_dir: &Path) -> bool {
    let resolved = config::resolve_v07_cache_dir(cache_dir);
    let shaders_dir = resolved.join("shaders");
    let data = shaders_dir.join("shaders.data");
    let index = shaders_dir.join("shaders.index");
    let packfile_populated = fs::metadata(&data).is_ok_and(|m| m.is_file() && m.len() > PACKFILE_HEADER_BYTES)
        && fs::metadata(&index).is_ok_and(|m| m.is_file() && m.len() > PACKFILE_HEADER_BYTES);
    if packfile_populated {
        return true;
    }

    let Ok(buckets) = fs::read_dir(&shaders_dir) else {
        return false;
    };
    for entry in buckets.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if !ft.is_dir()
            || name_str.len() != 2
            || !name_str.bytes().all(|b| b.is_ascii_hexdigit())
        {
            continue;
        }
        let Ok(inner) = fs::read_dir(entry.path()) else {
            continue;
        };
        for file in inner.flatten() {
            let inner_name = file.file_name();
            if inner_name.to_string_lossy().starts_with(".tmp-") {
                continue;
            }
            if file.metadata().is_ok_and(|m| m.is_file() && m.len() > 0) {
                return true;
            }
        }
    }
    false
}

pub fn load_receipt(base: &Path) -> Option<ShaderPrepReceipt> {
    let bytes = fs::read(receipt_path(base)).ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// Returns true if `<base>/shader-prep-receipt-v08.json` exists, parses cleanly,
/// matches the current `RECEIPT_SCHEMA_VERSION`, and carries a non-empty `shader_abi_sig`.
/// Used by safe cache cleanup to avoid deleting active v0.8.0+ shader caches.
pub fn has_valid_v08_receipt(base: &Path) -> bool {
    let Some(receipt) = load_receipt(base) else {
        return false;
    };
    receipt.fingerprint.schema_version == RECEIPT_SCHEMA_VERSION
        && !receipt.fingerprint.shader_abi_sig.trim().is_empty()
}

pub fn save_receipt_with_hardware(
    base: &Path,
    config: &Config,
    root: &Path,
    hw: &GpuDriverInfo,
    translated: Option<u64>,
    total: Option<u64>,
    pipelines: Option<u64>,
) -> Result<ShaderPrepReceipt> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let receipt = ShaderPrepReceipt {
        fingerprint: compute_fingerprint_with_hardware(config, root, hw),
        completed_at_unix: now,
        translated,
        total,
        pipelines,
    };
    let mut bytes = serde_json::to_vec_pretty(&receipt).context("Serializing shader prep receipt")?;
    bytes.push(b'\n');
    settings::atomic_write(&receipt_path(base), &bytes)?;
    Ok(receipt)
}

#[allow(dead_code)]
pub fn save_receipt(
    base: &Path,
    config: &Config,
    root: &Path,
    translated: Option<u64>,
    total: Option<u64>,
    pipelines: Option<u64>,
) -> Result<ShaderPrepReceipt> {
    let hw = crate::hardware::detect_gpu_driver();
    save_receipt_with_hardware(base, config, root, &hw, translated, total, pipelines)
}

pub fn clear_receipt(base: &Path) {
    let path = receipt_path(base);
    if path.exists() {
        let _ = fs::remove_file(path);
    }
}

fn paths_ready(config: &Config) -> bool {
    config.validate().is_ok()
        && config::validate_path("gameDir", &config.paths.game_dir).is_ok()
        && config::validate_path("larpExe", &config.paths.larp_exe).is_ok()
        && config::validate_path("cacheDir", &config.paths.cache_dir).is_ok()
        && config::validate_path("shaderReplace", &config.paths.shader_replace).is_ok()
}

fn unverified_status(
    cache_dir: &Path,
    reason: &'static str,
    cache_has_entries: bool,
    completed_at_unix: Option<u64>,
) -> ShaderPrepStatus {
    let resolved_cache = config::resolve_v07_cache_dir(cache_dir);
    let existing = pcsetup::dir_size_bytes_capped(
        &resolved_cache,
        crate::updater::NEW_SHADER_CACHE_TARGET_BYTES,
    );
    let needed = crate::updater::NEW_SHADER_CACHE_TARGET_BYTES
        .saturating_sub(existing)
        .max(crate::updater::MIN_UPDATE_CACHE_GROWTH_BYTES);
    let preflight = pcsetup::assess_space_requirements(&[(resolved_cache.as_path(), needed)]);
    let drive = preflight.drives.first();
    ShaderPrepStatus {
        verified: false,
        reason,
        cache_has_entries,
        completed_at_unix,
        space_ok: preflight.ok,
        space_drive: drive.map(|d| d.drive.clone()),
        space_free_bytes: drive.map(|d| d.free_bytes),
        space_required_bytes: drive.map(|d| d.required_bytes),
        space_shortage_bytes: drive.map(|d| d.shortage_bytes),
    }
}

pub fn check_with_hardware(
    base: &Path,
    config: &Config,
    root: &Path,
    hw: &GpuDriverInfo,
) -> ShaderPrepStatus {
    let eff_cache = effective_cache_dir(config, root);
    let cache_has_entries = shader_cache_has_entries(&eff_cache);
    if !paths_ready(config) {
        return ShaderPrepStatus {
            verified: false,
            reason: "missing_paths",
            cache_has_entries,
            completed_at_unix: None,
            space_ok: true,
            space_drive: None,
            space_free_bytes: None,
            space_required_bytes: None,
            space_shortage_bytes: None,
        };
    }

    let Some(receipt) = load_receipt(base) else {
        return unverified_status(&eff_cache, "never_prepared", cache_has_entries, None);
    };

    if receipt.fingerprint.schema_version != RECEIPT_SCHEMA_VERSION {
        return unverified_status(&eff_cache, "never_prepared", cache_has_entries, None);
    }

    let expected = compute_fingerprint_with_hardware(config, root, hw);
    let resolved_exe = crate::process::resolve_cpu_variant_exe(&config.paths.larp_exe);

    let reason = if receipt.fingerprint.cache_dir != expected.cache_dir {
        Some("cache_dir_changed")
    } else if receipt.fingerprint.game_sig != expected.game_sig {
        Some("game_changed")
    } else if receipt.fingerprint.gpu != expected.gpu {
        Some("gpu_changed")
    } else if receipt.fingerprint.driver_id != expected.driver_id {
        Some("driver_changed")
    } else if receipt.fingerprint.shader_replace_sig != expected.shader_replace_sig {
        Some("shader_replace_changed")
    } else if receipt.fingerprint.shader_abi_sig != expected.shader_abi_sig
        || engine_changed(&receipt.fingerprint, &expected, &resolved_exe)
    {
        Some("engine_updated")
    } else if !cache_has_entries {
        Some("cache_empty")
    } else {
        None
    };

    if let Some(reason) = reason {
        return unverified_status(
            &eff_cache,
            reason,
            cache_has_entries,
            Some(receipt.completed_at_unix),
        );
    }

    ShaderPrepStatus {
        verified: true,
        reason: "verified",
        cache_has_entries: true,
        completed_at_unix: Some(receipt.completed_at_unix),
        space_ok: true,
        space_drive: None,
        space_free_bytes: None,
        space_required_bytes: None,
        space_shortage_bytes: None,
    }
}

fn engine_path_key(identity: &str) -> &str {
    identity.rsplit_once('|').map_or(identity, |(path, _)| path)
}

fn engine_changed(
    receipt: &ShaderPrepFingerprint,
    expected: &ShaderPrepFingerprint,
    larp_exe: &Path,
) -> bool {
    if !receipt.engine_shader_abi.is_empty()
        && !expected.engine_shader_abi.is_empty()
        && !receipt
            .engine_shader_abi
            .eq_ignore_ascii_case(&expected.engine_shader_abi)
    {
        return true;
    }
    if receipt.build_id == expected.build_id && receipt.engine_identity == expected.engine_identity {
        return false;
    }
    if engine_path_key(&receipt.engine_identity) != engine_path_key(&expected.engine_identity) {
        return true;
    }
    // Preserve warm v0.8.0+ receipts when only launcher code or non-shader engine code updates
    // (same schema_version and identical SHADER_ABI_SIG) as long as the binary on disk carries a
    // valid Dukkan Port build stamp; synthetic/foreign replacements still invalidate.
    crate::updater::installed_build_id(larp_exe).is_none()
}

pub fn check(base: &Path, config: &Config, root: &Path) -> ShaderPrepStatus {
    let hw = crate::hardware::detect_gpu_driver();
    check_with_hardware(base, config, root, &hw)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Paths;

    struct TestFixture {
        _temp: tempfile::TempDir,
        base: PathBuf,
        root: PathBuf,
        config: Config,
        hw: GpuDriverInfo,
    }

    impl TestFixture {
        fn new() -> Self {
            let temp = tempfile::tempdir().unwrap();
            let base = temp.path().join("base");
            let root = temp.path().join("port");
            let game = temp.path().join("game");
            let cache = temp.path().join("cache-v08");
            let data = temp.path().join("data");
            let shaders_replace = root.join("shader-replace");
            fs::create_dir_all(&base).unwrap();
            fs::create_dir_all(&shaders_replace).unwrap();
            fs::create_dir_all(&game).unwrap();
            fs::create_dir_all(cache.join("shaders")).unwrap();
            fs::create_dir_all(&data).unwrap();

            let engine = root.join("DukkanGamesEngine.exe");
            fs::write(&engine, b"engine-v1").unwrap();
            fs::write(game.join(GAME_EXE), b"game-exe").unwrap();
            fs::write(shaders_replace.join("00112233.pixel.dxil"), b"dxil").unwrap();
            fs::write(cache.join("shaders").join("shaders.data"), vec![0xA5; 128]).unwrap();
            fs::write(cache.join("shaders").join("shaders.index"), vec![0x5A; 104]).unwrap();

            let config = Config {
                paths: Paths {
                    game_dir: game,
                    larp_exe: engine,
                    data_dir: data,
                    cache_dir: cache,
                    bindings: PathBuf::new(),
                    shader_replace: PathBuf::new(),
                    mods_dir: PathBuf::new(),
                },
                ..Default::default()
            };
            let hw = GpuDriverInfo {
                gpu: "NVIDIA GeForce RTX 4080".into(),
                vendor: 0x10de,
                vram_bytes: 16 << 30,
                vram_budget_bytes: None,
                vram_current_usage_bytes: None,
                driver_id: "572.16".into(),
                nvidia_driver: Some((572, 16)),
                adapters: 1,
            };
            Self { _temp: temp, base, root, config, hw }
        }
    }

    #[test]
    fn shader_cache_has_entries_handles_packfiles_two_level_fanout_and_stubs() {
        let temp = tempfile::tempdir().unwrap();
        let cache = temp.path().join("cache-v08");
        let shaders = cache.join("shaders");
        fs::create_dir_all(&shaders).unwrap();
        assert!(!shader_cache_has_entries(&cache));

        // LMB creates 52-byte empty packfile headers, shaders.lock, and marker txt files before
        // any shader is compiled — none of these should count as a warmed cache.
        fs::write(shaders.join("shaders.data"), [0u8; 52]).unwrap();
        fs::write(shaders.join("shaders.index"), [0u8; 52]).unwrap();
        fs::write(shaders.join("shaders.lock"), b"").unwrap();
        fs::write(shaders.join("no-live-quads-learned.txt"), b"0\n").unwrap();
        assert!(!shader_cache_has_entries(&cache), "52-byte header-only packfiles must return false");

        // Writing >52 bytes to both shaders.data and shaders.index counts as populated,
        // and legacy `<root>/cache` paths resolve idempotently to `cache-v08`.
        fs::write(shaders.join("shaders.data"), [1u8; 64]).unwrap();
        fs::write(shaders.join("shaders.index"), [2u8; 104]).unwrap();
        assert!(shader_cache_has_entries(&cache));
        assert!(shader_cache_has_entries(&temp.path().join("cache")));

        // Clean packfiles so we also verify the LARP_PACKFILE_CACHE=0 two-hex fanout fallback.
        fs::remove_file(shaders.join("shaders.data")).unwrap();
        fs::remove_file(shaders.join("shaders.index")).unwrap();
        let bucket = shaders.join("de");
        fs::create_dir_all(&bucket).unwrap();
        assert!(!shader_cache_has_entries(&cache), "empty bucket must return false");

        fs::write(bucket.join(".tmp-1234-0"), b"partial").unwrap();
        assert!(!shader_cache_has_entries(&cache), ".tmp-* staging file must not count");

        fs::write(bucket.join("deadbeef"), b"").unwrap();
        assert!(!shader_cache_has_entries(&cache), "zero-byte file must not count");

        fs::write(bucket.join("deadbeef01"), b"dxil-blob").unwrap();
        assert!(shader_cache_has_entries(&cache));
    }

    #[test]
    fn check_verifies_receipt_and_invalidates_with_exact_reason() {
        let mut fix = TestFixture::new();
        let initial = check_with_hardware(&fix.base, &fix.config, &fix.root, &fix.hw);
        assert!(!initial.verified);
        assert_eq!(initial.reason, "never_prepared");

        save_receipt_with_hardware(
            &fix.base,
            &fix.config,
            &fix.root,
            &fix.hw,
            Some(120),
            Some(120),
            Some(40),
        )
        .unwrap();
        let ok = check_with_hardware(&fix.base, &fix.config, &fix.root, &fix.hw);
        assert!(ok.verified);
        assert_eq!(ok.reason, "verified");

        // GPU change
        let mut hw2 = fix.hw.clone();
        hw2.gpu = "NVIDIA GeForce RTX 5080".into();
        assert_eq!(check_with_hardware(&fix.base, &fix.config, &fix.root, &hw2).reason, "gpu_changed");

        // Driver change
        let mut hw3 = fix.hw.clone();
        hw3.driver_id = "576.02".into();
        assert_eq!(check_with_hardware(&fix.base, &fix.config, &fix.root, &hw3).reason, "driver_changed");

        // shader-replace file change
        fs::write(fix.root.join("shader-replace").join("99887766.compute.dxil"), b"new").unwrap();
        assert_eq!(
            check_with_hardware(&fix.base, &fix.config, &fix.root, &fix.hw).reason,
            "shader_replace_changed"
        );
        save_receipt_with_hardware(&fix.base, &fix.config, &fix.root, &fix.hw, None, None, None).unwrap();

        // Game metadata change
        fs::write(
            fix.config.paths.game_dir.join(".dukkan-game-meta.json"),
            br#"{"dataVersion":"2026.12.15","rootsHash":"abc"}"#,
        )
        .unwrap();
        assert_eq!(check_with_hardware(&fix.base, &fix.config, &fix.root, &fix.hw).reason, "game_changed");
        save_receipt_with_hardware(&fix.base, &fix.config, &fix.root, &fix.hw, None, None, None).unwrap();

        // Engine update change
        fs::write(&fix.config.paths.larp_exe, b"engine-v2-updated").unwrap();
        assert_eq!(check_with_hardware(&fix.base, &fix.config, &fix.root, &fix.hw).reason, "engine_updated");
        save_receipt_with_hardware(&fix.base, &fix.config, &fix.root, &fix.hw, None, None, None).unwrap();

        // Cache cleared
        fs::remove_dir_all(fix.config.paths.cache_dir.join("shaders")).unwrap();
        assert_eq!(check_with_hardware(&fix.base, &fix.config, &fix.root, &fix.hw).reason, "cache_empty");

        // Cache dir switched
        let new_cache = fix._temp.path().join("cache2");
        fs::create_dir_all(&new_cache).unwrap();
        fix.config.paths.cache_dir = new_cache;
        assert_eq!(
            check_with_hardware(&fix.base, &fix.config, &fix.root, &fix.hw).reason,
            "cache_dir_changed"
        );
    }

    #[test]
    fn clear_receipt_removes_marker_cleanly() {
        let fix = TestFixture::new();
        save_receipt_with_hardware(&fix.base, &fix.config, &fix.root, &fix.hw, None, None, None).unwrap();
        assert!(receipt_path(&fix.base).is_file());
        clear_receipt(&fix.base);
        assert!(!receipt_path(&fix.base).exists());
    }

    #[test]
    fn nvidia_od_subdirectory_change_invalidates_shader_prep_receipt() {
        let fix = TestFixture::new();
        let od_dir = fix.root.join("shader-replace").join("nvidia-od");
        fs::create_dir_all(&od_dir).unwrap();
        let od_file = od_dir.join("191ecaed66eea3b1.compute.dxil");
        fs::write(&od_file, b"guard-v1").unwrap();
        save_receipt_with_hardware(&fix.base, &fix.config, &fix.root, &fix.hw, None, None, None).unwrap();
        assert!(check_with_hardware(&fix.base, &fix.config, &fix.root, &fix.hw).verified);

        fs::write(&od_file, b"guard-v2-updated").unwrap();
        assert_eq!(
            check_with_hardware(&fix.base, &fix.config, &fix.root, &fix.hw).reason,
            "shader_replace_changed"
        );
    }

    #[test]
    fn reextracting_identical_shader_replace_with_new_mtime_preserves_receipt() {
        let fix = TestFixture::new();
        let shader_file = fix.root.join("shader-replace").join("00112233.pixel.dxil");
        save_receipt_with_hardware(&fix.base, &fix.config, &fix.root, &fix.hw, Some(10), Some(10), Some(10))
            .unwrap();
        // Rewrite identical bytes after resetting the file (simulates zip re-extract with new mtime).
        fs::remove_file(&shader_file).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        fs::write(&shader_file, b"dxil").unwrap();
        let status = check_with_hardware(&fix.base, &fix.config, &fix.root, &fix.hw);
        assert!(status.verified);
        assert_eq!(status.reason, "verified");
    }

    #[test]
    fn v07x_schema_v1_receipt_requires_fresh_v080_prepare() {
        let fix = TestFixture::new();
        assert_eq!(RECEIPT_SCHEMA_VERSION, 2);
        assert!(SHADER_ABI_SIG.starts_with("lmb-v070-packfile-v4:"));
        let expected = compute_fingerprint_with_hardware(&fix.config, &fix.root, &fix.hw);
        let v076 = ShaderPrepReceipt {
            fingerprint: ShaderPrepFingerprint {
                schema_version: 1,
                build_id: "71466a300000-20261215201426".into(),
                shader_abi_sig: "7158750e93e83e27249aa48e3e2db7c7921ba3e305e5167ec816b6c3ca26cbc7".into(),
                ..expected
            },
            completed_at_unix: 1_797_366_464,
            translated: Some(25_985),
            total: Some(25_985),
            pipelines: Some(25_985),
        };
        fs::write(
            receipt_path(&fix.base),
            serde_json::to_vec_pretty(&v076).unwrap(),
        )
        .unwrap();

        let status = check_with_hardware(&fix.base, &fix.config, &fix.root, &fix.hw);
        assert!(!status.verified);
        assert_eq!(status.reason, "never_prepared");
    }

    #[test]
    fn shader_abi_change_still_invalidates_receipt() {
        let fix = TestFixture::new();
        let mut expected = compute_fingerprint_with_hardware(&fix.config, &fix.root, &fix.hw);
        expected.build_id = "other-release-build".into();
        expected.shader_abi_sig = "0000000000000000000000000000000000000000000000000000000000000000".into();
        let stale_abi = ShaderPrepReceipt {
            fingerprint: expected,
            completed_at_unix: 1_797_300_000,
            translated: Some(25_985),
            total: Some(25_985),
            pipelines: Some(25_985),
        };
        fs::write(
            receipt_path(&fix.base),
            serde_json::to_vec_pretty(&stale_abi).unwrap(),
        )
        .unwrap();
        let status = check_with_hardware(&fix.base, &fix.config, &fix.root, &fix.hw);
        assert!(!status.verified);
        assert_eq!(status.reason, "engine_updated");
    }

    #[test]
    fn unverified_status_reports_cache_drive_space_metadata() {
        let fix = TestFixture::new();
        let status = check_with_hardware(&fix.base, &fix.config, &fix.root, &fix.hw);
        assert!(!status.verified);
        assert!(status.space_required_bytes.is_some_and(|b| b >= crate::updater::MIN_UPDATE_CACHE_GROWTH_BYTES));
        assert!(status.space_drive.is_some());
    }

    #[test]
    fn same_shader_abi_with_dukkan_engine_update_preserves_receipt() {
        let fix = TestFixture::new();
        fs::write(
            &fix.config.paths.larp_exe,
            b"MZ\0\0DUKKAN-PORT-BUILD-ID:54947626422b-20261217152527;",
        )
        .unwrap();
        let mut old = save_receipt_with_hardware(
            &fix.base,
            &fix.config,
            &fix.root,
            &fix.hw,
            Some(25_758),
            Some(25_985),
            Some(60_619),
        )
        .unwrap();
        old.fingerprint.build_id = "other-launcher-build".into();
        fs::write(receipt_path(&fix.base), serde_json::to_vec_pretty(&old).unwrap()).unwrap();
        // Simulate extracting a new non-shader engine hotfix build with a new size & mtime.
        fs::write(
            &fix.config.paths.larp_exe,
            b"MZ\0\0padding-for-new-size-DUKKAN-PORT-BUILD-ID:507307cd463e-20261217185958;",
        )
        .unwrap();
        let status = check_with_hardware(&fix.base, &fix.config, &fix.root, &fix.hw);
        assert!(status.verified);
        assert_eq!(status.reason, "verified");
    }

    #[test]
    fn same_shader_abi_still_invalidates_when_engine_path_changes() {
        let mut fix = TestFixture::new();
        fs::write(
            &fix.config.paths.larp_exe,
            b"MZ\0\0DUKKAN-PORT-BUILD-ID:507307cd463e-20261217185958;",
        )
        .unwrap();
        save_receipt_with_hardware(&fix.base, &fix.config, &fix.root, &fix.hw, None, None, None)
            .unwrap();
        let alt_exe = fix.root.join("DukkanGamesEngine-alt.exe");
        fs::write(
            &alt_exe,
            b"MZ\0\0DUKKAN-PORT-BUILD-ID:507307cd463e-20261217185958;",
        )
        .unwrap();
        fix.config.paths.larp_exe = alt_exe;
        let status = check_with_hardware(&fix.base, &fix.config, &fix.root, &fix.hw);
        assert!(!status.verified);
        assert_eq!(status.reason, "engine_updated");
    }

    #[test]
    fn has_valid_v08_receipt_checks_presence_schema_and_abi_sig() {
        let fix = TestFixture::new();
        assert_eq!(RECEIPT_FILENAME, "shader-prep-receipt-v08.json");
        assert!(!has_valid_v08_receipt(&fix.base));

        // Corrupt JSON -> false
        fs::write(receipt_path(&fix.base), b"{not-json").unwrap();
        assert!(!has_valid_v08_receipt(&fix.base));

        // Legacy schema v1 -> false
        let expected = compute_fingerprint_with_hardware(&fix.config, &fix.root, &fix.hw);
        let v1 = ShaderPrepReceipt {
            fingerprint: ShaderPrepFingerprint {
                schema_version: 1,
                ..expected.clone()
            },
            completed_at_unix: 1,
            translated: None,
            total: None,
            pipelines: None,
        };
        fs::write(receipt_path(&fix.base), serde_json::to_vec(&v1).unwrap()).unwrap();
        assert!(!has_valid_v08_receipt(&fix.base));

        // Schema v2 with empty shader_abi_sig -> false
        let empty_abi = ShaderPrepReceipt {
            fingerprint: ShaderPrepFingerprint {
                schema_version: RECEIPT_SCHEMA_VERSION,
                shader_abi_sig: String::new(),
                ..expected
            },
            completed_at_unix: 1,
            translated: None,
            total: None,
            pipelines: None,
        };
        fs::write(receipt_path(&fix.base), serde_json::to_vec(&empty_abi).unwrap()).unwrap();
        assert!(!has_valid_v08_receipt(&fix.base));

        // Valid v0.8.0+ receipt -> true
        save_receipt_with_hardware(&fix.base, &fix.config, &fix.root, &fix.hw, Some(1), Some(1), Some(1)).unwrap();
        assert!(has_valid_v08_receipt(&fix.base));
    }

    #[test]
    fn normalize_path_key_strips_windows_verbatim_prefixes() {
        assert_eq!(
            strip_verbatim_prefix(r"\\?\C:\Games\GTA6\cache-v08").as_ref(),
            r"C:\Games\GTA6\cache-v08"
        );
        assert_eq!(
            strip_verbatim_prefix(r"\\?\UNC\server\share\cache-v08").as_ref(),
            r"\\server\share\cache-v08"
        );
        assert_eq!(
            strip_verbatim_prefix(r"C:\Games\GTA6\cache-v08").as_ref(),
            r"C:\Games\GTA6\cache-v08"
        );

        let temp = tempfile::tempdir().unwrap();
        let canonical_root = fs::canonicalize(temp.path()).unwrap();
        let canonical_base = PathBuf::from(strip_verbatim_prefix(&canonical_root.to_string_lossy()).into_owned());
        let missing = canonical_base.join("cache-v08");
        let before = normalize_path_key(&missing);
        fs::create_dir_all(&missing).unwrap();
        let after = normalize_path_key(&missing);
        assert_eq!(before, after);
    }

    #[test]
    fn embedded_shader_abi_detects_change_and_preserves_legacy_receipts() {
        let fix = TestFixture::new();
        let abi_a = "a".repeat(64);
        let abi_b = "b".repeat(64);

        // Legacy receipt saved against an unstamped engine (no engineShaderAbi field).
        fs::write(
            &fix.config.paths.larp_exe,
            b"MZ\0\0DUKKAN-PORT-BUILD-ID:54947626422b-20261217152527;",
        )
        .unwrap();
        assert_eq!(embedded_shader_abi(&fix.config.paths.larp_exe), None);
        save_receipt_with_hardware(&fix.base, &fix.config, &fix.root, &fix.hw, Some(10), Some(10), Some(10))
            .unwrap();

        // Updating to a stamped engine must still preserve the unstamped legacy receipt.
        let stamped_a = format!(
            "MZ\0\0DUKKAN-PORT-BUILD-ID:54947626422b-20261217152528;\0DUKKAN-SHADER-ABI:{abi_a};"
        );
        fs::write(&fix.config.paths.larp_exe, stamped_a.as_bytes()).unwrap();
        assert_eq!(embedded_shader_abi(&fix.config.paths.larp_exe).as_deref(), Some(abi_a.as_str()));
        let legacy_status = check_with_hardware(&fix.base, &fix.config, &fix.root, &fix.hw);
        assert!(legacy_status.verified);

        // Saving a receipt with stamped engine A records engine_shader_abi.
        save_receipt_with_hardware(&fix.base, &fix.config, &fix.root, &fix.hw, Some(10), Some(10), Some(10))
            .unwrap();

        // Non-shader engine hotfix with the same DUKKAN-SHADER-ABI preserves the receipt.
        let stamped_a_hotfix = format!(
            "MZ\0\0hotfix-padding-DUKKAN-PORT-BUILD-ID:507307cd463e-20261217185958;\0DUKKAN-SHADER-ABI:{abi_a};"
        );
        fs::write(&fix.config.paths.larp_exe, stamped_a_hotfix.as_bytes()).unwrap();
        let same_abi = check_with_hardware(&fix.base, &fix.config, &fix.root, &fix.hw);
        assert!(same_abi.verified);

        // Engine update with a DIFFERENT DUKKAN-SHADER-ABI invalidates the receipt.
        let stamped_b = format!(
            "MZ\0\0DUKKAN-PORT-BUILD-ID:999999999999-20261218100000;\0DUKKAN-SHADER-ABI:{abi_b};"
        );
        fs::write(&fix.config.paths.larp_exe, stamped_b.as_bytes()).unwrap();
        let changed_abi = check_with_hardware(&fix.base, &fix.config, &fix.root, &fix.hw);
        assert!(!changed_abi.verified);
        assert_eq!(changed_abi.reason, "engine_updated");
    }
}
