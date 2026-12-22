//! Pure-Rust Steam non-Steam shortcut (`shortcuts.vdf`) integration for DukkanGames Launcher.

use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail};
use serde::Serialize;
use tempfile::NamedTempFile;

pub const GTA_APP_NAME: &str = "Grand Theft Auto VI";
pub const STEAM_LAUNCH_OPTIONS: &str = "--quick-play --from-steam";

const STEAM_COVER_PNG: &[u8] = include_bytes!("../icons/steam-cover.png");
const STEAM_HERO_PNG: &[u8] = include_bytes!("../icons/steam-hero.png");

const VDF_TYPE_MAP: u8 = 0x00;
const VDF_TYPE_STR: u8 = 0x01;
const VDF_TYPE_U32: u8 = 0x02;
const VDF_TYPE_END: u8 = 0x08;

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SteamStatus {
    pub installed: bool,
    pub running: bool,
    pub added: bool,
    pub steam_path: Option<String>,
    pub user_count: usize,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SteamShortcutResult {
    pub ok: bool,
    pub added: bool,
    pub running: bool,
    pub restart_required: bool,
    pub users_updated: usize,
    pub backup_created: bool,
    pub message: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum VdfValue {
    Map(Vec<(String, VdfValue)>),
    Str(String),
    U32(u32),
}

fn crc32_ieee(bytes: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &b in bytes {
        crc ^= b as u32;
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

/// Computes Steam's non-Steam shortcut AppID (`CRC32(exe_quoted + app_name) | 0x8000_0000`).
pub fn compute_non_steam_appid(exe_quoted: &str, app_name: &str) -> u32 {
    let combined = format!("{exe_quoted}{app_name}");
    crc32_ieee(combined.as_bytes()) | 0x8000_0000
}

fn is_reparse_point(path: &Path) -> bool {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return false;
    };
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        if (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
            return true;
        }
    }
    meta.file_type().is_symlink()
}

#[cfg(windows)]
fn query_registry_value(key: &str, value_name: &str) -> Option<String> {
    use std::os::windows::process::CommandExt;
    use std::process::Command;

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let output = Command::new("reg.exe")
        .args(["query", key, "/v", value_name])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.len() <= value_name.len() {
            continue;
        }
        if !trimmed[..value_name.len()].eq_ignore_ascii_case(value_name) {
            continue;
        }
        // Format: <ValueName>    REG_SZ    <ValueData>
        let rest = trimmed[value_name.len()..].trim_start();
        if let Some(after_type) = rest.strip_prefix("REG_SZ").or_else(|| rest.strip_prefix("REG_EXPAND_SZ")) {
            let val = after_type.trim();
            if !val.is_empty() {
                return Some(val.to_owned());
            }
        }
    }
    None
}

/// Detects the installed Steam root directory from registry keys or standard fallback path.
pub fn detect_steam_path() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        if let Some(p) = query_registry_value(r"HKCU\Software\Valve\Steam", "SteamPath") {
            let path = PathBuf::from(p.replace('/', "\\"));
            if path.is_dir() && !is_reparse_point(&path) {
                return Some(path);
            }
        }
        if let Some(p) = query_registry_value(r"HKLM\SOFTWARE\WOW6432Node\Valve\Steam", "InstallPath") {
            let path = PathBuf::from(p.replace('/', "\\"));
            if path.is_dir() && !is_reparse_point(&path) {
                return Some(path);
            }
        }
        let fallback = PathBuf::from(r"C:\Program Files (x86)\Steam");
        if fallback.is_dir() && !is_reparse_point(&fallback) {
            return Some(fallback);
        }
    }
    None
}

/// Checks whether `steam.exe` is currently running.
pub fn is_steam_running() -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        use std::process::Command;

        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let Ok(output) = Command::new("tasklist.exe")
            .args(["/FI", "IMAGENAME eq steam.exe", "/NH"])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
        else {
            return false;
        };
        if !output.status.success() {
            return false;
        }
        let text = String::from_utf8_lossy(&output.stdout).to_ascii_lowercase();
        text.contains("steam.exe")
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// Enumerates numeric-only Steam user `config` directories under `<steam_path>/userdata/<id>/config`.
pub fn enumerate_user_config_dirs(steam_path: &Path) -> Vec<PathBuf> {
    let userdata = steam_path.join("userdata");
    if !userdata.is_dir() || is_reparse_point(&userdata) {
        return Vec::new();
    }
    let Ok(entries) = fs::read_dir(&userdata) else {
        return Vec::new();
    };
    let mut dirs = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if name_str.is_empty() || !name_str.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let user_dir = entry.path();
        if is_reparse_point(&user_dir) || !user_dir.is_dir() {
            continue;
        }
        let config_dir = user_dir.join("config");
        if is_reparse_point(&config_dir) {
            continue;
        }
        if config_dir.is_dir() {
            dirs.push(config_dir);
        }
    }
    dirs.sort();
    dirs
}

fn read_cstr(data: &[u8], pos: &mut usize) -> Result<String> {
    let start = *pos;
    let Some(rel_end) = data[start..].iter().position(|&b| b == 0) else {
        bail!("Unterminated string in binary VDF at offset {start}");
    };
    let slice = &data[start..start + rel_end];
    *pos = start + rel_end + 1;
    Ok(String::from_utf8_lossy(slice).into_owned())
}

fn parse_vdf_map(data: &[u8], pos: &mut usize) -> Result<Vec<(String, VdfValue)>> {
    let mut entries = Vec::new();
    while *pos < data.len() {
        let tag = data[*pos];
        *pos += 1;
        if tag == VDF_TYPE_END {
            return Ok(entries);
        }
        let key = read_cstr(data, pos)?;
        let val = match tag {
            VDF_TYPE_MAP => VdfValue::Map(parse_vdf_map(data, pos)?),
            VDF_TYPE_STR => VdfValue::Str(read_cstr(data, pos)?),
            VDF_TYPE_U32 => {
                if *pos + 4 > data.len() {
                    bail!("Truncated u32 in binary VDF for key '{key}'");
                }
                let mut buf = [0u8; 4];
                buf.copy_from_slice(&data[*pos..*pos + 4]);
                *pos += 4;
                VdfValue::U32(u32::from_le_bytes(buf))
            }
            other => bail!("Unsupported binary VDF value type 0x{other:02x} for key '{key}'"),
        };
        entries.push((key, val));
    }
    bail!("Unexpected EOF before end-of-map marker in binary VDF")
}

fn parse_shortcuts_vdf(data: &[u8]) -> Result<Vec<(String, VdfValue)>> {
    if data.is_empty() {
        return Ok(Vec::new());
    }
    let mut pos = 0usize;
    let root = parse_vdf_map(data, &mut pos)?;
    for (k, v) in root {
        if k.eq_ignore_ascii_case("shortcuts")
            && let VdfValue::Map(items) = v
        {
            return Ok(items);
        }
    }
    Ok(Vec::new())
}

fn write_cstr(out: &mut Vec<u8>, s: &str) {
    for &b in s.as_bytes() {
        if b != 0 {
            out.push(b);
        }
    }
    out.push(0);
}

fn write_vdf_map(out: &mut Vec<u8>, entries: &[(String, VdfValue)]) {
    for (key, value) in entries {
        match value {
            VdfValue::Map(children) => {
                out.push(VDF_TYPE_MAP);
                write_cstr(out, key);
                write_vdf_map(out, children);
            }
            VdfValue::Str(s) => {
                out.push(VDF_TYPE_STR);
                write_cstr(out, key);
                write_cstr(out, s);
            }
            VdfValue::U32(n) => {
                out.push(VDF_TYPE_U32);
                write_cstr(out, key);
                out.extend_from_slice(&n.to_le_bytes());
            }
        }
    }
    out.push(VDF_TYPE_END);
}

fn serialize_shortcuts_vdf(shortcuts: &[(String, VdfValue)]) -> Vec<u8> {
    let root = vec![("shortcuts".to_owned(), VdfValue::Map(shortcuts.to_vec()))];
    let mut out = Vec::with_capacity(256 + shortcuts.len() * 256);
    write_vdf_map(&mut out, &root);
    out
}

fn get_map_str<'a>(entries: &'a [(String, VdfValue)], key: &str) -> Option<&'a str> {
    entries.iter().find_map(|(k, v)| {
        if k.eq_ignore_ascii_case(key)
            && let VdfValue::Str(s) = v
        {
            return Some(s.as_str());
        }
        None
    })
}

fn exe_file_name_lower(raw_exe: &str) -> String {
    let unquoted = raw_exe.trim().trim_matches('"');
    let name = unquoted
        .rsplit(['\\', '/'])
        .next()
        .unwrap_or(unquoted);
    name.to_ascii_lowercase()
}

fn is_our_shortcut(entries: &[(String, VdfValue)]) -> bool {
    let exe_name = exe_file_name_lower(get_map_str(entries, "Exe").unwrap_or(""));
    let is_our_exe = matches!(
        exe_name.as_str(),
        "dukkangameslauncher.exe" | "dukkangamesport.exe"
    );
    if !is_our_exe {
        return false;
    }
    let app_name = get_map_str(entries, "AppName").unwrap_or("");
    let launch_opts = get_map_str(entries, "LaunchOptions")
        .unwrap_or("")
        .to_ascii_lowercase();
    app_name.eq_ignore_ascii_case(GTA_APP_NAME)
        || launch_opts.contains(&STEAM_LAUNCH_OPTIONS.to_ascii_lowercase())
        || launch_opts.contains("--quick-play")
        || launch_opts.contains("--from-steam")
}

fn clean_grid_artwork(config_dir: &Path, appid: u32) {
    let grid_dir = config_dir.join("grid");
    if !grid_dir.is_dir() || is_reparse_point(&grid_dir) {
        return;
    }
    let prefix = appid.to_string();
    let Ok(entries) = fs::read_dir(&grid_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if is_reparse_point(&path) {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if let Some(rest) = name.strip_prefix(&prefix) {
            if rest.chars().next().is_some_and(|c| !c.is_ascii_digit()) {
                let _ = fs::remove_file(&path);
            }
        }
    }
}

fn build_gta_shortcut_map(launcher_exe: &Path, icon_path: &Path) -> (u32, VdfValue) {
    let exe_str = launcher_exe.to_string_lossy();
    let exe_quoted = format!("\"{exe_str}\"");
    let start_dir_str = launcher_exe
        .parent()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    let start_dir_quoted = format!("\"{start_dir_str}\"");
    let icon_str = icon_path.to_string_lossy().into_owned();
    let appid = compute_non_steam_appid(&exe_quoted, GTA_APP_NAME);

    let fields = vec![
        ("appid".to_owned(), VdfValue::U32(appid)),
        ("AppName".to_owned(), VdfValue::Str(GTA_APP_NAME.to_owned())),
        ("Exe".to_owned(), VdfValue::Str(exe_quoted)),
        ("StartDir".to_owned(), VdfValue::Str(start_dir_quoted)),
        ("icon".to_owned(), VdfValue::Str(icon_str)),
        ("ShortcutPath".to_owned(), VdfValue::Str(String::new())),
        ("LaunchOptions".to_owned(), VdfValue::Str(STEAM_LAUNCH_OPTIONS.to_owned())),
        ("IsHidden".to_owned(), VdfValue::U32(0)),
        ("AllowDesktopConfig".to_owned(), VdfValue::U32(1)),
        ("AllowOverlay".to_owned(), VdfValue::U32(1)),
        ("OpenVR".to_owned(), VdfValue::U32(0)),
        ("Devkit".to_owned(), VdfValue::U32(0)),
        ("DevkitGameID".to_owned(), VdfValue::Str(String::new())),
        ("DevkitOverrideAppID".to_owned(), VdfValue::U32(0)),
        ("LastPlayTime".to_owned(), VdfValue::U32(0)),
        ("FlatpakAppID".to_owned(), VdfValue::Str(String::new())),
        ("tags".to_owned(), VdfValue::Map(Vec::new())),
    ];
    (appid, VdfValue::Map(fields))
}

fn atomic_write_file(path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = path.parent().context("Target path has no parent directory")?;
    fs::create_dir_all(parent)?;
    let mut tmp = NamedTempFile::new_in(parent)
        .with_context(|| format!("Creating temp file in {}", parent.display()))?;
    tmp.write_all(bytes)?;
    tmp.flush()?;
    tmp.as_file().sync_all()?;
    tmp.persist(path)
        .map_err(|e| anyhow::anyhow!("Persisting {}: {}", path.display(), e.error))?;
    Ok(())
}

fn write_grid_artwork(config_dir: &Path, appid: u32) -> Result<()> {
    let grid_dir = config_dir.join("grid");
    if is_reparse_point(&grid_dir) {
        bail!("Refusing to write artwork through reparse point: {}", grid_dir.display());
    }
    fs::create_dir_all(&grid_dir)?;
    atomic_write_file(&grid_dir.join(format!("{appid}p.png")), STEAM_COVER_PNG)?;
    atomic_write_file(&grid_dir.join(format!("{appid}_hero.png")), STEAM_HERO_PNG)?;
    Ok(())
}

fn load_existing_shortcuts(shortcuts_path: &Path) -> Result<Vec<(String, VdfValue)>> {
    if !shortcuts_path.is_file() {
        return Ok(Vec::new());
    }
    let bytes = fs::read(shortcuts_path)
        .with_context(|| format!("Reading {}", shortcuts_path.display()))?;
    parse_shortcuts_vdf(&bytes)
        .with_context(|| format!("Parsing {}", shortcuts_path.display()))
}

fn backup_shortcuts_file(shortcuts_path: &Path) -> Result<bool> {
    if !shortcuts_path.is_file() || is_reparse_point(shortcuts_path) {
        return Ok(false);
    }
    let bak_path = shortcuts_path.with_file_name("shortcuts.vdf.dukkan.bak");
    if bak_path.exists() {
        // Preserve the original user backup rather than overwriting it on repeated runs.
        return Ok(false);
    }
    fs::copy(shortcuts_path, &bak_path)
        .with_context(|| format!("Backing up {} to {}", shortcuts_path.display(), bak_path.display()))?;
    Ok(true)
}

/// Inserts or updates the GTA VI shortcut in `<config_dir>/shortcuts.vdf` and writes grid art.
/// Returns `Ok(true)` if an existing `shortcuts.vdf` backup was created.
pub fn upsert_shortcut_in_dir(
    config_dir: &Path,
    launcher_exe: &Path,
    icon_path: &Path,
) -> Result<bool> {
    if is_reparse_point(config_dir) {
        bail!("Refusing to modify Steam config through reparse point: {}", config_dir.display());
    }
    fs::create_dir_all(config_dir)?;
    let shortcuts_path = config_dir.join("shortcuts.vdf");
    let backup_created = backup_shortcuts_file(&shortcuts_path)?;
    let mut shortcuts = load_existing_shortcuts(&shortcuts_path)?;
    let (appid, new_entry) = build_gta_shortcut_map(launcher_exe, icon_path);

    let mut replaced = false;
    let mut old_appids = Vec::new();
    for (_, val) in &mut shortcuts {
        if let VdfValue::Map(fields) = val
            && is_our_shortcut(fields)
        {
            if let Some(old_id) = fields.iter().find_map(|(k, v)| match v {
                VdfValue::U32(n) if k.eq_ignore_ascii_case("appid") => Some(*n),
                _ => None,
            }) {
                if old_id != appid {
                    old_appids.push(old_id);
                }
            }
            *val = new_entry.clone();
            replaced = true;
            break;
        }
    }
    if !replaced {
        let next_idx = shortcuts.len().to_string();
        shortcuts.push((next_idx, new_entry));
    }

    let bytes = serialize_shortcuts_vdf(&shortcuts);
    atomic_write_file(&shortcuts_path, &bytes)?;
    for old_id in old_appids {
        clean_grid_artwork(config_dir, old_id);
    }
    write_grid_artwork(config_dir, appid)?;
    Ok(backup_created)
}

/// Removes only our GTA VI shortcut from `<config_dir>/shortcuts.vdf` and re-indexes remaining entries.
/// Returns `Ok(true)` if an existing `shortcuts.vdf` backup was created.
pub fn remove_shortcut_in_dir(config_dir: &Path) -> Result<bool> {
    if is_reparse_point(config_dir) {
        bail!("Refusing to modify Steam config through reparse point: {}", config_dir.display());
    }
    let shortcuts_path = config_dir.join("shortcuts.vdf");
    if !shortcuts_path.is_file() {
        return Ok(false);
    }
    let backup_created = backup_shortcuts_file(&shortcuts_path)?;
    let shortcuts = load_existing_shortcuts(&shortcuts_path)?;
    let mut kept = Vec::with_capacity(shortcuts.len());
    let mut removed_appids = Vec::new();
    for (_, val) in shortcuts {
        if let VdfValue::Map(fields) = &val
            && is_our_shortcut(fields)
        {
            if let Some(old_id) = fields.iter().find_map(|(k, v)| match v {
                VdfValue::U32(n) if k.eq_ignore_ascii_case("appid") => Some(*n),
                _ => None,
            }) {
                removed_appids.push(old_id);
            }
            continue;
        }
        let idx = kept.len().to_string();
        kept.push((idx, val));
    }
    let bytes = serialize_shortcuts_vdf(&kept);
    atomic_write_file(&shortcuts_path, &bytes)?;
    for old_id in removed_appids {
        clean_grid_artwork(config_dir, old_id);
    }
    Ok(backup_created)
}

/// Migrates any legacy `DukkanGamesPort.exe` shortcut in `<config_dir>/shortcuts.vdf` to `launcher_exe`.
/// Returns `Ok(true)` when a legacy entry was found and migrated; otherwise leaves files untouched.
pub fn migrate_legacy_port_shortcuts_in_dir(
    config_dir: &Path,
    launcher_exe: &Path,
    icon_path: &Path,
) -> Result<bool> {
    if is_reparse_point(config_dir) {
        bail!("Refusing to modify Steam config through reparse point: {}", config_dir.display());
    }
    let shortcuts_path = config_dir.join("shortcuts.vdf");
    if !shortcuts_path.is_file() {
        return Ok(false);
    }
    let shortcuts = load_existing_shortcuts(&shortcuts_path)?;
    let has_legacy = shortcuts.iter().any(|(_, val)| {
        if let VdfValue::Map(fields) = val {
            exe_file_name_lower(get_map_str(fields, "Exe").unwrap_or("")) == "dukkangamesport.exe"
                && is_our_shortcut(fields)
        } else {
            false
        }
    });
    if !has_legacy {
        return Ok(false);
    }
    let _ = backup_shortcuts_file(&shortcuts_path)?;
    let (new_appid, new_entry) = build_gta_shortcut_map(launcher_exe, icon_path);
    let mut old_appids = Vec::new();
    let mut kept = Vec::with_capacity(shortcuts.len());
    let mut inserted = false;
    for (_, val) in shortcuts {
        if let VdfValue::Map(fields) = &val
            && is_our_shortcut(fields)
        {
            if let Some(old_id) = fields.iter().find_map(|(k, v)| match v {
                VdfValue::U32(n) if k.eq_ignore_ascii_case("appid") => Some(*n),
                _ => None,
            }) {
                if old_id != new_appid {
                    old_appids.push(old_id);
                }
            }
            if !inserted {
                let idx = kept.len().to_string();
                kept.push((idx, new_entry.clone()));
                inserted = true;
            }
            continue;
        }
        let idx = kept.len().to_string();
        kept.push((idx, val));
    }
    if !inserted {
        let idx = kept.len().to_string();
        kept.push((idx, new_entry));
    }
    let bytes = serialize_shortcuts_vdf(&kept);
    atomic_write_file(&shortcuts_path, &bytes)?;
    for old_id in old_appids {
        clean_grid_artwork(config_dir, old_id);
    }
    write_grid_artwork(config_dir, new_appid)?;
    Ok(true)
}

pub fn migrate_legacy_port_shortcuts(launcher_exe: &Path, icon_path: &Path) -> Result<usize> {
    let Some(steam_path) = detect_steam_path() else {
        return Ok(0);
    };
    let mut migrated = 0usize;
    for dir in enumerate_user_config_dirs(&steam_path) {
        if migrate_legacy_port_shortcuts_in_dir(&dir, launcher_exe, icon_path)? {
            migrated += 1;
        }
    }
    Ok(migrated)
}

fn dir_has_our_shortcut(config_dir: &Path) -> bool {
    let shortcuts_path = config_dir.join("shortcuts.vdf");
    let Ok(shortcuts) = load_existing_shortcuts(&shortcuts_path) else {
        return false;
    };
    shortcuts.iter().any(|(_, val)| match val {
        VdfValue::Map(fields) => is_our_shortcut(fields),
        _ => false,
    })
}

/// Reports Steam installation, running state, user count, and whether GTA VI shortcut is already present.
pub fn status(_launcher_exe: &Path) -> SteamStatus {
    let steam_path = detect_steam_path();
    let running = is_steam_running();
    let Some(path) = steam_path else {
        return SteamStatus {
            installed: false,
            running,
            added: false,
            steam_path: None,
            user_count: 0,
        };
    };
    let config_dirs = enumerate_user_config_dirs(&path);
    let added = config_dirs.iter().any(|d| dir_has_our_shortcut(d));
    SteamStatus {
        installed: true,
        running,
        added,
        steam_path: Some(path.to_string_lossy().into_owned()),
        user_count: config_dirs.len(),
    }
}

/// Adds or removes the GTA VI non-Steam shortcut for all detected Steam user profiles.
pub fn set_shortcut(
    launcher_exe: &Path,
    icon_path: &Path,
    enabled: bool,
) -> Result<SteamShortcutResult> {
    let running = is_steam_running();
    let Some(steam_path) = detect_steam_path() else {
        return Ok(SteamShortcutResult {
            ok: false,
            added: false,
            running,
            restart_required: false,
            users_updated: 0,
            backup_created: false,
            message: "Steam installation was not found on this PC.".to_owned(),
        });
    };
    let config_dirs = enumerate_user_config_dirs(&steam_path);
    if config_dirs.is_empty() {
        return Ok(SteamShortcutResult {
            ok: false,
            added: false,
            running,
            restart_required: false,
            users_updated: 0,
            backup_created: false,
            message: "No Steam user profile folder was found. Sign into Steam once and try again.".to_owned(),
        });
    }

    let mut users_updated = 0usize;
    let mut backup_created = false;
    for dir in &config_dirs {
        let bak = if enabled {
            upsert_shortcut_in_dir(dir, launcher_exe, icon_path)?
        } else {
            remove_shortcut_in_dir(dir)?
        };
        if bak {
            backup_created = true;
        }
        users_updated += 1;
    }

    let message = if enabled {
        if running {
            "Shortcut added! Restart Steam to see Grand Theft Auto VI in your Library.".to_owned()
        } else {
            "Shortcut added to your Steam Library with custom artwork.".to_owned()
        }
    } else if running {
        "Shortcut removed. Restart Steam to refresh your Library.".to_owned()
    } else {
        "Shortcut removed from your Steam Library.".to_owned()
    };

    Ok(SteamShortcutResult {
        ok: true,
        added: enabled,
        running,
        restart_required: running,
        users_updated,
        backup_created,
        message,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_other_game() -> VdfValue {
        VdfValue::Map(vec![
            ("appid".to_owned(), VdfValue::U32(0xDEAD_BEEF)),
            ("AppName".to_owned(), VdfValue::Str("My Indie Game".to_owned())),
            ("Exe".to_owned(), VdfValue::Str(r#""C:\Games\Indie\game.exe""#.to_owned())),
            ("StartDir".to_owned(), VdfValue::Str(r#""C:\Games\Indie""#.to_owned())),
            ("LaunchOptions".to_owned(), VdfValue::Str("-windowed".to_owned())),
            ("CustomUnknownKey".to_owned(), VdfValue::Str("keep-me".to_owned())),
            (
                "tags".to_owned(),
                VdfValue::Map(vec![("0".to_owned(), VdfValue::Str("Favorites".to_owned()))]),
            ),
        ])
    }

    #[test]
    fn appid_is_deterministic_and_sets_high_bit() {
        let exe_q = r#""C:\DukkanGames\DukkanGamesLauncher.exe""#;
        let a = compute_non_steam_appid(exe_q, GTA_APP_NAME);
        let b = compute_non_steam_appid(exe_q, GTA_APP_NAME);
        assert_eq!(a, b);
        assert_ne!(a & 0x8000_0000, 0);
        // Standard IEEE CRC32 check vector: "123456789" -> 0xCBF43926
        assert_eq!(crc32_ieee(b"123456789"), 0xCBF4_3926);
    }

    #[test]
    fn creates_shortcuts_vdf_from_missing_and_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let exe = Path::new(r"C:\DukkanGames\DukkanGamesLauncher.exe");
        let icon = Path::new(r"C:\DukkanGames\game-icon.ico");

        let backup = upsert_shortcut_in_dir(dir.path(), exe, icon).unwrap();
        assert!(!backup);
        assert!(dir.path().join("shortcuts.vdf").is_file());

        let expected_appid = compute_non_steam_appid(&format!("\"{}\"", exe.display()), GTA_APP_NAME);
        assert!(dir.path().join("grid").join(format!("{expected_appid}p.png")).is_file());
        assert!(dir.path().join("grid").join(format!("{expected_appid}_hero.png")).is_file());

        let parsed = load_existing_shortcuts(&dir.path().join("shortcuts.vdf")).unwrap();
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].0, "0");
        let VdfValue::Map(fields) = &parsed[0].1 else {
            panic!("expected map");
        };
        assert_eq!(get_map_str(fields, "AppName"), Some(GTA_APP_NAME));
        assert_eq!(get_map_str(fields, "LaunchOptions"), Some(STEAM_LAUNCH_OPTIONS));
    }

    #[test]
    fn preserves_existing_game_and_creates_backup_and_is_idempotent() {
        let dir = tempfile::tempdir().unwrap();
        let other = make_other_game();
        let initial_bytes = serialize_shortcuts_vdf(&[("0".to_owned(), other.clone())]);
        fs::write(dir.path().join("shortcuts.vdf"), &initial_bytes).unwrap();

        let exe = Path::new(r"C:\DukkanGames\DukkanGamesLauncher.exe");
        let icon = Path::new(r"C:\DukkanGames\game-icon.ico");

        let backup1 = upsert_shortcut_in_dir(dir.path(), exe, icon).unwrap();
        assert!(backup1);
        assert_eq!(fs::read(dir.path().join("shortcuts.vdf.dukkan.bak")).unwrap(), initial_bytes);

        let after_first = load_existing_shortcuts(&dir.path().join("shortcuts.vdf")).unwrap();
        assert_eq!(after_first.len(), 2);
        assert_eq!(after_first[0], ("0".to_owned(), other.clone()));

        // Double-add must be idempotent (no duplicate) and preserve the original backup.
        let backup2 = upsert_shortcut_in_dir(dir.path(), exe, icon).unwrap();
        assert!(!backup2);
        assert_eq!(fs::read(dir.path().join("shortcuts.vdf.dukkan.bak")).unwrap(), initial_bytes);
        let after_second = load_existing_shortcuts(&dir.path().join("shortcuts.vdf")).unwrap();
        assert_eq!(after_second.len(), 2);
        assert_eq!(after_second[0], ("0".to_owned(), other));
    }

    #[test]
    fn remove_deletes_only_gta_and_reindexes_remaining() {
        let dir = tempfile::tempdir().unwrap();
        let exe = Path::new(r"C:\DukkanGames\DukkanGamesLauncher.exe");
        let icon = Path::new(r"C:\DukkanGames\game-icon.ico");
        let (_, gta) = build_gta_shortcut_map(exe, icon);
        let other = make_other_game();
        let initial = serialize_shortcuts_vdf(&[
            ("0".to_owned(), gta),
            ("1".to_owned(), other.clone()),
        ]);
        fs::write(dir.path().join("shortcuts.vdf"), &initial).unwrap();

        let backup = remove_shortcut_in_dir(dir.path()).unwrap();
        assert!(backup);
        let remaining = load_existing_shortcuts(&dir.path().join("shortcuts.vdf")).unwrap();
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].0, "0");
        assert_eq!(remaining[0].1, other);
    }

    #[test]
    fn enumerate_user_config_dirs_filters_numeric_only() {
        let dir = tempfile::tempdir().unwrap();
        let valid = dir.path().join("userdata").join("12345678").join("config");
        let invalid = dir.path().join("userdata").join("anonymous").join("config");
        fs::create_dir_all(&valid).unwrap();
        fs::create_dir_all(&invalid).unwrap();
        let found = enumerate_user_config_dirs(dir.path());
        assert_eq!(found, vec![valid]);
    }
}
