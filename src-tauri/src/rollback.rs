//! Safe 1-click rollback from DukkanGames Launcher v3 back to an intact previous
//! `DukkanGamesPort.exe` (`v0.8.x` / `v0.9.x-exp`) installation.
//!
//! Hard safety guarantees:
//! - Refuses any symlink or NTFS junction/reparse point.
//! - NEVER deletes or overwrites `Game Files\`, `data\`, `SavesVault`, `Game Files\bindings.ini`,
//!   `pre-v3-backup\`, `classic-backup\`, or `cache-v08\` (allowing instant return to v3 too).
//! - Always backs up current saves into a timestamped `.zip` before modifying any port config,
//!   and ensures the rolled-back `launcher-config.json` points to the newest saves folder so
//!   newer v3 progress is never masked by older saves.

use std::{
    fs,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};

use crate::{
    activation::atomic_write_bytes,
    config::Config,
    engine_mgr::{ENGINE_EXE_NAME, ENGINE_META_FILE, parse_engine_meta},
    pcsetup, storage, updater,
};

const PORT_EXE_NAME: &str = "DukkanGamesPort.exe";
const GTA_SHORTCUT_MARKER: &str = "gta-shortcut-ensured.v1";

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PreviousPortRollbackStatus {
    pub available: bool,
    pub port_dir: Option<String>,
    pub port_exe: Option<String>,
    pub source_version: Option<String>,
    pub has_pre_v3_backup: bool,
    pub has_classic_backup: bool,
    pub has_legacy_cache: bool,
    pub legacy_cache_name: Option<String>,
    pub engine_present: bool,
    pub engine_intact: bool,
    pub active_data_dir: String,
    pub reason: Option<String>,
    pub reason_code: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct RollbackOptions {
    pub restore_shortcuts: bool,
    pub launch_now: bool,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RollbackResult {
    pub ok: bool,
    pub port_dir: String,
    pub port_exe: String,
    pub source_version: Option<String>,
    pub saves_backup_zip: Option<String>,
    pub restored_files: Vec<String>,
    pub shortcuts_restored: Vec<String>,
    pub launched: bool,
    pub warnings: Vec<String>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ClassicSwitchOptions {
    pub restore_shortcuts: bool,
    pub launch_now: bool,
}

impl Default for ClassicSwitchOptions {
    fn default() -> Self {
        Self {
            restore_shortcuts: false,
            launch_now: true,
        }
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ClassicSwitchResult {
    pub ok: bool,
    pub branch: String,
    pub port_dir: String,
    pub port_exe: String,
    pub source_version: Option<String>,
    pub saves_backup_zip: Option<String>,
    pub restored_files: Vec<String>,
    pub shortcuts_restored: Vec<String>,
    pub launched: bool,
    pub warnings: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClassicSwitchBranch {
    PreviousPort,
    CompatInstalled,
    CompatDownloaded,
}

impl ClassicSwitchBranch {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::PreviousPort => "previous_port",
            Self::CompatInstalled => "compat_installed",
            Self::CompatDownloaded => "compat_downloaded",
        }
    }
}

pub const LEGACY_COMPAT_MIN_FREE_BYTES: u64 = 4_800_000_000;

/// Selects which Classic Port branch to use for 1-click "Use Both" switching.
pub fn decide_classic_switch_branch(base: &Path, config: &Config) -> ClassicSwitchBranch {
    if inspect_previous_port_rollback(base, config).available {
        return ClassicSwitchBranch::PreviousPort;
    }
    if inspect_legacy_compat_v080(base, config).installed {
        return ClassicSwitchBranch::CompatInstalled;
    }
    ClassicSwitchBranch::CompatDownloaded
}

fn read_json_strip_bom(path: &Path) -> Option<serde_json::Value> {
    let raw = fs::read(path).ok()?;
    let stripped = raw.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&raw);
    serde_json::from_slice(stripped).ok()
}

fn clean_display_path(path: &Path) -> String {
    let s = path.to_string_lossy();
    s.strip_prefix(r"\\?\").unwrap_or(&s).to_owned()
}

fn norm_key(path: &Path) -> String {
    let resolved = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    clean_display_path(&resolved)
        .replace('/', "\\")
        .trim_end_matches('\\')
        .to_ascii_lowercase()
}

fn dir_non_empty(dir: &Path) -> bool {
    dir.is_dir()
        && !storage::has_reparse_component(dir)
        && fs::read_dir(dir)
            .ok()
            .is_some_and(|mut it| it.next().is_some())
}

/// Returns `true` when `dir` carries a v3 `engine-meta.json` declaring `cache-v08`,
/// indicating the engine binary in `dir` belongs to v3 rather than a legacy `v0.8.x`/`v0.9.x` port.
fn is_v3_engine_meta_present(dir: &Path) -> bool {
    let meta_path = dir.join(ENGINE_META_FILE);
    if !meta_path.is_file() || storage::is_reparse_point(&meta_path) {
        return false;
    }
    fs::read_to_string(&meta_path)
        .ok()
        .and_then(|raw| parse_engine_meta(&raw).ok())
        .is_some_and(|meta| meta.cache_dir.trim().eq_ignore_ascii_case("cache-v08"))
}

fn detect_legacy_cache(base: &Path, port_dir: Option<&Path>) -> (bool, Option<String>) {
    let mut dirs_to_check: Vec<(&str, PathBuf)> = Vec::new();
    if let Some(pd) = port_dir {
        for name in ["cache-v07", "cache-v06", "cache"] {
            dirs_to_check.push((name, pd.join(name)));
        }
    }
    for name in ["cache-v07", "cache-v06", "cache"] {
        dirs_to_check.push((name, base.join(name)));
    }
    for (name, path) in dirs_to_check {
        if dir_non_empty(&path) {
            return (true, Some(name.to_owned()));
        }
    }
    let backup_cfg = base.join("pre-v3-backup").join("launcher-config.json");
    if let Some(val) = read_json_strip_bom(&backup_cfg)
        && let Some(raw_cache) = val
            .get("paths")
            .and_then(|p| p.get("cacheDir"))
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
    {
        let p = Path::new(raw_cache);
        let leaf = p
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("cache");
        if !leaf.eq_ignore_ascii_case("cache-v08") && dir_non_empty(p) {
            return (true, Some(leaf.to_owned()));
        }
    }
    (false, None)
}

fn collect_previous_port_candidates(base: &Path, config: &Config) -> (Vec<PathBuf>, Option<String>) {
    let mut candidates: Vec<PathBuf> = Vec::new();
    let mut source_version: Option<String> = None;

    if let Some(rec) = read_json_strip_bom(&base.join("migration-receipt.json")) {
        if let Some(v) = rec["sourceVersion"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            source_version = Some(v.to_owned());
        }
        if let Some(sd) = rec["sourceDir"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            candidates.push(PathBuf::from(sd));
        }
    }

    for prefs_path in [
        base.join("pre-v3-backup").join("bridge-prefs.json"),
        base.join("bridge-prefs.migrated.json"),
        base.join("bridge-prefs.json"),
    ] {
        if let Some(val) = read_json_strip_bom(&prefs_path) {
            if source_version.is_none()
                && let Some(v) = val["from_version"]
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            {
                source_version = Some(v.to_owned());
            }
            if let Some(sd) = val["port_install_dir"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                candidates.push(PathBuf::from(sd));
            }
        }
    }

    if !config.paths.game_dir.as_os_str().is_empty()
        && let Some(parent) = config.paths.game_dir.parent()
    {
        candidates.push(parent.join("DukkanGames Port"));
    }

    candidates.push(base.to_path_buf());

    let mut unique = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for cand in candidates {
        if cand.as_os_str().is_empty()
            || !cand.is_dir()
            || storage::has_reparse_component(&cand)
        {
            continue;
        }
        let key = norm_key(&cand);
        if seen.insert(key) {
            unique.push(cand);
        }
    }
    (unique, source_version)
}

/// Inspects the machine (read-only) for an intact previous `DukkanGamesPort.exe` installation.
pub fn inspect_previous_port_rollback(base: &Path, config: &Config) -> PreviousPortRollbackStatus {
    let has_pre_v3_backup = base.join("pre-v3-backup").is_dir();
    let has_classic_backup = base.join("classic-backup").is_dir();
    let active_data_dir = if !config.paths.data_dir.as_os_str().is_empty() {
        clean_display_path(&config.paths.data_dir)
    } else {
        clean_display_path(&base.join("data"))
    };

    let (candidates, mut source_version) = collect_previous_port_candidates(base, config);
    let mut fallback_incomplete: Option<(PathBuf, PathBuf, bool, bool)> = None;

    for dir in candidates {
        let port_exe = dir.join(PORT_EXE_NAME);
        if !port_exe.is_file() || storage::is_reparse_point(&port_exe) {
            continue;
        }
        let engine_exe = dir.join(ENGINE_EXE_NAME);
        let engine_present = engine_exe.is_file() && !storage::is_reparse_point(&engine_exe);
        let engine_intact = engine_present && !is_v3_engine_meta_present(&dir);

        if engine_intact {
            if source_version.is_none() {
                source_version = updater::installed_build_id(&port_exe)
                    .or_else(|| updater::installed_build_id(&engine_exe));
            }
            let (has_legacy_cache, legacy_cache_name) = detect_legacy_cache(base, Some(&dir));
            return PreviousPortRollbackStatus {
                available: true,
                port_dir: Some(clean_display_path(&dir)),
                port_exe: Some(clean_display_path(&port_exe)),
                source_version,
                has_pre_v3_backup,
                has_classic_backup,
                has_legacy_cache,
                legacy_cache_name,
                engine_present,
                engine_intact,
                active_data_dir,
                reason: None,
                reason_code: None,
            };
        }
        if fallback_incomplete.is_none() {
            fallback_incomplete = Some((dir, port_exe, engine_present, engine_intact));
        }
    }

    if let Some((dir, port_exe, engine_present, engine_intact)) = fallback_incomplete {
        let (has_legacy_cache, legacy_cache_name) = detect_legacy_cache(base, Some(&dir));
        let (reason, reason_code) = if !engine_present {
            (
                "Previous DukkanGamesPort.exe was found, but its companion DukkanGamesEngine.exe is missing.",
                "engine_missing",
            )
        } else {
            (
                "The companion engine beside DukkanGamesPort.exe belongs to v3 (cache-v08); use a clean previous port release to avoid mixing versions.",
                "engine_v3_mixed",
            )
        };
        return PreviousPortRollbackStatus {
            available: false,
            port_dir: Some(clean_display_path(&dir)),
            port_exe: Some(clean_display_path(&port_exe)),
            source_version,
            has_pre_v3_backup,
            has_classic_backup,
            has_legacy_cache,
            legacy_cache_name,
            engine_present,
            engine_intact,
            active_data_dir,
            reason: Some(reason.to_owned()),
            reason_code: Some(reason_code.to_owned()),
        };
    }

    let (has_legacy_cache, legacy_cache_name) = detect_legacy_cache(base, None);
    PreviousPortRollbackStatus {
        available: false,
        port_dir: None,
        port_exe: None,
        source_version,
        has_pre_v3_backup,
        has_classic_backup,
        has_legacy_cache,
        legacy_cache_name,
        engine_present: false,
        engine_intact: false,
        active_data_dir,
        reason: Some(
            "No previous DukkanGamesPort.exe installation was found on disk (fresh v3 install or previous folder was removed)."
                .to_owned(),
        ),
        reason_code: Some("not_found".to_owned()),
    }
}

fn newest_file_mtime(dir: &Path, depth: usize) -> Option<SystemTime> {
    if depth > 6 || !dir.is_dir() || storage::has_reparse_component(dir) {
        return None;
    }
    let mut best: Option<SystemTime> = None;
    let Ok(entries) = fs::read_dir(dir) else {
        return None;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if storage::is_reparse_point(&path) {
            continue;
        }
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        let cand = if meta.is_dir() {
            newest_file_mtime(&path, depth + 1)
        } else if meta.is_file() {
            meta.modified().ok()
        } else {
            None
        };
        if let Some(t) = cand
            && best.is_none_or(|cur| t > cur)
        {
            best = Some(t);
        }
    }
    best
}

fn choose_active_saves_dir(base: &Path, config: &Config, port_dir: &Path) -> PathBuf {
    let mut candidates = vec![
        config.paths.data_dir.clone(),
        base.join("data"),
        port_dir.join("data"),
        config.paths.game_dir.join("data"),
    ];
    if let Some(gta_root) = config
        .paths
        .game_dir
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
    {
        candidates.push(gta_root.join(LEGACY_COMPAT_DIR_NAME).join("data"));
        candidates.push(gta_root.join("DukkanGames Port").join("data"));
    }
    let mut best: Option<(PathBuf, Option<SystemTime>)> = None;
    let mut seen = std::collections::HashSet::new();
    for dir in candidates {
        if dir.as_os_str().is_empty()
            || !dir.is_dir()
            || storage::has_reparse_component(&dir)
            || !pcsetup::has_saved_game_data(&dir)
        {
            continue;
        }
        if !seen.insert(norm_key(&dir)) {
            continue;
        }
        let mtime = newest_file_mtime(&dir.join("7952987A").join("saves"), 0)
            .or_else(|| newest_file_mtime(&dir, 0));
        match &best {
            None => best = Some((dir, mtime)),
            Some((_, best_time)) => {
                if mtime.is_some_and(|t| best_time.is_none_or(|bt| t > bt)) {
                    best = Some((dir, mtime));
                }
            }
        }
    }
    if let Some((dir, _)) = best {
        return dir;
    }
    if !config.paths.data_dir.as_os_str().is_empty() {
        config.paths.data_dir.clone()
    } else {
        base.join("data")
    }
}

fn copy_if_missing_safe(src: &Path, dst: &Path) -> Result<bool> {
    if !src.is_file() || storage::is_reparse_point(src) || dst.exists() {
        return Ok(false);
    }
    ensure!(
        !storage::has_reparse_component(dst),
        "Refusing reparse point target {}",
        dst.display()
    );
    let bytes = fs::read(src).with_context(|| format!("Reading {}", src.display()))?;
    atomic_write_bytes(dst, &bytes).with_context(|| format!("Writing {}", dst.display()))?;
    Ok(true)
}

fn ensure_v3_onboarding_preserved(base: &Path, config: &Config) {
    if !config.onboarding_completed {
        return;
    }
    let v3_cfg = base.join("launcher-config.json");
    if !v3_cfg.is_file() || storage::is_reparse_point(&v3_cfg) {
        return;
    }
    if let Some(mut val) = read_json_strip_bom(&v3_cfg)
        && let Some(obj) = val.as_object_mut()
        && obj.get("onboardingCompleted").and_then(|v| v.as_bool()) != Some(true)
    {
        obj.insert("onboardingCompleted".to_owned(), serde_json::Value::Bool(true));
        if let Ok(mut encoded) = serde_json::to_vec_pretty(&val) {
            encoded.push(b'\n');
            let _ = atomic_write_bytes(&v3_cfg, &encoded);
        }
    }
}

fn update_port_launcher_config_safely(
    base: &Path,
    config: &Config,
    port_dir: &Path,
    latest_data_dir: &Path,
    is_compat: bool,
) -> Result<Option<String>> {
    let dest_cfg = port_dir.join("launcher-config.json");
    let backup_cfg = base.join("pre-v3-backup").join("launcher-config.json");
    let same_dir_as_v3 = norm_key(port_dir) == norm_key(base);

    // If DukkanGamesPort.exe lives directly in v3's own %LOCALAPPDATA%\DukkanGames\Port folder,
    // snapshot v3's live launcher-config.json first so returning to v3 later preserves v3 settings.
    if same_dir_as_v3 && dest_cfg.is_file() && !storage::is_reparse_point(&dest_cfg) {
        let v3_backup = base.join("v3-config-backup.json");
        if !storage::has_reparse_component(&v3_backup) {
            if let Ok(raw) = fs::read(&dest_cfg) {
                let _ = atomic_write_bytes(&v3_backup, &raw);
            }
        }
    }

    // When port_dir is a separate legacy folder (e.g. <GTA 6>\DukkanGames Port), preserve its
    // live launcher-config.json if valid and only fall back to pre-v3-backup when absent.
    // When port_dir == base, restore from pre-v3-backup if present so legacy cacheDir/options
    // come back cleanly while preserving onboardingCompleted=true for seamless return to v3.
    let (mut val, source_label) = if !same_dir_as_v3
        && dest_cfg.is_file()
        && !storage::is_reparse_point(&dest_cfg)
        && let Some(v) = read_json_strip_bom(&dest_cfg).filter(|v| v.is_object())
    {
        (v, "launcher-config.json (updated)")
    } else if backup_cfg.is_file()
        && !storage::is_reparse_point(&backup_cfg)
        && let Some(v) = read_json_strip_bom(&backup_cfg).filter(|v| v.is_object())
    {
        (v, "launcher-config.json (pre-v3-backup)")
    } else if dest_cfg.is_file()
        && !storage::is_reparse_point(&dest_cfg)
        && let Some(v) = read_json_strip_bom(&dest_cfg).filter(|v| v.is_object())
    {
        (v, "launcher-config.json (updated)")
    } else {
        (serde_json::json!({ "paths": {} }), "launcher-config.json (created)")
    };

    let Some(obj) = val.as_object_mut() else {
        return Ok(None);
    };
    if same_dir_as_v3 && config.onboarding_completed {
        // Legacy DukkanGamesPort.exe ignores unknown fields via #[serde(default)],
        // while keeping onboardingCompleted=true avoids forcing the v3 wizard on return.
        obj.insert("onboardingCompleted".to_owned(), serde_json::Value::Bool(true));
    }
    let paths_val = obj.entry("paths").or_insert_with(|| serde_json::json!({}));
    if let Some(paths_obj) = paths_val.as_object_mut() {
        let engine_exe = port_dir.join(ENGINE_EXE_NAME);
        if engine_exe.is_file() {
            paths_obj.insert(
                "larpExe".to_owned(),
                serde_json::Value::String(clean_display_path(&engine_exe)),
            );
        }
        if !config.paths.game_dir.as_os_str().is_empty()
            && config.paths.game_dir.join(crate::config::GAME_EXE).is_file()
        {
            paths_obj.insert(
                "gameDir".to_owned(),
                serde_json::Value::String(clean_display_path(&config.paths.game_dir)),
            );
        }
        if is_compat {
            let compat_cache = port_dir.join("cache-v06");
            paths_obj.insert(
                "cacheDir".to_owned(),
                serde_json::Value::String(clean_display_path(&compat_cache)),
            );
        }
        // Always ensure newer saves are never masked by an older or empty dataDir.
        let latest_has_saves = pcsetup::has_saved_game_data(latest_data_dir);
        let existing_data = paths_obj
            .get("dataDir")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from);
        let existing_matches_latest = existing_data
            .as_ref()
            .is_some_and(|p| norm_key(p) == norm_key(latest_data_dir));
        if latest_has_saves && !existing_matches_latest {
            paths_obj.insert(
                "dataDir".to_owned(),
                serde_json::Value::String(clean_display_path(latest_data_dir)),
            );
        } else if existing_data.is_none() && !latest_data_dir.as_os_str().is_empty() {
            paths_obj.insert(
                "dataDir".to_owned(),
                serde_json::Value::String(clean_display_path(latest_data_dir)),
            );
        }
    }

    let mut encoded = serde_json::to_vec_pretty(&val)?;
    encoded.push(b'\n');
    atomic_write_bytes(&dest_cfg, &encoded)?;
    Ok(Some(source_label.to_owned()))
}

pub fn execute_previous_port_rollback_with<FShort, FSpawn>(
    base: &Path,
    config: &Config,
    opts: &RollbackOptions,
    restore_shortcuts_fn: FShort,
    spawn_port_fn: FSpawn,
) -> Result<RollbackResult>
where
    FShort: FnOnce(&Path, &Path) -> Result<Vec<String>>,
    FSpawn: FnOnce(&Path, &Path) -> Result<()>,
{
    ensure!(
        !storage::has_reparse_component(base),
        "Refusing rollback with reparse point in base directory"
    );
    let status = inspect_previous_port_rollback(base, config);
    if !status.available {
        bail!(
            "{}",
            status
                .reason
                .unwrap_or_else(|| "No intact previous DukkanGamesPort.exe installation found.".to_owned())
        );
    }
    let port_dir = PathBuf::from(
        status
            .port_dir
            .as_deref()
            .context("Missing previous port directory")?,
    );
    let port_exe = PathBuf::from(
        status
            .port_exe
            .as_deref()
            .context("Missing previous port executable")?,
    );
    ensure!(
        !storage::has_reparse_component(&port_dir) && !storage::is_reparse_point(&port_exe),
        "Refusing rollback through reparse point or symlink"
    );
    ensure!(
        port_exe.is_file() && port_dir.join(ENGINE_EXE_NAME).is_file(),
        "Previous port binaries are missing"
    );

    let mut warnings: Vec<String> = Vec::new();
    let mut restored_files: Vec<String> = Vec::new();

    let prep = prepare_classic_port_launch(
        base,
        config,
        &port_dir,
        &port_exe,
        false,
        opts.restore_shortcuts,
        restore_shortcuts_fn,
    )?;
    let saves_backup_zip = prep.saves_backup_zip;
    restored_files.extend(prep.restored_files);
    warnings.extend(prep.warnings);
    let shortcuts_restored = prep.shortcuts_restored;

    // 4. Optionally spawn DukkanGamesPort.exe with a clean environment.
    let launched = if opts.launch_now {
        spawn_port_fn(&port_exe, &port_dir)?;
        true
    } else {
        false
    };

    Ok(RollbackResult {
        ok: true,
        port_dir: clean_display_path(&port_dir),
        port_exe: clean_display_path(&port_exe),
        source_version: status.source_version,
        saves_backup_zip,
        restored_files,
        shortcuts_restored,
        launched,
        warnings,
    })
}

/// Spawns the previous `DukkanGamesPort.exe` cleanly without inheriting any
/// `LARP_*`, `VISE_*`, or `MIMALLOC_*` env vars, returning the child handle.
pub fn spawn_previous_port_clean_handle(
    port_exe: &Path,
    port_dir: &Path,
) -> Result<std::process::Child> {
    let mut cmd = std::process::Command::new(port_exe);
    cmd.current_dir(port_dir);
    for (key, _) in std::env::vars_os() {
        let upper = key.to_string_lossy().to_ascii_uppercase();
        if upper.starts_with("LARP_")
            || upper.starts_with("VISE_")
            || upper.starts_with("MIMALLOC_")
        {
            cmd.env_remove(key);
        }
    }
    cmd.spawn()
        .with_context(|| format!("Launching {}", port_exe.display()))
}

/// Spawns the previous `DukkanGamesPort.exe` cleanly without inheriting any `LARP_*` env vars.
pub fn spawn_previous_port_clean(port_exe: &Path, port_dir: &Path) -> Result<()> {
    let _child = spawn_previous_port_clean_handle(port_exe, port_dir)?;
    Ok(())
}

pub const LEGACY_COMPAT_REPO: &str = "Lhbsh12/dukkangames-port";
pub const LEGACY_COMPAT_TAG: &str = "v0.8.0-dukkangames.7";
pub const LEGACY_COMPAT_ASSET: &str = "dukkangames-port-win64.zip";
pub const LEGACY_COMPAT_DIR_NAME: &str = "DukkanGames Port v0.8";
pub const LEGACY_COMPAT_PUBKEY: &[u8; 32] = include_bytes!("../keys/dukkan-port-release.pub");
pub const LEGACY_COMPAT_BASE_URL: &str =
    "https://github.com/Lhbsh12/dukkangames-port/releases/download/v0.8.0-dukkangames.7/";
pub const LEGACY_COMPAT_APPROX_CACHE_GB: &str = "3.5-4 GB";

const MAX_LEGACY_COMPAT_ZIP_BYTES: u64 = 2 * 1024 * 1024 * 1024; // 2 GiB

const FORBIDDEN_LEGACY_COMPAT_NAMES: &[&str] = &[
    "DukkanGames Engine",
    "cache-v08",
    "data",
    "SavesVault",
    "pre-v3-backup",
    "classic-backup",
];

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LegacyCompatStatus {
    pub installed: bool,
    pub install_dir: Option<String>,
    pub exe_path: Option<String>,
    pub tag: String,
    pub repo: String,
    pub approx_cache_gb: String,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LegacyCompatResult {
    pub ok: bool,
    pub install_dir: String,
    pub exe_path: String,
    pub tag: String,
    pub repo: String,
    pub cache_dir: String,
    pub saves_backup_zip: Option<String>,
    pub bindings_preserved: bool,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LegacyCompatProgress {
    pub stage: String,
    pub bytes: u64,
    pub total: Option<u64>,
    pub percent: Option<u8>,
    pub message: String,
}

const LEGACY_COMPAT_REDIRECT_HOSTS: &[&str] = &[
    "github.com",
    "objects.githubusercontent.com",
    "release-assets.githubusercontent.com",
    "github-releases.githubusercontent.com",
];
const MAX_LEGACY_COMPAT_REDIRECTS: usize = 8;

fn is_allowed_legacy_redirect(url: &reqwest::Url) -> bool {
    let Some(host) = url.host_str() else {
        return false;
    };
    if url.scheme() == "https"
        && LEGACY_COMPAT_REDIRECT_HOSTS
            .iter()
            .any(|allowed| host.eq_ignore_ascii_case(allowed))
    {
        return true;
    }
    #[cfg(test)]
    if url.scheme() == "http" && host == "127.0.0.1" {
        return true;
    }
    false
}

fn legacy_compat_redirect_policy() -> reqwest::redirect::Policy {
    reqwest::redirect::Policy::custom(|attempt| {
        if attempt.previous().len() >= MAX_LEGACY_COMPAT_REDIRECTS {
            return attempt.error(format!(
                "Too many redirects (>{MAX_LEGACY_COMPAT_REDIRECTS}) while downloading Legacy Compatibility v0.8.0"
            ));
        }
        if is_allowed_legacy_redirect(attempt.url()) {
            attempt.follow()
        } else {
            let bad_url = attempt.url().to_string();
            attempt.error(format!(
                "Refusing redirect to non-allowlisted URL: {bad_url}"
            ))
        }
    })
}

struct StagingCleanup {
    path: Option<PathBuf>,
}

impl Drop for StagingCleanup {
    fn drop(&mut self) {
        if let Some(path) = self.path.take() {
            let _ = fs::remove_dir_all(path);
        }
    }
}

pub fn default_legacy_compat_dir(base: &Path, config: &Config) -> PathBuf {
    if let Some(gta_root) = config
        .paths
        .game_dir
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
    {
        return gta_root.join(LEGACY_COMPAT_DIR_NAME);
    }
    base.parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(base)
        .join(LEGACY_COMPAT_DIR_NAME)
}

pub fn inspect_legacy_compat_exes(dir: &Path) -> Option<(PathBuf, PathBuf)> {
    if !dir.is_dir() || storage::has_reparse_component(dir) {
        return None;
    }
    if is_v3_engine_meta_present(dir) {
        return None;
    }
    let port_exe = dir.join(PORT_EXE_NAME);
    let engine_exe = dir.join(ENGINE_EXE_NAME);
    if port_exe.is_file()
        && !storage::is_reparse_point(&port_exe)
        && engine_exe.is_file()
        && !storage::is_reparse_point(&engine_exe)
    {
        return Some((port_exe, engine_exe));
    }
    None
}

fn find_legacy_compat_exe(dir: &Path) -> Option<PathBuf> {
    inspect_legacy_compat_exes(dir).map(|(port_exe, _engine_exe)| port_exe)
}

#[derive(Clone, Debug, Default)]
pub struct ClassicLaunchPrepResult {
    pub saves_backup_zip: Option<String>,
    pub restored_files: Vec<String>,
    pub shortcuts_restored: Vec<String>,
    pub warnings: Vec<String>,
}

/// Unified safe pre-launch preparation for any Classic Port launch (`previous_port`,
/// `compat_installed`, `compat_downloaded`).
pub fn prepare_classic_port_launch<FShort>(
    base: &Path,
    config: &Config,
    port_dir: &Path,
    port_exe: &Path,
    is_compat: bool,
    restore_shortcuts: bool,
    restore_shortcuts_fn: FShort,
) -> Result<ClassicLaunchPrepResult>
where
    FShort: FnOnce(&Path, &Path) -> Result<Vec<String>>,
{
    let mut warnings: Vec<String> = Vec::new();
    let mut restored_files: Vec<String> = Vec::new();

    // 1. Protect latest saves FIRST (mirror to SavesVault + timestamped ZIP backup).
    let latest_data_dir = choose_active_saves_dir(base, config, port_dir);
    let mut saves_backup_zip = None;
    if pcsetup::has_saved_game_data(&latest_data_dir) {
        if let Err(err) = pcsetup::sync_saves_to_vault(&latest_data_dir) {
            warnings.push(format!("SavesVault sync note: {err:#}"));
        }
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let backup_zip = base
            .join("save-backups")
            .join(format!("pre-rollback-{ts}.zip"));
        pcsetup::backup_saves_zip(&latest_data_dir, &backup_zip)
            .context("Backing up your current saves before switching to Classic Port")?;
        saves_backup_zip = Some(clean_display_path(&backup_zip));
    }

    // 2. Write/update target launcher-config.json safely without overwriting Game Files\bindings.ini.
    if let Some(label) =
        update_port_launcher_config_safely(base, config, port_dir, &latest_data_dir, is_compat)?
    {
        restored_files.push(label);
    }

    // 3. Ensure v3's own launcher-config.json keeps onboardingCompleted = true.
    ensure_v3_onboarding_preserved(base, config);

    // 4. Copy receipt / binding / shader receipt files IF MISSING ONLY.
    let backup_dir = base.join("pre-v3-backup");
    if backup_dir.is_dir() && !storage::has_reparse_component(&backup_dir) {
        for fname in [
            "bindings.ini",
            "controls.ini",
            "shader-prep-receipt.json",
            "shader-prep-receipt-v07.json",
        ] {
            if copy_if_missing_safe(&backup_dir.join(fname), &port_dir.join(fname))? {
                restored_files.push(fname.to_owned());
            }
        }
    }
    if copy_if_missing_safe(
        &base.join("activation-receipt.json"),
        &port_dir.join("activation-receipt.json"),
    )? {
        restored_files.push("activation-receipt.json".to_owned());
    }

    // 5. Optionally repoint Desktop & Start Menu shortcuts to target DukkanGamesPort.exe.
    let shortcuts_restored = if restore_shortcuts {
        let icon =
            crate::installer::ensure_game_icon_extracted(base).unwrap_or_else(|_| port_exe.to_path_buf());
        match restore_shortcuts_fn(port_exe, &icon) {
            Ok(list) => {
                if !list.is_empty() {
                    let _ = atomic_write_bytes(&base.join(GTA_SHORTCUT_MARKER), b"1\n");
                }
                list
            }
            Err(err) => {
                warnings.push(format!("Shortcut update note: {err:#}"));
                Vec::new()
            }
        }
    } else {
        Vec::new()
    };

    Ok(ClassicLaunchPrepResult {
        saves_backup_zip,
        restored_files,
        shortcuts_restored,
        warnings,
    })
}

/// Inspects the side-by-side `DukkanGames Port v0.8` compatibility folder (read-only).
pub fn inspect_legacy_compat_v080(base: &Path, config: &Config) -> LegacyCompatStatus {
    let dest = default_legacy_compat_dir(base, config);
    if let Some(exe) = find_legacy_compat_exe(&dest) {
        return LegacyCompatStatus {
            installed: true,
            install_dir: Some(clean_display_path(&dest)),
            exe_path: Some(clean_display_path(&exe)),
            tag: LEGACY_COMPAT_TAG.to_owned(),
            repo: LEGACY_COMPAT_REPO.to_owned(),
            approx_cache_gb: LEGACY_COMPAT_APPROX_CACHE_GB.to_owned(),
        };
    }
    LegacyCompatStatus {
        installed: false,
        install_dir: None,
        exe_path: None,
        tag: LEGACY_COMPAT_TAG.to_owned(),
        repo: LEGACY_COMPAT_REPO.to_owned(),
        approx_cache_gb: LEGACY_COMPAT_APPROX_CACHE_GB.to_owned(),
    }
}

fn validate_legacy_compat_base_url(base_url: &str) -> Result<String> {
    let trimmed = base_url.trim();
    let normalized = if trimmed.ends_with('/') {
        trimmed.to_owned()
    } else {
        format!("{trimmed}/")
    };
    if normalized == LEGACY_COMPAT_BASE_URL {
        return Ok(normalized);
    }
    #[cfg(test)]
    if normalized.starts_with("http://127.0.0.1:") {
        return Ok(normalized);
    }
    bail!(
        "Refusing Legacy Compatibility download from non-allowlisted URL: {normalized}"
    );
}

fn validate_legacy_compat_dest(dest: &Path, base: &Path, config: &Config) -> Result<()> {
    ensure!(
        !dest.as_os_str().is_empty(),
        "Legacy Compatibility destination directory is empty"
    );
    ensure!(
        !storage::has_reparse_component(dest),
        "Refusing Legacy Compatibility install into reparse point or symlink path: {}",
        dest.display()
    );
    if let Some(parent) = dest.parent().filter(|p| !p.as_os_str().is_empty()) {
        ensure!(
            !storage::has_reparse_component(parent),
            "Refusing Legacy Compatibility install under reparse point or symlink parent path: {}",
            parent.display()
        );
    }
    if let Some(name) = dest.file_name().and_then(|n| n.to_str()) {
        for forbidden in FORBIDDEN_LEGACY_COMPAT_NAMES {
            ensure!(
                !name.eq_ignore_ascii_case(forbidden),
                "Refusing Legacy Compatibility install into protected folder '{forbidden}'"
            );
        }
    }
    let dest_key = norm_key(dest);
    let mut protected_paths = vec![
        base.join(crate::config::ENGINE_SUBDIR_NAME),
        base.join("cache-v08"),
        base.join("data"),
        base.join("SavesVault"),
        base.join("pre-v3-backup"),
        base.join("classic-backup"),
    ];
    if !config.paths.cache_dir.as_os_str().is_empty() {
        protected_paths.push(config.paths.cache_dir.clone());
    }
    if !config.paths.data_dir.as_os_str().is_empty() {
        protected_paths.push(config.paths.data_dir.clone());
    }
    if !config.paths.game_dir.as_os_str().is_empty() {
        protected_paths.push(config.paths.game_dir.clone());
        if let Some(parent) = config.paths.game_dir.parent() {
            protected_paths.push(parent.join(crate::config::ENGINE_SUBDIR_NAME));
            protected_paths.push(parent.join("cache-v08"));
        }
    }
    for protected in protected_paths {
        let p_key = norm_key(&protected);
        let overlaps = !p_key.is_empty()
            && (dest_key == p_key
                || dest_key.starts_with(&format!("{p_key}\\"))
                || p_key.starts_with(&format!("{dest_key}\\")));
        if overlaps {
            bail!(
                "Refusing Legacy Compatibility install into protected path: {}",
                dest.display()
            );
        }
    }
    Ok(())
}

fn emit_legacy_progress(
    on_progress: &dyn Fn(LegacyCompatProgress),
    stage: &str,
    bytes: u64,
    total: Option<u64>,
    message: impl Into<String>,
) {
    let percent = total.and_then(|t| {
        if t == 0 {
            None
        } else {
            Some(((bytes.saturating_mul(100)) / t).min(100) as u8)
        }
    });
    on_progress(LegacyCompatProgress {
        stage: stage.to_owned(),
        bytes,
        total,
        percent,
        message: message.into(),
    });
}

fn download_legacy_asset(
    client: &reqwest::blocking::Client,
    url: &str,
    dest: &Path,
    max_bytes: u64,
    stage: &str,
    label: &str,
    on_progress: &dyn Fn(LegacyCompatProgress),
) -> Result<()> {
    use std::io::Read as _;
    use std::io::Write as _;

    const PROGRESS_THROTTLE_BYTES: u64 = 128 * 1024;

    let resp = client
        .get(url)
        .send()
        .with_context(|| format!("Requesting {url}"))?;
    let status = resp.status();
    if status == reqwest::StatusCode::NOT_FOUND {
        bail!("asset_not_published: {url} returned HTTP 404");
    }
    ensure!(
        status.is_success(),
        "Download failed for {url}: HTTP {status}"
    );
    let content_length = resp.content_length();
    emit_legacy_progress(on_progress, stage, 0, content_length, format!("Downloading {label}..."));
    let mut out = fs::File::create(dest)
        .with_context(|| format!("Creating temp file {}", dest.display()))?;
    let mut reader = resp.take(max_bytes.saturating_add(1));
    let mut buf = [0u8; 64 * 1024];
    let mut total: u64 = 0;
    let mut last_reported: u64 = 0;
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        total = total.saturating_add(n as u64);
        ensure!(
            total <= max_bytes,
            "Downloaded asset exceeded maximum allowed size ({max_bytes} bytes): {url}"
        );
        out.write_all(&buf[..n])?;
        if total.saturating_sub(last_reported) >= PROGRESS_THROTTLE_BYTES {
            last_reported = total;
            emit_legacy_progress(
                on_progress,
                stage,
                total,
                content_length,
                format!("Downloading {label}..."),
            );
        }
    }
    out.flush()?;
    if total > last_reported || total == 0 {
        emit_legacy_progress(
            on_progress,
            stage,
            total,
            content_length.or(Some(total)),
            format!("Downloaded {label}"),
        );
    }
    Ok(())
}

pub fn download_and_install_legacy_compat_from_base_url_with_progress(
    base_url: &str,
    base: &Path,
    config: &Config,
    pubkey: &[u8; 32],
    dest_override: Option<&Path>,
    on_progress: &dyn Fn(LegacyCompatProgress),
) -> Result<LegacyCompatResult> {
    let url_base = validate_legacy_compat_base_url(base_url)?;
    ensure!(
        !storage::has_reparse_component(base),
        "Refusing Legacy Compatibility install with reparse point in base directory"
    );
    let dest_dir = dest_override
        .map(Path::to_path_buf)
        .unwrap_or_else(|| default_legacy_compat_dir(base, config));
    validate_legacy_compat_dest(&dest_dir, base, config)?;
    if dest_override.is_none() {
        check_legacy_compat_free_space(&dest_dir)?;
    }

    let tmp = tempfile::Builder::new()
        .prefix("dukkan-legacy-v080-")
        .tempdir()
        .context("Creating temporary directory for Legacy Compatibility download")?;
    let sums_path = tmp.path().join(crate::installer::CHECKSUMS_NAME);
    let sig_path = tmp.path().join(crate::installer::CHECKSUMS_SIG_NAME);
    let zip_path = tmp.path().join(LEGACY_COMPAT_ASSET);

    let client = reqwest::blocking::Client::builder()
        .redirect(legacy_compat_redirect_policy())
        .timeout(std::time::Duration::from_secs(300))
        .build()
        .context("Building HTTP client")?;

    download_legacy_asset(
        &client,
        &format!("{url_base}{}", crate::installer::CHECKSUMS_NAME),
        &sums_path,
        crate::installer::MAX_CHECKSUMS_BYTES as u64,
        "checksums",
        crate::installer::CHECKSUMS_NAME,
        on_progress,
    )?;
    download_legacy_asset(
        &client,
        &format!("{url_base}{}", crate::installer::CHECKSUMS_SIG_NAME),
        &sig_path,
        crate::installer::MAX_SIGNATURE_BYTES as u64,
        "signature",
        crate::installer::CHECKSUMS_SIG_NAME,
        on_progress,
    )?;
    download_legacy_asset(
        &client,
        &format!("{url_base}{LEGACY_COMPAT_ASSET}"),
        &zip_path,
        MAX_LEGACY_COMPAT_ZIP_BYTES,
        "download",
        LEGACY_COMPAT_ASSET,
        on_progress,
    )?;

    emit_legacy_progress(on_progress, "verify", 0, None, "Verifying signature and SHA-256 checksum...");
    let sums_bytes = fs::read(&sums_path).context("Reading downloaded SHA256SUMS.txt")?;
    let sig_bytes = fs::read(&sig_path).context("Reading downloaded SHA256SUMS.txt.sig")?;
    crate::installer::verify_checksums_ed25519(&sums_bytes, &sig_bytes, pubkey)?;
    let sums_text =
        std::str::from_utf8(&sums_bytes).context("SHA256SUMS.txt is not valid UTF-8")?;
    crate::installer::verify_checksums_header(sums_text, LEGACY_COMPAT_REPO, LEGACY_COMPAT_TAG)?;
    let expected_sha =
        crate::installer::extract_checksum_for_asset(sums_text, LEGACY_COMPAT_ASSET)?;
    let actual_sha = crate::installer::sha256_file_hex(&zip_path)?;
    ensure!(
        actual_sha.eq_ignore_ascii_case(&expected_sha),
        "SHA-256 mismatch for {LEGACY_COMPAT_ASSET}: expected {expected_sha}, got {actual_sha}"
    );

    // Back up active saves before writing launcher-config.json side-by-side.
    let active_data_dir = if !config.paths.data_dir.as_os_str().is_empty() {
        config.paths.data_dir.clone()
    } else {
        base.join("data")
    };
    let saves_backup_zip = if pcsetup::has_saved_game_data(&active_data_dir) {
        emit_legacy_progress(on_progress, "backup", 0, None, "Backing up current saves...");
        if let Err(err) = pcsetup::sync_saves_to_vault(&active_data_dir) {
            eprintln!("SavesVault sync note before Legacy Compatibility v0.8.0 install: {err:#}");
        }
        let backup_root = base.join("save-backups");
        ensure!(
            !storage::has_reparse_component(&backup_root),
            "Refusing to write saves backup through a reparse point or symlink: {}",
            backup_root.display()
        );
        fs::create_dir_all(&backup_root).context(
            "Creating save-backups directory before installing Legacy Compatibility v0.8.0",
        )?;
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0);
        let zip_dest = backup_root.join(format!("pre-legacy-v080-{ts}.zip"));
        pcsetup::backup_saves_zip(&active_data_dir, &zip_dest)
            .context("Backing up your current saves before installing Legacy Compatibility v0.8.0")?;
        Some(clean_display_path(&zip_dest))
    } else {
        None
    };

    let game_bindings = config.paths.game_dir.join("bindings.ini");
    let data_bindings = active_data_dir.join("bindings.ini");
    let bindings_preserved = (!config.paths.game_dir.as_os_str().is_empty()
        && game_bindings.is_file()
        && !storage::is_reparse_point(&game_bindings))
        || (data_bindings.is_file() && !storage::is_reparse_point(&data_bindings));

    emit_legacy_progress(on_progress, "extract", 0, None, "Extracting Legacy Compatibility v0.8.0...");
    let parent_dir = dest_dir
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(base);
    fs::create_dir_all(parent_dir)
        .with_context(|| format!("Creating parent directory {}", parent_dir.display()))?;
    let pid = std::process::id();
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let staging_dir = parent_dir.join(format!(".dukkan-legacy-v080-staging-{pid}-{stamp}"));
    ensure!(
        !staging_dir.exists(),
        "Refusing to overwrite unexpected existing staging directory: {}",
        staging_dir.display()
    );
    fs::create_dir(&staging_dir)
        .with_context(|| format!("Creating staging directory {}", staging_dir.display()))?;
    let mut staging_guard = StagingCleanup {
        path: Some(staging_dir.clone()),
    };

    crate::installer::safe_extract_zip(&zip_path, &staging_dir)?;

    find_legacy_compat_exe(&staging_dir).ok_or_else(|| {
        anyhow::anyhow!(
            "Extracted archive did not contain {PORT_EXE_NAME} or {ENGINE_EXE_NAME}"
        )
    })?;

    let cache_dir = dest_dir.join("cache-v06");
    let mut paths_obj = serde_json::Map::new();
    if !config.paths.game_dir.as_os_str().is_empty() {
        paths_obj.insert(
            "gameDir".to_owned(),
            serde_json::Value::String(clean_display_path(&config.paths.game_dir)),
        );
    }
    paths_obj.insert(
        "dataDir".to_owned(),
        serde_json::Value::String(clean_display_path(&active_data_dir)),
    );
    paths_obj.insert(
        "cacheDir".to_owned(),
        serde_json::Value::String(clean_display_path(&cache_dir)),
    );
    let launcher_cfg = serde_json::json!({ "paths": paths_obj });
    let mut encoded = serde_json::to_vec_pretty(&launcher_cfg)?;
    encoded.push(b'\n');
    atomic_write_bytes(&staging_dir.join("launcher-config.json"), &encoded)?;

    ensure!(
        !storage::has_reparse_component(&dest_dir),
        "Refusing Legacy Compatibility swap through a reparse point or symlink: {}",
        dest_dir.display()
    );
    if dest_dir.exists() {
        if let Some(running) = running_exe_in_dir(&dest_dir) {
            bail!(
                "Close the running Classic Port executable ({running}) before updating Legacy Compatibility v0.8.0."
            );
        }
        let old_dir = parent_dir.join(format!(".dukkan-legacy-v080-old-{pid}-{stamp}"));
        ensure!(
            !old_dir.exists(),
            "Refusing to overwrite unexpected existing backup directory: {}",
            old_dir.display()
        );
        let existing_cache = dest_dir.join("cache-v06");
        let staged_cache = staging_dir.join("cache-v06");
        let preserve_cache = !staged_cache.exists()
            && !storage::is_reparse_point(&staged_cache)
            && fs::symlink_metadata(&existing_cache)
                .map(|m| m.is_dir())
                .unwrap_or(false)
            && !storage::has_reparse_component(&existing_cache);

        fs::rename(&dest_dir, &old_dir).with_context(|| {
            format!("Moving existing {} aside for atomic update", dest_dir.display())
        })?;
        if let Err(err) = fs::rename(&staging_dir, &dest_dir) {
            let restore_note = match fs::rename(&old_dir, &dest_dir) {
                Ok(()) => String::new(),
                Err(restore_err) => format!(
                    " (previous install remains at {}; restore error: {restore_err})",
                    old_dir.display()
                ),
            };
            return Err(err).with_context(|| {
                format!(
                    "Replacing {} with staged Legacy Compatibility v0.8.0 build{restore_note}",
                    dest_dir.display()
                )
            });
        }
        staging_guard.path = None;
        if preserve_cache {
            let old_cache = old_dir.join("cache-v06");
            if !storage::has_reparse_component(&old_cache) {
                let new_cache = dest_dir.join("cache-v06");
                if let Err(err) = fs::rename(&old_cache, &new_cache) {
                    let restore_note = match fs::rename(&dest_dir, &staging_dir) {
                        Ok(()) => {
                            staging_guard.path = Some(staging_dir.clone());
                            match fs::rename(&old_dir, &dest_dir) {
                                Ok(()) => String::new(),
                                Err(restore_err) => format!(
                                    " (previous install remains at {}; restore error: {restore_err})",
                                    old_dir.display()
                                ),
                            }
                        }
                        Err(rollback_err) => format!(
                            " (could not roll back {}; previous install remains at {}: {rollback_err})",
                            dest_dir.display(),
                            old_dir.display()
                        ),
                    };
                    return Err(err).with_context(|| {
                        format!(
                            "Preserving existing cache-v06 into {} during Legacy Compatibility v0.8.0 update{restore_note}",
                            new_cache.display()
                        )
                    });
                }
            }
        }
        let _ = fs::remove_dir_all(&old_dir);
    } else {
        fs::rename(&staging_dir, &dest_dir).with_context(|| {
            format!(
                "Moving staged Legacy Compatibility v0.8.0 build into {}",
                dest_dir.display()
            )
        })?;
        staging_guard.path = None;
    }

    let exe_path = find_legacy_compat_exe(&dest_dir).ok_or_else(|| {
        anyhow::anyhow!(
            "Installed directory did not contain {PORT_EXE_NAME} or {ENGINE_EXE_NAME}"
        )
    })?;

    emit_legacy_progress(
        on_progress,
        "complete",
        100,
        Some(100),
        "Legacy Compatibility v0.8.0 installed",
    );

    Ok(LegacyCompatResult {
        ok: true,
        install_dir: clean_display_path(&dest_dir),
        exe_path: clean_display_path(&exe_path),
        tag: LEGACY_COMPAT_TAG.to_owned(),
        repo: LEGACY_COMPAT_REPO.to_owned(),
        cache_dir: clean_display_path(&cache_dir),
        saves_backup_zip,
        bindings_preserved,
    })
}

pub fn download_and_install_legacy_compat_from_base_url(
    base_url: &str,
    base: &Path,
    config: &Config,
    pubkey: &[u8; 32],
    dest_override: Option<&Path>,
) -> Result<LegacyCompatResult> {
    download_and_install_legacy_compat_from_base_url_with_progress(
        base_url,
        base,
        config,
        pubkey,
        dest_override,
        &|_| {},
    )
}

pub fn download_and_install_legacy_compat_v080_with_progress(
    base: &Path,
    config: &Config,
    on_progress: &dyn Fn(LegacyCompatProgress),
) -> Result<LegacyCompatResult> {
    download_and_install_legacy_compat_from_base_url_with_progress(
        LEGACY_COMPAT_BASE_URL,
        base,
        config,
        LEGACY_COMPAT_PUBKEY,
        None,
        on_progress,
    )
}

pub fn download_and_install_legacy_compat_v080(
    base: &Path,
    config: &Config,
) -> Result<LegacyCompatResult> {
    download_and_install_legacy_compat_v080_with_progress(base, config, &|_| {})
}

pub fn check_legacy_compat_free_space(dest_dir: &Path) -> Result<()> {
    if let Some(free) = pcsetup::free_bytes(dest_dir)
        && free < LEGACY_COMPAT_MIN_FREE_BYTES
    {
        let need_gb = LEGACY_COMPAT_MIN_FREE_BYTES as f64 / 1_000_000_000.0;
        let free_gb = free as f64 / 1_000_000_000.0;
        let drive = pcsetup::drive_label(dest_dir);
        bail!(
            "Not enough free space on {drive} for Legacy Compatibility v0.8.0 (need {need_gb:.1} GB free, found {free_gb:.1} GB). Free up space on that drive and try again."
        );
    }
    Ok(())
}

#[cfg(windows)]
fn running_exe_in_dir(dir: &Path) -> Option<String> {
    use std::os::windows::process::CommandExt;
    use windows::Win32::{
        Foundation::CloseHandle,
        System::Threading::{
            OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
            QueryFullProcessImageNameW,
        },
    };
    use windows::core::PWSTR;

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let dir_key = norm_key(dir);
    if dir_key.is_empty() {
        return None;
    }
    let tasklist_path = std::env::var_os("SystemRoot")
        .map(|root| std::path::PathBuf::from(root).join("System32").join("tasklist.exe"))
        .filter(|p| p.is_file())
        .or_else(|| {
            let fallback = std::path::PathBuf::from(r"C:\Windows\System32\tasklist.exe");
            fallback.is_file().then_some(fallback)
        })
        .unwrap_or_else(|| std::path::PathBuf::from("tasklist.exe"));
    let output = std::process::Command::new(tasklist_path)
        .args(["/FO", "CSV", "/NH"])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    for line in text.lines() {
        let mut cols = line.split("\",\"");
        let Some(raw_name) = cols.next() else {
            continue;
        };
        let name = raw_name.trim_matches('"');
        if !name.eq_ignore_ascii_case(PORT_EXE_NAME)
            && !name.eq_ignore_ascii_case(ENGINE_EXE_NAME)
        {
            continue;
        }
        let Some(raw_pid) = cols.next() else {
            continue;
        };
        let Ok(pid) = raw_pid.trim_matches('"').parse::<u32>() else {
            continue;
        };
        if pid == 0 {
            continue;
        }
        let image_path = unsafe {
            let Ok(handle) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
                continue;
            };
            let mut buf = [0u16; 1024];
            let mut len = buf.len() as u32;
            let ok = QueryFullProcessImageNameW(
                handle,
                PROCESS_NAME_WIN32,
                PWSTR(buf.as_mut_ptr()),
                &mut len,
            )
            .is_ok();
            let _ = CloseHandle(handle);
            if ok && len > 0 {
                Some(String::from_utf16_lossy(&buf[..len as usize]))
            } else {
                None
            }
        };
        if let Some(full) = image_path {
            let exe_key = norm_key(Path::new(&full));
            if exe_key.starts_with(&format!("{dir_key}\\")) {
                return Some(full);
            }
        }
    }
    None
}

#[cfg(not(windows))]
fn running_exe_in_dir(_dir: &Path) -> Option<String> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_signed_fixture_files(
        files: &[(&str, &[u8])],
    ) -> (Vec<u8>, Vec<u8>, Vec<u8>, [u8; 32]) {
        use ring::rand::SystemRandom;
        use ring::signature::{Ed25519KeyPair, KeyPair};
        use sha2::{Digest, Sha256};
        use std::io::Write;

        let mut zip_buf = Vec::new();
        {
            let mut zw = zip::ZipWriter::new(std::io::Cursor::new(&mut zip_buf));
            let opts = zip::write::SimpleFileOptions::default();
            for (name, bytes) in files {
                zw.start_file(*name, opts).unwrap();
                zw.write_all(bytes).unwrap();
            }
            zw.finish().unwrap();
        }
        let hash_hex = hex::encode(Sha256::digest(&zip_buf));
        let sums = format!(
            "# DukkanGames Port {LEGACY_COMPAT_REPO} {LEGACY_COMPAT_TAG}\n{hash_hex}  {LEGACY_COMPAT_ASSET}\n"
        )
        .into_bytes();

        let rng = SystemRandom::new();
        let pkcs8 = Ed25519KeyPair::generate_pkcs8(&rng).unwrap();
        let kp = Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).unwrap();
        let pubkey: [u8; 32] = kp.public_key().as_ref().try_into().unwrap();
        let sig = kp.sign(&sums).as_ref().to_vec();
        (sums, sig, zip_buf, pubkey)
    }

    fn make_signed_fixture(entry_name: &str, entry_bytes: &[u8]) -> (Vec<u8>, Vec<u8>, Vec<u8>, [u8; 32]) {
        if entry_name == PORT_EXE_NAME {
            make_signed_fixture_files(&[
                (PORT_EXE_NAME, entry_bytes),
                (ENGINE_EXE_NAME, b"MZ-legacy-engine"),
            ])
        } else {
            make_signed_fixture_files(&[(entry_name, entry_bytes)])
        }
    }

    fn spawn_mock_release_server(
        routes: Vec<(String, u16, Vec<u8>)>,
        expected_hits: usize,
    ) -> (String, std::thread::JoinHandle<()>) {
        use std::io::{Read, Write};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = std::thread::spawn(move || {
            for _ in 0..expected_hits {
                let Ok((mut stream, _)) = listener.accept() else {
                    break;
                };
                let mut req = [0u8; 2048];
                let n = stream.read(&mut req).unwrap_or(0);
                let line = std::str::from_utf8(&req[..n])
                    .unwrap_or("")
                    .lines()
                    .next()
                    .unwrap_or("");
                let path = line.split_whitespace().nth(1).unwrap_or("/");
                if let Some((_, status, body)) = routes.iter().find(|(p, _, _)| p == path) {
                    let reason = if *status == 200 { "OK" } else { "Not Found" };
                    let hdr = format!(
                        "HTTP/1.1 {status} {reason}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = stream.write_all(hdr.as_bytes());
                    let _ = stream.write_all(body);
                } else {
                    let _ = stream.write_all(
                        b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    );
                }
                let _ = stream.flush();
            }
        });
        (format!("http://127.0.0.1:{port}/"), handle)
    }

    #[test]
    fn legacy_compat_valid_signed_zip_installs_side_by_side() {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path().join("base");
        let game = seed_game_dir(tmp.path());
        fs::create_dir_all(base.join("cache-v08")).unwrap();
        fs::write(base.join("cache-v08/keep.bin"), b"warm-v08").unwrap();
        let data_dir = base.join("data");
        fs::create_dir_all(data_dir.join("7952987A/saves")).unwrap();
        fs::write(data_dir.join("7952987A/saves/slot1.sav"), b"save-v3").unwrap();
        fs::write(game.join("bindings.ini"), b"[keys]\njump = Space\n").unwrap();

        let mut cfg = Config::initial(&base);
        cfg.paths.game_dir = game.clone();
        cfg.paths.data_dir = data_dir.clone();
        cfg.paths.cache_dir = base.join("cache-v08");

        let (sums, sig, zip_buf, pubkey) = make_signed_fixture(PORT_EXE_NAME, b"MZ-legacy");
        let (url, server) = spawn_mock_release_server(
            vec![
                (format!("/{}", crate::installer::CHECKSUMS_NAME), 200, sums),
                (format!("/{}", crate::installer::CHECKSUMS_SIG_NAME), 200, sig),
                (format!("/{LEGACY_COMPAT_ASSET}"), 200, zip_buf),
            ],
            3,
        );

        let res = download_and_install_legacy_compat_from_base_url(&url, &base, &cfg, &pubkey, None)
            .expect("valid signed zip should install side-by-side");
        server.join().unwrap();

        assert!(res.ok);
        assert!(res.bindings_preserved);
        assert!(PathBuf::from(&res.exe_path).is_file());
        assert!(res.cache_dir.ends_with("cache-v06"));
        // Protected dirs untouched.
        assert_eq!(fs::read(base.join("cache-v08/keep.bin")).unwrap(), b"warm-v08");
        assert_eq!(fs::read(data_dir.join("7952987A/saves/slot1.sav")).unwrap(), b"save-v3");
        assert_eq!(fs::read(game.join("bindings.ini")).unwrap(), b"[keys]\njump = Space\n");
    }

    #[test]
    fn legacy_compat_rejects_tampered_signature() {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path().join("base");
        let game = seed_game_dir(tmp.path());
        fs::create_dir_all(&base).unwrap();
        let mut cfg = Config::initial(&base);
        cfg.paths.game_dir = game;

        let (sums, mut sig, zip_buf, pubkey) = make_signed_fixture(PORT_EXE_NAME, b"MZ-legacy");
        sig[0] ^= 0xFF;
        let (url, server) = spawn_mock_release_server(
            vec![
                (format!("/{}", crate::installer::CHECKSUMS_NAME), 200, sums),
                (format!("/{}", crate::installer::CHECKSUMS_SIG_NAME), 200, sig),
                (format!("/{LEGACY_COMPAT_ASSET}"), 200, zip_buf),
            ],
            3,
        );

        let err = download_and_install_legacy_compat_from_base_url(&url, &base, &cfg, &pubkey, None)
            .expect_err("tampered signature must be rejected");
        server.join().unwrap();
        assert!(err.to_string().to_lowercase().contains("signature"));
    }

    #[test]
    fn legacy_compat_404_returns_asset_not_published() {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path().join("base");
        let game = seed_game_dir(tmp.path());
        fs::create_dir_all(&base).unwrap();
        let mut cfg = Config::initial(&base);
        cfg.paths.game_dir = game;

        let (_, _, _, pubkey) = make_signed_fixture(PORT_EXE_NAME, b"MZ");
        let (url, server) = spawn_mock_release_server(vec![], 1);

        let err = download_and_install_legacy_compat_from_base_url(&url, &base, &cfg, &pubkey, None)
            .expect_err("HTTP 404 must return asset_not_published");
        server.join().unwrap();
        assert!(err.to_string().contains("asset_not_published"));
    }

    #[test]
    fn legacy_compat_rejects_colliding_dest_and_path_traversal_zip() {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path().join("base");
        let game = seed_game_dir(tmp.path());
        fs::create_dir_all(&base).unwrap();
        let mut cfg = Config::initial(&base);
        cfg.paths.game_dir = game;

        let (_, _, _, pubkey) = make_signed_fixture(PORT_EXE_NAME, b"MZ");
        let colliding = base.join("cache-v08");
        let err = download_and_install_legacy_compat_from_base_url(
            "http://127.0.0.1:9/",
            &base,
            &cfg,
            &pubkey,
            Some(&colliding),
        )
        .expect_err("colliding dest must be rejected");
        assert!(err.to_string().to_lowercase().contains("protected"));

        // Path traversal zip entry must be rejected by safe_extract_zip.
        let (sums, sig, zip_buf, pubkey2) = make_signed_fixture("../escape.txt", b"bad");
        let (url, server) = spawn_mock_release_server(
            vec![
                (format!("/{}", crate::installer::CHECKSUMS_NAME), 200, sums),
                (format!("/{}", crate::installer::CHECKSUMS_SIG_NAME), 200, sig),
                (format!("/{LEGACY_COMPAT_ASSET}"), 200, zip_buf),
            ],
            3,
        );
        let err2 = download_and_install_legacy_compat_from_base_url(&url, &base, &cfg, &pubkey2, None)
            .expect_err("path traversal zip must be rejected");
        server.join().unwrap();
        assert!(!tmp.path().join("escape.txt").exists());
        assert!(!err2.to_string().is_empty());
    }

    #[test]
    fn legacy_compat_redirect_allowlist_checks_scheme_and_host() {
        let ok_github = reqwest::Url::parse("https://github.com/Lhbsh12/dukkangames-port/releases/download/v0.8.0-dukkangames.7/a.zip").unwrap();
        let ok_objects = reqwest::Url::parse("https://objects.githubusercontent.com/github-production-release-asset-2e65be/a.zip").unwrap();
        let ok_release_assets = reqwest::Url::parse("https://RELEASE-ASSETS.GITHUBUSERCONTENT.COM/a.zip").unwrap();
        let ok_gh_releases = reqwest::Url::parse("https://github-releases.githubusercontent.com/a.zip").unwrap();
        assert!(is_allowed_legacy_redirect(&ok_github));
        assert!(is_allowed_legacy_redirect(&ok_objects));
        assert!(is_allowed_legacy_redirect(&ok_release_assets));
        assert!(is_allowed_legacy_redirect(&ok_gh_releases));

        let bad_host = reqwest::Url::parse("https://evil.example.com/a.zip").unwrap();
        let bad_downgrade = reqwest::Url::parse("http://github.com/a.zip").unwrap();
        assert!(!is_allowed_legacy_redirect(&bad_host));
        assert!(!is_allowed_legacy_redirect(&bad_downgrade));
    }

    #[test]
    fn legacy_compat_zip_missing_exe_aborts_without_creating_dest_or_staging() {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path().join("base");
        let game = seed_game_dir(tmp.path());
        fs::create_dir_all(&base).unwrap();
        let mut cfg = Config::initial(&base);
        cfg.paths.game_dir = game;

        let dest = default_legacy_compat_dir(&base, &cfg);
        let (sums, sig, zip_buf, pubkey) = make_signed_fixture("README.txt", b"no exe here");
        let (url, server) = spawn_mock_release_server(
            vec![
                (format!("/{}", crate::installer::CHECKSUMS_NAME), 200, sums),
                (format!("/{}", crate::installer::CHECKSUMS_SIG_NAME), 200, sig),
                (format!("/{LEGACY_COMPAT_ASSET}"), 200, zip_buf),
            ],
            3,
        );

        let err = download_and_install_legacy_compat_from_base_url(&url, &base, &cfg, &pubkey, None)
            .expect_err("zip without exe must fail");
        server.join().unwrap();
        assert!(err.to_string().contains(PORT_EXE_NAME));
        assert!(!dest.exists(), "dest_dir must not be created when zip lacks exe");

        let parent = dest.parent().unwrap();
        let leftover_staging = fs::read_dir(parent)
            .unwrap()
            .flatten()
            .any(|e| e.file_name().to_string_lossy().starts_with(".dukkan-legacy-v080-staging-"));
        assert!(!leftover_staging, "staging directory must be cleaned up on failure");
    }

    #[test]
    fn legacy_compat_progress_and_save_backups_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path().join("base");
        let game = seed_game_dir(tmp.path());
        let data_dir = base.join("data");
        fs::create_dir_all(data_dir.join("7952987A/saves")).unwrap();
        fs::write(data_dir.join("7952987A/saves/slot1.sav"), b"save-v3").unwrap();

        let mut cfg = Config::initial(&base);
        cfg.paths.game_dir = game;
        cfg.paths.data_dir = data_dir;

        let (sums, sig, zip_buf, pubkey) = make_signed_fixture(PORT_EXE_NAME, b"MZ-legacy");
        let (url, server) = spawn_mock_release_server(
            vec![
                (format!("/{}", crate::installer::CHECKSUMS_NAME), 200, sums),
                (format!("/{}", crate::installer::CHECKSUMS_SIG_NAME), 200, sig),
                (format!("/{LEGACY_COMPAT_ASSET}"), 200, zip_buf),
            ],
            3,
        );

        let events = std::sync::Mutex::new(Vec::<String>::new());
        let res = download_and_install_legacy_compat_from_base_url_with_progress(
            &url,
            &base,
            &cfg,
            &pubkey,
            None,
            &|p| events.lock().unwrap().push(p.stage),
        )
        .expect("valid signed zip should succeed with progress");
        server.join().unwrap();

        let stages = events.into_inner().unwrap();
        assert!(stages.iter().any(|s| s == "download"), "missing download stage: {stages:?}");
        assert!(stages.iter().any(|s| s == "complete"), "missing complete stage: {stages:?}");

        let backup_zip = res.saves_backup_zip.expect("backup zip path must be returned");
        assert!(
            backup_zip.contains("save-backups") && backup_zip.contains("pre-legacy-v080-"),
            "backup zip must live under save-backups/pre-legacy-v080-*.zip, got: {backup_zip}"
        );
        assert!(
            !backup_zip.contains("pre-v3-backup"),
            "backup zip must not live under pre-v3-backup: {backup_zip}"
        );
        assert!(PathBuf::from(&backup_zip).is_file());
    }

    #[test]
    fn legacy_compat_aborts_when_save_backups_blocked_by_file() {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path().join("base");
        let game = seed_game_dir(tmp.path());
        let data_dir = base.join("data");
        fs::create_dir_all(data_dir.join("7952987A/saves")).unwrap();
        fs::write(data_dir.join("7952987A/saves/slot1.sav"), b"save-v3").unwrap();
        // Block creation of base/save-backups directory with a regular file.
        fs::write(base.join("save-backups"), b"blocker").unwrap();

        let mut cfg = Config::initial(&base);
        cfg.paths.game_dir = game;
        cfg.paths.data_dir = data_dir;
        let dest = default_legacy_compat_dir(&base, &cfg);

        let (sums, sig, zip_buf, pubkey) = make_signed_fixture(PORT_EXE_NAME, b"MZ-legacy");
        let (url, server) = spawn_mock_release_server(
            vec![
                (format!("/{}", crate::installer::CHECKSUMS_NAME), 200, sums),
                (format!("/{}", crate::installer::CHECKSUMS_SIG_NAME), 200, sig),
                (format!("/{LEGACY_COMPAT_ASSET}"), 200, zip_buf),
            ],
            3,
        );

        let err = download_and_install_legacy_compat_from_base_url(&url, &base, &cfg, &pubkey, None)
            .expect_err("install must abort when save backup fails");
        server.join().unwrap();
        assert!(!err.to_string().is_empty());
        assert!(!dest.exists(), "dest_dir must not be created when save backup fails");
    }

    #[test]
    fn legacy_compat_reinstall_preserves_cache_v06() {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path().join("base");
        let game = seed_game_dir(tmp.path());
        fs::create_dir_all(&base).unwrap();
        let mut cfg = Config::initial(&base);
        cfg.paths.game_dir = game;

        let (sums1, sig1, zip1, pubkey1) = make_signed_fixture(PORT_EXE_NAME, b"MZ-legacy-v1");
        let (url1, server1) = spawn_mock_release_server(
            vec![
                (format!("/{}", crate::installer::CHECKSUMS_NAME), 200, sums1),
                (format!("/{}", crate::installer::CHECKSUMS_SIG_NAME), 200, sig1),
                (format!("/{LEGACY_COMPAT_ASSET}"), 200, zip1),
            ],
            3,
        );
        let res1 = download_and_install_legacy_compat_from_base_url(&url1, &base, &cfg, &pubkey1, None)
            .expect("first v0.8.0 install should succeed");
        server1.join().unwrap();

        let dest = PathBuf::from(&res1.install_dir);
        let cache_dir = dest.join("cache-v06");
        fs::create_dir_all(cache_dir.join("sub")).unwrap();
        fs::write(cache_dir.join("shaders.bin"), b"warm-v06-shaders").unwrap();
        fs::write(cache_dir.join("sub/pipeline.bin"), b"warm-v06-pipe").unwrap();

        let (sums2, sig2, zip2, pubkey2) = make_signed_fixture(PORT_EXE_NAME, b"MZ-legacy-v2");
        let (url2, server2) = spawn_mock_release_server(
            vec![
                (format!("/{}", crate::installer::CHECKSUMS_NAME), 200, sums2),
                (format!("/{}", crate::installer::CHECKSUMS_SIG_NAME), 200, sig2),
                (format!("/{LEGACY_COMPAT_ASSET}"), 200, zip2),
            ],
            3,
        );
        let res2 = download_and_install_legacy_compat_from_base_url(&url2, &base, &cfg, &pubkey2, None)
            .expect("reinstall of v0.8.0 should succeed");
        server2.join().unwrap();

        assert_eq!(fs::read(PathBuf::from(&res2.exe_path)).unwrap(), b"MZ-legacy-v2");
        assert_eq!(fs::read(cache_dir.join("shaders.bin")).unwrap(), b"warm-v06-shaders");
        assert_eq!(fs::read(cache_dir.join("sub/pipeline.bin")).unwrap(), b"warm-v06-pipe");
    }

    #[cfg(windows)]
    #[test]
    fn legacy_compat_reinstall_skips_reparse_cache_v06() {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path().join("base");
        let game = seed_game_dir(tmp.path());
        fs::create_dir_all(&base).unwrap();
        let mut cfg = Config::initial(&base);
        cfg.paths.game_dir = game;

        let (sums1, sig1, zip1, pubkey1) = make_signed_fixture(PORT_EXE_NAME, b"MZ-legacy-v1");
        let (url1, server1) = spawn_mock_release_server(
            vec![
                (format!("/{}", crate::installer::CHECKSUMS_NAME), 200, sums1),
                (format!("/{}", crate::installer::CHECKSUMS_SIG_NAME), 200, sig1),
                (format!("/{LEGACY_COMPAT_ASSET}"), 200, zip1),
            ],
            3,
        );
        let res1 = download_and_install_legacy_compat_from_base_url(&url1, &base, &cfg, &pubkey1, None)
            .expect("first v0.8.0 install should succeed");
        server1.join().unwrap();

        let dest = PathBuf::from(&res1.install_dir);
        let external_target = tmp.path().join("external-target");
        fs::create_dir_all(&external_target).unwrap();
        fs::write(external_target.join("keep.bin"), b"outside").unwrap();

        let junction_path = dest.join("cache-v06");
        let status = std::process::Command::new("cmd")
            .args([
                "/C",
                "mklink",
                "/J",
                &junction_path.to_string_lossy(),
                &external_target.to_string_lossy(),
            ])
            .status()
            .expect("mklink /J should spawn");
        assert!(status.success(), "mklink /J must succeed");
        assert!(storage::has_reparse_component(&junction_path));

        let (sums2, sig2, zip2, pubkey2) = make_signed_fixture(PORT_EXE_NAME, b"MZ-legacy-v2");
        let (url2, server2) = spawn_mock_release_server(
            vec![
                (format!("/{}", crate::installer::CHECKSUMS_NAME), 200, sums2),
                (format!("/{}", crate::installer::CHECKSUMS_SIG_NAME), 200, sig2),
                (format!("/{LEGACY_COMPAT_ASSET}"), 200, zip2),
            ],
            3,
        );
        let res2 = download_and_install_legacy_compat_from_base_url(&url2, &base, &cfg, &pubkey2, None)
            .expect("reinstall with reparse cache-v06 should succeed and skip reparse dir");
        server2.join().unwrap();

        assert_eq!(fs::read(PathBuf::from(&res2.exe_path)).unwrap(), b"MZ-legacy-v2");
        assert!(!junction_path.exists(), "reparse-point cache-v06 must not be preserved");
        assert_eq!(fs::read(external_target.join("keep.bin")).unwrap(), b"outside");
    }

    fn seed_game_dir(root: &Path) -> PathBuf {
        let game = root.join("GTA 6").join("Game Files");
        fs::create_dir_all(&game).unwrap();
        fs::write(game.join(crate::config::GAME_EXE), b"MZ-game").unwrap();
        fs::write(game.join("bindings.ini"), b"[keys]\njump = Space\n").unwrap();
        game
    }

    fn seed_legacy_port(dir: &Path) {
        fs::create_dir_all(dir.join("cache-v06")).unwrap();
        fs::write(dir.join("cache-v06/shaders.bin"), b"warm-v06").unwrap();
        fs::write(dir.join(PORT_EXE_NAME), b"MZ-legacy-port").unwrap();
        fs::write(dir.join(ENGINE_EXE_NAME), b"MZ-legacy-engine").unwrap();
    }

    #[test]
    fn inspect_detects_sibling_legacy_port_and_rejects_v3_overwritten_engine() {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path().join("appdata-port");
        fs::create_dir_all(&base).unwrap();
        let game = seed_game_dir(tmp.path());
        let legacy = tmp.path().join("GTA 6").join("DukkanGames Port");

        let mut cfg = Config::initial(&base);
        cfg.paths.game_dir = game;

        // Fresh v3 install -> unavailable.
        let none = inspect_previous_port_rollback(&base, &cfg);
        assert!(!none.available);
        assert!(none.port_exe.is_none());

        // Intact sibling legacy port -> available with warm cache-v06.
        seed_legacy_port(&legacy);
        let ok = inspect_previous_port_rollback(&base, &cfg);
        assert!(ok.available);
        assert!(ok.engine_present && ok.engine_intact);
        assert!(ok.has_legacy_cache);
        assert_eq!(ok.legacy_cache_name.as_deref(), Some("cache-v06"));
        assert_eq!(
            norm_key(Path::new(ok.port_dir.as_deref().unwrap())),
            norm_key(&legacy)
        );

        // If engine-meta.json with cache_dir=cache-v08 sits beside DukkanGamesPort.exe, refuse mixing.
        fs::write(
            legacy.join(ENGINE_META_FILE),
            r#"{"version":"1.0.2","cache_dir":"cache-v08","sha256":"abcd"}"#,
        )
        .unwrap();
        let mixed = inspect_previous_port_rollback(&base, &cfg);
        assert!(!mixed.available);
        assert!(mixed.engine_present);
        assert!(!mixed.engine_intact);
        assert!(mixed.reason.as_deref().unwrap().contains("cache-v08"));
    }

    #[test]
    fn execute_rollback_backs_up_newer_saves_preserves_game_bindings_and_restores_port() {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path().join("v3-base");
        let v3_saves = base.join("data").join("7952987A").join("saves").join("slot1");
        let pre_v3 = base.join("pre-v3-backup");
        let v3_cache = base.join("cache-v08");
        fs::create_dir_all(&v3_saves).unwrap();
        fs::create_dir_all(&pre_v3).unwrap();
        fs::create_dir_all(&v3_cache).unwrap();

        fs::write(v3_saves.join("save.dat"), b"newest-v3-progress").unwrap();
        fs::write(v3_cache.join("keep.bin"), b"keep-v08").unwrap();
        fs::write(base.join("activation-receipt.json"), br#"{"ok":true}"#).unwrap();

        let game = seed_game_dir(tmp.path());
        let legacy = tmp.path().join("GTA 6").join("DukkanGames Port");
        seed_legacy_port(&legacy);

        fs::write(
            pre_v3.join("launcher-config.json"),
            serde_json::to_vec(&serde_json::json!({
                "paths": {
                    "dataDir": legacy.join("empty-old-data").to_string_lossy(),
                    "cacheDir": legacy.join("cache-v06").to_string_lossy()
                }
            }))
            .unwrap(),
        )
        .unwrap();
        fs::write(pre_v3.join("shader-prep-receipt.json"), br#"{"classic":1}"#).unwrap();
        fs::write(
            base.join("migration-receipt.json"),
            serde_json::to_vec(&serde_json::json!({
                "sourceVersion": "v0.8.0-dukkangames.7",
                "sourceDir": legacy.to_string_lossy(),
                "migratedAt": "123",
                "itemsMigrated": ["pre-v3-backup"],
                "warnings": []
            }))
            .unwrap(),
        )
        .unwrap();

        let mut cfg = Config::initial(&base);
        cfg.paths.game_dir = game.clone();
        cfg.paths.data_dir = base.join("data");

        let mut shortcut_target = None;
        let mut spawned_exe = None;
        let res = execute_previous_port_rollback_with(
            &base,
            &cfg,
            &RollbackOptions {
                restore_shortcuts: true,
                launch_now: true,
            },
            |exe, _icon| {
                shortcut_target = Some(exe.to_path_buf());
                Ok(vec!["Desktop\\Grand Theft Auto VI.lnk".to_owned()])
            },
            |exe, _dir| {
                spawned_exe = Some(exe.to_path_buf());
                Ok(())
            },
        )
        .unwrap();

        assert!(res.ok);
        assert!(res.launched);
        assert_eq!(res.source_version.as_deref(), Some("v0.8.0-dukkangames.7"));
        assert!(res.saves_backup_zip.as_deref().is_some_and(|p| Path::new(p).is_file()));
        assert_eq!(shortcut_target.as_deref(), Some(legacy.join(PORT_EXE_NAME).as_path()));
        assert_eq!(spawned_exe.as_deref(), Some(legacy.join(PORT_EXE_NAME).as_path()));

        // Restored launcher-config.json must point to newer v3 saves (not empty old dataDir) and legacy engine!
        let restored_cfg = read_json_strip_bom(&legacy.join("launcher-config.json")).unwrap();
        assert_eq!(
            norm_key(Path::new(restored_cfg["paths"]["dataDir"].as_str().unwrap())),
            norm_key(&base.join("data"))
        );
        assert_eq!(
            norm_key(Path::new(restored_cfg["paths"]["larpExe"].as_str().unwrap())),
            norm_key(&legacy.join(ENGINE_EXE_NAME))
        );
        assert_eq!(
            norm_key(Path::new(restored_cfg["paths"]["gameDir"].as_str().unwrap())),
            norm_key(&game)
        );
        assert!(legacy.join("shader-prep-receipt.json").is_file());
        assert!(legacy.join("activation-receipt.json").is_file());

        // Protected assets untouched!
        assert_eq!(fs::read(game.join("bindings.ini")).unwrap(), b"[keys]\njump = Space\n");
        assert_eq!(fs::read(v3_saves.join("save.dat")).unwrap(), b"newest-v3-progress");
        assert_eq!(fs::read(v3_cache.join("keep.bin")).unwrap(), b"keep-v08");
        assert!(pre_v3.is_dir());
        assert!(base.join(GTA_SHORTCUT_MARKER).is_file());
    }

    #[test]
    fn choose_active_saves_dir_picks_newest_mtime_across_candidates() {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path().join("v3-base");
        let port = tmp.path().join("GTA 6").join("DukkanGames Port");
        let old_saves = base.join("data").join("7952987A").join("saves").join("slot1");
        let new_saves = port.join("data").join("7952987A").join("saves").join("slot1");
        fs::create_dir_all(&old_saves).unwrap();
        fs::create_dir_all(&new_saves).unwrap();
        fs::write(old_saves.join("save.dat"), b"older").unwrap();
        std::thread::sleep(std::time::Duration::from_millis(35));
        fs::write(new_saves.join("save.dat"), b"newer").unwrap();

        let mut cfg = Config::initial(&base);
        cfg.paths.data_dir = base.join("data");
        let chosen = choose_active_saves_dir(&base, &cfg, &port);
        assert_eq!(norm_key(&chosen), norm_key(&port.join("data")));
    }

    #[test]
    fn rollback_in_place_base_dir_snapshots_v3_config_and_keeps_onboarding_completed() {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path().join("appdata-port");
        fs::create_dir_all(base.join("pre-v3-backup")).unwrap();
        let game = seed_game_dir(tmp.path());
        seed_legacy_port(&base);

        let mut v3_cfg = Config::initial(&base);
        v3_cfg.paths.game_dir = game.clone();
        v3_cfg.onboarding_completed = true;
        v3_cfg.save(&base).unwrap();

        fs::write(
            base.join("pre-v3-backup").join("launcher-config.json"),
            serde_json::to_vec(&serde_json::json!({
                "paths": { "cacheDir": base.join("cache-v06").to_string_lossy() }
            }))
            .unwrap(),
        )
        .unwrap();

        let res = execute_previous_port_rollback_with(
            &base,
            &v3_cfg,
            &RollbackOptions {
                restore_shortcuts: false,
                launch_now: false,
            },
            |_, _| Ok(Vec::new()),
            |_, _| Ok(()),
        )
        .unwrap();
        assert!(res.ok);
        assert!(base.join("v3-config-backup.json").is_file());
        let restored = read_json_strip_bom(&base.join("launcher-config.json")).unwrap();
        assert_eq!(restored["onboardingCompleted"].as_bool(), Some(true));
        assert_eq!(
            norm_key(Path::new(restored["paths"]["larpExe"].as_str().unwrap())),
            norm_key(&base.join(ENGINE_EXE_NAME))
        );
    }

    #[test]
    fn rollback_preserves_existing_separate_port_config_edits() {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path().join("v3-base");
        fs::create_dir_all(base.join("pre-v3-backup")).unwrap();
        let game = seed_game_dir(tmp.path());
        let legacy = tmp.path().join("GTA 6").join("DukkanGames Port");
        seed_legacy_port(&legacy);

        fs::write(
            base.join("pre-v3-backup").join("launcher-config.json"),
            br#"{"customFlag":"from-old-backup","paths":{}}"#,
        )
        .unwrap();
        fs::write(
            legacy.join("launcher-config.json"),
            br#"{"customFlag":"user-live-edit","paths":{}}"#,
        )
        .unwrap();

        let mut cfg = Config::initial(&base);
        cfg.paths.game_dir = game;
        let res = execute_previous_port_rollback_with(
            &base,
            &cfg,
            &RollbackOptions {
                restore_shortcuts: false,
                launch_now: false,
            },
            |_, _| Ok(Vec::new()),
            |_, _| Ok(()),
        )
        .unwrap();
        assert!(res.ok);
        let live = read_json_strip_bom(&legacy.join("launcher-config.json")).unwrap();
        assert_eq!(live["customFlag"].as_str(), Some("user-live-edit"));
    }

    #[test]
    fn inspect_legacy_compat_requires_both_exes_and_rejects_v3_meta() {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path().join("v3-base");
        fs::create_dir_all(&base).unwrap();
        let game = seed_game_dir(tmp.path());
        let mut cfg = Config::initial(&base);
        cfg.paths.game_dir = game;

        let compat = default_legacy_compat_dir(&base, &cfg);
        fs::create_dir_all(&compat).unwrap();

        // Only DukkanGamesPort.exe -> rejected.
        fs::write(compat.join(PORT_EXE_NAME), b"MZ-port").unwrap();
        assert!(!inspect_legacy_compat_v080(&base, &cfg).installed);

        // Only DukkanGamesEngine.exe -> rejected.
        fs::remove_file(compat.join(PORT_EXE_NAME)).unwrap();
        fs::write(compat.join(ENGINE_EXE_NAME), b"MZ-engine").unwrap();
        assert!(!inspect_legacy_compat_v080(&base, &cfg).installed);

        // Both exes present -> accepted.
        fs::write(compat.join(PORT_EXE_NAME), b"MZ-port").unwrap();
        assert!(inspect_legacy_compat_v080(&base, &cfg).installed);

        // v3 engine-meta.json with cache_dir = cache-v08 -> rejected.
        fs::write(
            compat.join(ENGINE_META_FILE),
            r#"{"version":"3.1.0","cache_dir":"cache-v08","sha256":"abcd"}"#,
        )
        .unwrap();
        assert!(!inspect_legacy_compat_v080(&base, &cfg).installed);
    }

    #[test]
    fn choose_active_saves_dir_picks_newest_in_sibling_compat_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path().join("v3-base");
        let game = seed_game_dir(tmp.path());
        let port = tmp.path().join("GTA 6").join("DukkanGames Port");
        let compat = tmp.path().join("GTA 6").join(LEGACY_COMPAT_DIR_NAME);

        let old_saves = base.join("data").join("7952987A").join("saves").join("slot1");
        let compat_saves = compat.join("data").join("7952987A").join("saves").join("slot1");
        fs::create_dir_all(&old_saves).unwrap();
        fs::create_dir_all(&compat_saves).unwrap();
        fs::write(old_saves.join("save.dat"), b"older-v3").unwrap();
        std::thread::sleep(std::time::Duration::from_millis(35));
        fs::write(compat_saves.join("save.dat"), b"newer-compat").unwrap();

        let mut cfg = Config::initial(&base);
        cfg.paths.game_dir = game;
        cfg.paths.data_dir = base.join("data");
        let chosen = choose_active_saves_dir(&base, &cfg, &port);
        assert_eq!(norm_key(&chosen), norm_key(&compat.join("data")));
    }

    #[test]
    fn prepare_classic_port_launch_respects_shortcut_marker_onboarding_and_cache_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path().join("v3-base");
        fs::create_dir_all(base.join("cache-v08")).unwrap();
        fs::create_dir_all(base.join("classic-backup")).unwrap();
        fs::write(base.join("cache-v08/keep.bin"), b"keep-v08").unwrap();
        fs::write(base.join("classic-backup/keep.txt"), b"keep-classic").unwrap();

        let game = seed_game_dir(tmp.path());
        let compat = tmp.path().join("GTA 6").join(LEGACY_COMPAT_DIR_NAME);
        seed_legacy_port(&compat);

        let mut cfg = Config::initial(&base);
        cfg.paths.game_dir = game.clone();
        cfg.paths.cache_dir = base.join("cache-v08");
        cfg.onboarding_completed = true;
        cfg.save(&base).unwrap();

        // restore_shortcuts = false, is_compat = false:
        // must NOT write gta-shortcut-ensured.v1 and must NOT force cacheDir = cache-v06.
        prepare_classic_port_launch(
            &base,
            &cfg,
            &compat,
            &compat.join(PORT_EXE_NAME),
            false,
            false,
            |_, _| Ok(vec!["Desktop\\Grand Theft Auto VI.lnk".to_owned()]),
        )
        .unwrap();
        assert!(!base.join(GTA_SHORTCUT_MARKER).exists());
        let cfg_non_compat = read_json_strip_bom(&compat.join("launcher-config.json")).unwrap();
        assert!(cfg_non_compat["paths"].get("cacheDir").is_none());

        // restore_shortcuts = true, is_compat = true:
        // MUST write gta-shortcut-ensured.v1, set cacheDir = <dest>\cache-v06,
        // preserve onboardingCompleted = true in v3 config, and leave protected files untouched.
        prepare_classic_port_launch(
            &base,
            &cfg,
            &compat,
            &compat.join(PORT_EXE_NAME),
            true,
            true,
            |_, _| Ok(vec!["Desktop\\Grand Theft Auto VI.lnk".to_owned()]),
        )
        .unwrap();
        assert!(base.join(GTA_SHORTCUT_MARKER).is_file());
        let cfg_compat = read_json_strip_bom(&compat.join("launcher-config.json")).unwrap();
        assert_eq!(
            norm_key(Path::new(cfg_compat["paths"]["cacheDir"].as_str().unwrap())),
            norm_key(&compat.join("cache-v06"))
        );

        let v3_cfg = read_json_strip_bom(&base.join("launcher-config.json")).unwrap();
        assert_eq!(v3_cfg["onboardingCompleted"].as_bool(), Some(true));
        assert_eq!(fs::read(game.join("bindings.ini")).unwrap(), b"[keys]\njump = Space\n");
        assert_eq!(fs::read(base.join("cache-v08/keep.bin")).unwrap(), b"keep-v08");
        assert_eq!(fs::read(base.join("classic-backup/keep.txt")).unwrap(), b"keep-classic");
    }

    #[test]
    fn classic_switch_options_partial_json_defaults_launch_now_true() {
        let opts: ClassicSwitchOptions =
            serde_json::from_str(r#"{"restoreShortcuts":true}"#).unwrap();
        assert!(opts.restore_shortcuts);
        assert!(opts.launch_now);
    }
}
