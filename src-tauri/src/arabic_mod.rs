use std::{
    fs,
    io::{Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::{LazyLock, Mutex},
    time::{Duration, Instant},
};

static INSTALL_MUTEX: LazyLock<Mutex<()>> = LazyLock::new(|| Mutex::new(()));

/// Returns `true` while an Arabic mod install or repair operation holds the lock.
pub fn is_busy() -> bool {
    INSTALL_MUTEX.try_lock().is_err()
}

use anyhow::{Context, Result, ensure};
use reqwest::blocking::Client;
use serde::Serialize;
use sha2::{Digest, Sha256};
use tauri::{AppHandle, Emitter};
use tempfile::NamedTempFile;
use zip::ZipArchive;

use crate::settings;

pub const ARCHIVE_CDN_URL: &str =
    "https://cdn.dukkangames.com/mods/GTA6-Arabic-v0.8.zip";
pub const ARCHIVE_GITHUB_URL: &str =
    "https://github.com/Tetn5/GTA6-Arabic/releases/download/v0.8/GTA6-Arabic-v0.8.zip";
#[allow(dead_code)]
pub const ARCHIVE_URL: &str = ARCHIVE_CDN_URL;
pub const ARCHIVE_SHA256: &str =
    "bdea2a9a2c2792ed7522e6519132589c8e8c04c6ba8347860b2092fed06645b9";
const MAX_DOWNLOAD: u64 = 128 * 1024 * 1024;
const MAX_MEMBER: u64 = 96 * 1024 * 1024;

pub const MODE_OFF: &str = "off";
pub const MODE_SUBTITLES: &str = "subtitles";
pub const MODE_FULL: &str = "full";

pub const DEFAULT_FONT: &str = "ibm_plex";
pub const SUPPORTED_FONTS: &[&str] = &["ibm_plex", "thmanyah_sans", "thmanyah_serif", "tahoma"];

struct ModFileSpec {
    in_archive: &'static str,
    rel_dest: &'static str,
    bytes: u64,
    sha256: &'static str,
}

const MOD_FILES: &[ModFileSpec] = &[
    ModFileSpec {
        in_archive: "mods/gta6_arabic_fr.dll",
        rel_dest: "arabic_data/gta6_arabic.dll.bin",
        bytes: 183_808,
        sha256: "8696bb8869827b5781dc2e3aa6abd26ddfecb843ac5fe8ac9389d42b07d7f338",
    },
    ModFileSpec {
        in_archive: "mods/arabic_data/ar_strings_packed.bin",
        rel_dest: "arabic_data/ar_strings_packed.bin",
        bytes: 55_636_148,
        sha256: "b0c2dacedadf910fe2ae9e23b9b4c332d24d6d3cdb2ddc74aaa98cf4358d62a8",
    },
    ModFileSpec {
        in_archive: "mods/arabic_data/ar_subtitles_only.bin",
        rel_dest: "arabic_data/ar_subtitles_only.bin",
        bytes: 24_697_249,
        sha256: "3b4050dccf30d5c8835c094489b528bad00890aa5c43b195feee809ba63ecce2",
    },
    ModFileSpec {
        in_archive: "mods/arabic_data/fonts/ar_font_ibm_plex.bin",
        rel_dest: "arabic_data/fonts/ar_font_ibm_plex.bin",
        bytes: 926_819,
        sha256: "379b07b93e0c4aaa1a8d47758c1beb9cfec40e049f46514f53f7710ebff1116a",
    },
    ModFileSpec {
        in_archive: "mods/arabic_data/fonts/ar_font_tahoma.bin",
        rel_dest: "arabic_data/fonts/ar_font_tahoma.bin",
        bytes: 926_819,
        sha256: "a6a39a6a3562b376766e7c7a856c55ae8d889a77a29bff923ded757b642ee433",
    },
    ModFileSpec {
        in_archive: "mods/arabic_data/fonts/ar_font_thmanyah_sans.bin",
        rel_dest: "arabic_data/fonts/ar_font_thmanyah_sans.bin",
        bytes: 926_819,
        sha256: "04092d4fd769c5978a8f44ddf5a322ef2cae3637d73f25d9b9963f53dfb3b6b1",
    },
    ModFileSpec {
        in_archive: "mods/arabic_data/fonts/ar_font_thmanyah_serif.bin",
        rel_dest: "arabic_data/fonts/ar_font_thmanyah_serif.bin",
        bytes: 926_819,
        sha256: "55389a562a1333f0386e6a6fda9ad76dc637c7e96c901ab43214987a240dcf62",
    },
];

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ArabicModStatus {
    pub installed: bool,
    pub active_mode: String,
    pub active_font: String,
    pub missing_count: usize,
    pub mods_dir: Option<PathBuf>,
    #[serde(default)]
    pub repaired: bool,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct ArabicProgress<'a> {
    stage: &'a str,
    message: &'a str,
    bytes: u64,
    total: Option<u64>,
}

pub fn normalize_mode(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        MODE_SUBTITLES | "subs" => MODE_SUBTITLES.to_owned(),
        MODE_FULL | "fr" | "ar" | "arabic" => MODE_FULL.to_owned(),
        _ => MODE_OFF.to_owned(),
    }
}

pub fn normalize_font(raw: &str) -> String {
    let clean = raw.trim().to_ascii_lowercase();
    if SUPPORTED_FONTS.contains(&clean.as_str()) {
        clean
    } else {
        DEFAULT_FONT.to_owned()
    }
}

fn emit_progress(
    app: &AppHandle,
    stage: &str,
    message: &str,
    bytes: u64,
    total: Option<u64>,
) {
    let _ = app.emit(
        "arabic-progress",
        ArabicProgress {
            stage,
            message,
            bytes,
            total,
        },
    );
}

fn hash_stream(source: impl Read, limit: u64) -> Result<String> {
    let mut hasher = Sha256::new();
    let mut limited = source.take(limit + 1);
    let copied = std::io::copy(&mut limited, &mut hasher)?;
    ensure!(copied <= limit, "File exceeds safety size limit");
    Ok(format!("{:x}", hasher.finalize()))
}

fn verify_hash(actual: &str, expected: &str, label: &str) -> Result<()> {
    ensure!(
        actual.eq_ignore_ascii_case(expected),
        "SHA-256 verification failed for {label}"
    );
    Ok(())
}

/// Resolves the active mods directory with priority:
/// `custom_mods_dir` > `LARP_MODS_DIR` > `<engine_root>/mods`,
/// ignoring stale legacy `DukkanGames Port\mods` / `mods-vault` paths when `engine_root` is set.
pub fn resolve_mods_dir(
    engine_root: Option<&Path>,
    custom_mods_dir: Option<&Path>,
) -> Option<PathBuf> {
    let is_legacy_for_engine = |candidate: &Path| {
        engine_root
            .filter(|p| !p.as_os_str().is_empty())
            .is_some_and(|root| crate::mods::is_legacy_port_mods_or_vault_path(candidate, root))
    };
    if let Some(dir) = custom_mods_dir
        .filter(|p| !p.as_os_str().is_empty())
        .filter(|p| !is_legacy_for_engine(p))
    {
        return Some(dir.to_path_buf());
    }
    if let Ok(env_dir) = std::env::var("LARP_MODS_DIR") {
        let trimmed = env_dir.trim();
        if !trimmed.is_empty() {
            let p = PathBuf::from(trimmed);
            if !is_legacy_for_engine(&p) {
                return Some(p);
            }
        }
    }
    engine_root
        .filter(|p| !p.as_os_str().is_empty())
        .map(|root| root.join("mods"))
}

/// Returns `true` if `path` is a regular file whose SHA-256 matches `expected_hex`.
pub fn file_matches_sha256(path: &Path, expected_hex: &str) -> bool {
    let Ok(file) = fs::File::open(path) else {
        return false;
    };
    let Ok(meta) = file.metadata() else {
        return false;
    };
    if !meta.is_file() || meta.len() > MAX_MEMBER {
        return false;
    }
    hash_stream(file, MAX_MEMBER)
        .map(|actual| actual.eq_ignore_ascii_case(expected_hex))
        .unwrap_or(false)
}

fn atomic_copy_verified(src: &Path, dest: &Path, expected_sha256: &str) -> Result<()> {
    let parent = dest
        .parent()
        .ok_or_else(|| anyhow::anyhow!("Destination has no parent directory: {}", dest.display()))?;
    fs::create_dir_all(parent)?;
    let mut reader = fs::File::open(src)
        .with_context(|| format!("Opening verified source {}", src.display()))?;
    let mut tmp = NamedTempFile::new_in(parent)?;
    let copied = std::io::copy(
        &mut std::io::Read::by_ref(&mut reader).take(MAX_MEMBER + 1),
        &mut tmp,
    )?;
    ensure!(
        copied <= MAX_MEMBER,
        "Source {} exceeds allowed size limit",
        src.display()
    );
    tmp.seek(SeekFrom::Start(0))?;
    verify_hash(
        &hash_stream(&mut tmp, MAX_MEMBER)?,
        expected_sha256,
        &dest.display().to_string(),
    )?;
    tmp.as_file().sync_all()?;
    tmp.persist(dest)
        .with_context(|| format!("Installing {}", dest.display()))?;
    Ok(())
}

fn verify_or_repair_active_dll_with_expected_sha(
    mods_dir: &Path,
    expected_sha256: &str,
) -> Result<bool> {
    let backup = mods_dir.join(MOD_FILES[0].rel_dest);
    let fr_dll = mods_dir.join("gta6_arabic_fr.dll");
    let subs_dll = mods_dir.join("gta6_arabic_subs.dll");

    let active_dll = if fr_dll.is_file() {
        Some(fr_dll)
    } else if subs_dll.is_file() {
        Some(subs_dll)
    } else {
        None
    };

    if let Some(dll) = &active_dll {
        if file_matches_sha256(dll, expected_sha256) {
            return Ok(false);
        }
        ensure!(
            file_matches_sha256(&backup, expected_sha256),
            "Cannot repair {}: backup {} is missing or failed SHA-256 verification",
            dll.display(),
            backup.display()
        );
        atomic_copy_verified(&backup, dll, expected_sha256)?;
        return Ok(true);
    }

    Ok(false)
}

/// Checks any active Arabic DLL in `mods_dir` against `MOD_FILES[0].sha256` and repairs it
/// atomically from `arabic_data/gta6_arabic.dll.bin` if corrupted.
/// Returns `Ok(true)` if a repair was performed.
pub fn verify_or_repair_active_dll(mods_dir: &Path) -> Result<bool> {
    verify_or_repair_active_dll_with_expected_sha(mods_dir, MOD_FILES[0].sha256)
}

fn read_ini_values(path: &Path) -> (Option<bool>, Option<String>, Option<bool>) {
    let Ok(raw) = fs::read_to_string(path) else {
        return (None, None, None);
    };
    let mut enabled = None;
    let mut font = None;
    let mut subs_only = None;
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty()
            || trimmed.starts_with('#')
            || trimmed.starts_with(';')
            || trimmed.starts_with('[')
        {
            continue;
        }
        let Some((k, v)) = trimmed.split_once('=') else {
            continue;
        };
        let key = k.trim().to_ascii_lowercase();
        let val = v.split(['#', ';']).next().unwrap_or("").trim();
        match key.as_str() {
            "enabled" => {
                enabled = Some(!matches!(
                    val.to_ascii_lowercase().as_str(),
                    "0" | "false" | "off" | "no"
                ));
            }
            "subtitles_only" => {
                subs_only = Some(matches!(
                    val.to_ascii_lowercase().as_str(),
                    "1" | "true" | "on" | "yes"
                ));
            }
            "font" => {
                font = Some(normalize_font(val));
            }
            _ => {}
        }
    }
    (enabled, font, subs_only)
}

fn write_mod_ini(path: &Path, subtitles_only: bool, font: &str) -> Result<()> {
    let normalized_font = normalize_font(font);
    let content = format!(
        "# Managed automatically by DukkanGames Port (Tetn5/GTA6-Arabic v0.8)\r\n\
         [arabic]\r\n\
         enabled = true\r\n\
         target_language = all\r\n\
         subtitles_only = {subtitles_only}\r\n\
         font = {normalized_font}\r\n"
    );
    settings::atomic_write(path, content.as_bytes())
}

fn fast_pack_present(mods_dir: &Path) -> (bool, usize) {
    let mut missing = 0usize;
    for spec in MOD_FILES {
        let candidate = mods_dir.join(spec.rel_dest);
        let ok = fs::metadata(&candidate)
            .map(|meta| meta.is_file() && meta.len() == spec.bytes)
            .unwrap_or(false);
        if !ok {
            missing += 1;
        }
    }
    (missing == 0, missing)
}

fn inspect_in_dir_with_expected_sha(
    mods_dir: Option<&Path>,
    fallback_font: &str,
    expected_dll_sha256: &str,
) -> ArabicModStatus {
    let Some(mods_dir) = mods_dir.filter(|p| !p.as_os_str().is_empty()) else {
        return ArabicModStatus {
            installed: false,
            active_mode: MODE_OFF.to_owned(),
            active_font: normalize_font(fallback_font),
            missing_count: MOD_FILES.len(),
            mods_dir: None,
            repaired: false,
        };
    };
    let (installed, missing_count) = fast_pack_present(mods_dir);
    let fr_dll = mods_dir.join("gta6_arabic_fr.dll");
    let subs_dll = mods_dir.join("gta6_arabic_subs.dll");

    let mut active_mode = MODE_OFF.to_owned();
    let mut active_font = normalize_font(fallback_font);

    if installed && fr_dll.is_file() && file_matches_sha256(&fr_dll, expected_dll_sha256) {
        let (enabled, ini_font, subs_only) = read_ini_values(&mods_dir.join("gta6_arabic_fr.ini"));
        if enabled.unwrap_or(true) {
            active_mode = if subs_only.unwrap_or(false) {
                MODE_SUBTITLES.to_owned()
            } else {
                MODE_FULL.to_owned()
            };
        }
        if let Some(f) = ini_font {
            active_font = f;
        }
    } else if installed && subs_dll.is_file() && file_matches_sha256(&subs_dll, expected_dll_sha256)
    {
        let (enabled, ini_font, subs_only) =
            read_ini_values(&mods_dir.join("gta6_arabic_subs.ini"));
        if enabled.unwrap_or(true) {
            active_mode = if subs_only.unwrap_or(true) {
                MODE_SUBTITLES.to_owned()
            } else {
                MODE_FULL.to_owned()
            };
        }
        if let Some(f) = ini_font {
            active_font = f;
        }
    }

    ArabicModStatus {
        installed,
        active_mode,
        active_font,
        missing_count,
        mods_dir: Some(mods_dir.to_path_buf()),
        repaired: false,
    }
}

/// Inspects the installed Arabic mod status and active mode in `mods_dir`.
pub fn inspect_in_dir(mods_dir: Option<&Path>, fallback_font: &str) -> ArabicModStatus {
    inspect_in_dir_with_expected_sha(mods_dir, fallback_font, MOD_FILES[0].sha256)
}

/// Inspects the installed Arabic mod status and active mode in `<engine_dir>/mods/`.
pub fn inspect(root: Option<&Path>, fallback_font: &str) -> ArabicModStatus {
    inspect_in_dir(resolve_mods_dir(root, None).as_deref(), fallback_font)
}

fn extract_verified_archive(mut archive_file: impl Read + Seek, mods_dir: &Path) -> Result<()> {
    verify_hash(
        &hash_stream(&mut archive_file, MAX_DOWNLOAD)?,
        ARCHIVE_SHA256,
        "GTA6-Arabic-v0.8.zip",
    )?;
    archive_file.seek(SeekFrom::Start(0))?;
    let mut archive =
        ZipArchive::new(archive_file).context("Opening Arabic localization archive")?;
    let mut staged: Vec<(&'static str, NamedTempFile)> = Vec::with_capacity(MOD_FILES.len());

    for spec in MOD_FILES {
        let mut entry = archive
            .by_name(spec.in_archive)
            .with_context(|| format!("Missing {} inside Arabic pack archive", spec.in_archive))?;
        let mut tmp = NamedTempFile::new_in(mods_dir)?;
        let copied = std::io::copy(&mut entry.by_ref().take(MAX_MEMBER + 1), &mut tmp)?;
        ensure!(
            copied <= MAX_MEMBER,
            "{} exceeds allowed size limit",
            spec.in_archive
        );
        tmp.seek(SeekFrom::Start(0))?;
        verify_hash(&hash_stream(&mut tmp, MAX_MEMBER)?, spec.sha256, spec.rel_dest)?;
        tmp.as_file().sync_all()?;
        staged.push((spec.rel_dest, tmp));
    }

    for (rel_dest, tmp) in staged {
        let dest = mods_dir.join(rel_dest);
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent)?;
        }
        tmp.persist(&dest)
            .with_context(|| format!("Installing {}", dest.display()))?;
    }
    Ok(())
}

fn download_and_extract_in_dir(
    app: &AppHandle,
    mods_dir: &Path,
    fast_preflight: bool,
) -> Result<()> {
    fs::create_dir_all(mods_dir).context("Creating mods directory")?;

    let timeout_secs = if fast_preflight { 20 } else { 120 };
    let client = Client::builder()
        .https_only(true)
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(timeout_secs))
        .user_agent(format!(
            "DukkanGames-Port-Launcher/{}",
            crate::updater::CURRENT_VERSION
        ))
        .build()?;

    let mut last_err: Option<anyhow::Error> = None;
    let mut response_opt = None;
    for url in [ARCHIVE_CDN_URL, ARCHIVE_GITHUB_URL] {
        match client.get(url).send().and_then(|r| r.error_for_status()) {
            Ok(resp) => {
                response_opt = Some(resp);
                break;
            }
            Err(err) => {
                last_err = Some(anyhow::Error::from(err).context(format!(
                    "Downloading GTA VI Arabic localization pack from {url}"
                )));
            }
        }
    }
    let mut response = response_opt.ok_or_else(|| {
        last_err.unwrap_or_else(|| {
            anyhow::anyhow!("Downloading GTA VI Arabic localization pack failed")
        })
    })?;
    let total = response.content_length();
    ensure!(
        total.is_none_or(|b| b <= MAX_DOWNLOAD),
        "Arabic localization archive exceeds download size limit"
    );

    let mut tmp_zip = NamedTempFile::new_in(mods_dir)?;
    let mut buf = vec![0u8; 128 * 1024];
    let mut downloaded = 0u64;
    let mut last_emit = Instant::now();
    emit_progress(
        app,
        "downloading",
        "Downloading Arabic localization pack",
        0,
        total,
    );
    loop {
        let n = response.read(&mut buf)?;
        if n == 0 {
            break;
        }
        downloaded += n as u64;
        ensure!(
            downloaded <= MAX_DOWNLOAD,
            "Arabic localization archive exceeded download limit"
        );
        tmp_zip.write_all(&buf[..n])?;
        if last_emit.elapsed() >= Duration::from_millis(90) {
            emit_progress(
                app,
                "downloading",
                "Downloading Arabic localization pack",
                downloaded,
                total,
            );
            last_emit = Instant::now();
        }
    }
    emit_progress(
        app,
        "verifying",
        "Verifying SHA-256 & installing Arabic fonts",
        downloaded,
        total,
    );
    tmp_zip.seek(SeekFrom::Start(0))?;
    extract_verified_archive(tmp_zip, mods_dir)?;
    emit_progress(app, "ready", "Arabic localization ready", downloaded, total);
    Ok(())
}

/// Ensures the Arabic localization pack is installed, verified, and configured in `mods_dir`
/// for the requested mode and font. Returns immediately without locking or mutating disk when
/// `arabic_mode` normalizes to `"off"`.
pub fn ensure_installed_for_mode(
    app: &AppHandle,
    mods_dir: &Path,
    arabic_mode: &str,
    arabic_font: &str,
    fast_preflight: bool,
) -> Result<ArabicModStatus> {
    let mode = normalize_mode(arabic_mode);
    let font = normalize_font(arabic_font);
    if mode == MODE_OFF {
        return Ok(inspect_in_dir(Some(mods_dir), &font));
    }

    let _guard = INSTALL_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    let (present, _) = fast_pack_present(mods_dir);
    let repaired = if present {
        verify_or_repair_active_dll(mods_dir)
            .with_context(|| format!("Verifying Arabic localization in {}", mods_dir.display()))?
    } else {
        download_and_extract_in_dir(app, mods_dir, fast_preflight)?;
        false
    };

    let mut status = apply_mode_in_dir_with_expected_sha(
        mods_dir,
        &mode,
        &font,
        MOD_FILES[0].sha256,
    )?;
    status.repaired = repaired;
    Ok(status)
}

/// Downloads and SHA-256 verifies the Tetn5/GTA6-Arabic pack into `<engine_root>/mods/arabic_data/`.
pub fn ensure_installed(app: &AppHandle, engine_root: &Path) -> Result<()> {
    let mods_dir =
        resolve_mods_dir(Some(engine_root), None).unwrap_or_else(|| engine_root.join("mods"));
    let _guard = INSTALL_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    let (present, _) = fast_pack_present(&mods_dir);
    if present {
        return Ok(());
    }
    download_and_extract_in_dir(app, &mods_dir, false)
}

/// Returns `true` iff Full Arabic (`gta6_arabic_fr.dll`) is active and not restricted to subtitles.
pub fn is_full_arabic_active(mods_dir: &Path) -> bool {
    if !mods_dir.join("gta6_arabic_fr.dll").is_file() {
        return false;
    }
    let (enabled, _, subs_only) = read_ini_values(&mods_dir.join("gta6_arabic_fr.ini"));
    enabled.unwrap_or(true) && !subs_only.unwrap_or(false)
}

/// Returns the active Arabic localization mode name: `"full"`, `"subtitles"`, or `"off"`.
pub fn active_mode_name(mods_dir: &Path) -> &'static str {
    if is_full_arabic_active(mods_dir) {
        return MODE_FULL;
    }
    if mods_dir.join("gta6_arabic_subs.dll").is_file() {
        return MODE_SUBTITLES;
    }
    if let Ok(raw) = fs::read_to_string(mods_dir.join("dukkan-locale.txt")) {
        match raw.trim() {
            MODE_FULL => return MODE_FULL,
            MODE_SUBTITLES => return MODE_SUBTITLES,
            _ => {}
        }
    }
    MODE_OFF
}

fn sync_vise_menu_settings_in_dir(dir: &Path, is_full_arabic: bool) -> Result<()> {
    let vise_settings = dir.join("vise-menu-settings.json");
    if !vise_settings.is_file() {
        if dir.join("vise-menu.asi").is_file() {
            let lang = if is_full_arabic { "ar" } else { "en" };
            let initial = format!(
                r#"{{"version":1,"ui":{{"language":"{lang}","toggle_vk":115,"gamepad_combo":0,"gamepad_enabled":true}}}}"#
            );
            settings::atomic_write(&vise_settings, initial.as_bytes())?;
        }
        return Ok(());
    }
    let raw = fs::read_to_string(&vise_settings)?;
    let mut json: serde_json::Value = serde_json::from_str(&raw)?;
    if let Some(root) = json.as_object_mut() {
        let ui = root
            .entry("ui")
            .or_insert_with(|| serde_json::Value::Object(serde_json::Map::new()));
        if let Some(ui_obj) = ui.as_object_mut() {
            ui_obj.insert(
                "language".to_owned(),
                serde_json::Value::String(if is_full_arabic { "ar" } else { "en" }.to_owned()),
            );
            if ui_obj.get("toggle_vk").and_then(|v| v.as_i64()) == Some(45) {
                ui_obj.insert("toggle_vk".to_owned(), serde_json::json!(115));
            }
        }
    }
    let encoded = serde_json::to_vec_pretty(&json)?;
    settings::atomic_write(&vise_settings, &encoded)?;
    Ok(())
}

fn sync_vise_menu_locale(mods_dir: &Path, is_full_arabic: bool) -> Result<()> {
    let plugins_dir = mods_dir.join("plugins");
    let mut first_err: Option<anyhow::Error> = None;
    for dir in [plugins_dir.as_path(), mods_dir] {
        if let Err(err) = sync_vise_menu_settings_in_dir(dir, is_full_arabic) {
            if first_err.is_none() {
                first_err = Some(err);
            }
        }
    }
    if let Some(err) = first_err {
        return Err(err);
    }
    Ok(())
}

fn sync_mango_menu_locale_in_dir(
    mango_dir: &Path,
    asi_path: &Path,
    is_full_arabic: bool,
) -> Result<()> {
    const AUTO_TO_NONE_KEYS: &[&str] = &[
        "clean_key",
        "ghost_key",
        "waypoint_key",
        "undo_teleport_key",
        "auto_drive_key",
        "vehicle_jump_key",
        "restore_character_key",
    ];
    if !mango_dir.is_dir() {
        return Ok(());
    }
    let ini_path = mango_dir.join("settings.ini");
    let lang_code = if is_full_arabic { "ar-SA" } else { "en-US" };
    if ini_path.is_file() {
        let raw = fs::read_to_string(&ini_path)?;
        let nl = if raw.contains("\r\n") { "\r\n" } else { "\n" };
        let mut updated = false;
        let mut current_section: Option<String> = None;
        let mut first_section_idx: Option<usize> = None;
        let mut lines: Vec<String> = Vec::new();
        for (idx, line) in raw.lines().enumerate() {
            let trimmed = line.trim();
            if trimmed.starts_with('[') && trimmed.ends_with(']') && trimmed.len() >= 2 {
                if first_section_idx.is_none() {
                    first_section_idx = Some(idx);
                }
                current_section = Some(trimmed[1..trimmed.len() - 1].trim().to_ascii_lowercase());
                lines.push(line.to_owned());
                continue;
            }
            let in_target_scope =
                current_section.is_none() || current_section.as_deref() == Some("general");
            if in_target_scope && !trimmed.starts_with('#') && !trimmed.starts_with(';') {
                if let Some((raw_key, raw_val)) = trimmed.split_once('=') {
                    let key_trimmed = raw_key.trim();
                    let val_trimmed = raw_val.trim();
                    if key_trimmed.eq_ignore_ascii_case("language") {
                        updated = true;
                        lines.push(format!("language = {lang_code}"));
                        continue;
                    }
                    if key_trimmed.eq_ignore_ascii_case("menu_key")
                        && (val_trimmed.is_empty() || val_trimmed.eq_ignore_ascii_case("F11"))
                    {
                        lines.push(format!("{key_trimmed} = F4"));
                        continue;
                    }
                    if key_trimmed.eq_ignore_ascii_case("noclip_key")
                        && (val_trimmed.eq_ignore_ascii_case("F3")
                            || val_trimmed.eq_ignore_ascii_case("auto"))
                    {
                        lines.push(format!("{key_trimmed} = none"));
                        continue;
                    }
                    // Clear legacy first_person_key binding.
                    if key_trimmed.eq_ignore_ascii_case("first_person_key") {
                        lines.push(format!("{key_trimmed} = none"));
                        continue;
                    }
                    if AUTO_TO_NONE_KEYS
                        .iter()
                        .any(|k| key_trimmed.eq_ignore_ascii_case(k))
                        && val_trimmed.eq_ignore_ascii_case("auto")
                    {
                        lines.push(format!("{key_trimmed} = none"));
                        continue;
                    }
                }
            }
            lines.push(line.to_owned());
        }
        if !updated {
            if let Some(pos) = first_section_idx {
                lines.insert(pos, format!("language = {lang_code}"));
            } else {
                lines.push(format!("language = {lang_code}"));
            }
        }
        let mut out = lines.join(nl);
        if raw.ends_with('\n') || !updated {
            out.push_str(nl);
        }
        settings::atomic_write(&ini_path, out.as_bytes())?;
    } else if is_full_arabic && asi_path.is_file() {
        let content = "language = ar-SA\n";
        settings::atomic_write(&ini_path, content.as_bytes())?;
    }
    Ok(())
}

fn sync_mango_menu_locale(mods_dir: &Path, is_full_arabic: bool) -> Result<()> {
    let plugins_dir = mods_dir.join("plugins");
    let mut first_err: Option<anyhow::Error> = None;
    for (mango_dir, asi_path) in [
        (plugins_dir.join("MangoMenu"), plugins_dir.join("MangoMenu.asi")),
        (mods_dir.join("MangoMenu"), mods_dir.join("MangoMenu.asi")),
    ] {
        if let Err(err) = sync_mango_menu_locale_in_dir(&mango_dir, &asi_path, is_full_arabic) {
            if first_err.is_none() {
                first_err = Some(err);
            }
        }
    }
    if let Some(err) = first_err {
        return Err(err);
    }
    Ok(())
}

fn render_dukkan_locale_luau(arabic: bool, normalized: &str) -> String {
    let base_lang = if arabic { "ar" } else { "en" };
    format!(
        r#"-- Generated by DukkanGames Port; do not edit.
-- Dukkan Shared Locale Helper (`scripts/lib/dukkan_locale.luau`)
local _base_lang = "{base_lang}"
local _override: string? = nil

local function normalize_lang_override(raw: string?): string?
    if type(raw) ~= "string" then
        return nil
    end
    local lower = string.lower((raw:gsub("^%s+", ""):gsub("%s+$", "")))
    if lower == "" then
        return nil
    end
    if lower == "ar" or lower == "ar-sa" or lower == "ar_sa" or lower == "arabic" or lower == "full" then
        return "ar"
    end
    return "en"
end

local DukkanLocale = {{
    arabic = {arabic},
    mode = "{normalized}",
}}

function DukkanLocale.lang(): string
    if _override ~= nil then
        return _override
    end
    return _base_lang
end

function DukkanLocale.is_arabic(): boolean
    return DukkanLocale.lang() == "ar"
end

function DukkanLocale.t(en: string, ar: string?): string
    if DukkanLocale.is_arabic() and type(ar) == "string" and ar ~= "" then
        return ar
    end
    return en
end

function DukkanLocale.pick(map: {{ [string]: any }}): any
    if type(map) ~= "table" then
        return nil
    end
    local active = DukkanLocale.lang()
    if map[active] ~= nil then
        return map[active]
    end
    if map["en"] ~= nil then
        return map["en"]
    end
    return nil
end

function DukkanLocale.set_override(new_lang: string?)
    _override = normalize_lang_override(new_lang)
    DukkanLocale.arabic = DukkanLocale.is_arabic()
end

return DukkanLocale
"#
    )
}

fn sync_dukkan_locale_luau(mods_dir: &Path, mode: &str) -> Result<()> {
    if !mods_dir.is_dir() {
        return Ok(());
    }
    let (arabic, normalized) = match mode {
        MODE_FULL => (true, MODE_FULL),
        MODE_SUBTITLES => (false, MODE_SUBTITLES),
        _ => (false, MODE_OFF),
    };
    let state_path = mods_dir.join("dukkan-locale.txt");
    settings::atomic_write(&state_path, format!("{normalized}\n").as_bytes())
        .with_context(|| format!("Writing {}", state_path.display()))?;

    let lib_dir = mods_dir.join("scripts").join("lib");
    let has_luau = mods_dir.join("plugins").join("vise-luau.asi").is_file();
    if lib_dir.is_dir() || has_luau {
        fs::create_dir_all(&lib_dir).with_context(|| format!("Creating {}", lib_dir.display()))?;
        let content = render_dukkan_locale_luau(arabic, normalized);
        let out_path = lib_dir.join("dukkan_locale.luau");
        settings::atomic_write(&out_path, content.as_bytes())
            .with_context(|| format!("Writing {}", out_path.display()))?;
    }
    Ok(())
}

pub fn sync_mod_locales_for_mode_name(
    mods_dir: &Path,
    mode: &str,
) -> std::result::Result<Vec<String>, String> {
    let is_full_arabic = mode == MODE_FULL;
    let mut warnings = Vec::new();
    if let Err(err) = sync_vise_menu_locale(mods_dir, is_full_arabic) {
        let msg = format!("Failed to sync vise-menu locale: {err:#}");
        eprintln!("{msg}");
        warnings.push(msg);
    }
    if let Err(err) = sync_mango_menu_locale(mods_dir, is_full_arabic) {
        let msg = format!("Failed to sync MangoMenu locale: {err:#}");
        eprintln!("{msg}");
        warnings.push(msg);
    }
    if let Err(err) = sync_dukkan_locale_luau(mods_dir, mode) {
        let msg = format!("Failed to sync dukkan_locale.luau: {err:#}");
        eprintln!("{msg}");
        warnings.push(msg);
    }
    Ok(warnings)
}

/// Syncs `vise-menu-settings.json`, `MangoMenu/settings.ini`, and `scripts/lib/dukkan_locale.luau` locales independently.
/// Returns non-fatal warnings instead of aborting callers.
pub fn sync_mod_locales_for_mode(
    mods_dir: &Path,
    is_full_arabic: bool,
) -> std::result::Result<Vec<String>, String> {
    let mode = if is_full_arabic {
        MODE_FULL
    } else if mods_dir.join("gta6_arabic_subs.dll").is_file() {
        MODE_SUBTITLES
    } else {
        MODE_OFF
    };
    sync_mod_locales_for_mode_name(mods_dir, mode)
}

fn apply_mode_in_dir_with_expected_sha(
    mods_dir: &Path,
    raw_mode: &str,
    raw_font: &str,
    expected_dll_sha256: &str,
) -> Result<ArabicModStatus> {
    let mode = normalize_mode(raw_mode);
    let font = normalize_font(raw_font);
    let fr_dll = mods_dir.join("gta6_arabic_fr.dll");
    let subs_dll = mods_dir.join("gta6_arabic_subs.dll");
    let fr_ini = mods_dir.join("gta6_arabic_fr.ini");
    let subs_ini = mods_dir.join("gta6_arabic_subs.ini");

    if mode == MODE_OFF {
        for p in [&fr_dll, &subs_dll, &fr_ini, &subs_ini] {
            if let Err(err) = fs::remove_file(p) {
                if err.kind() != std::io::ErrorKind::NotFound {
                    return Err(err).with_context(|| format!("Disabling {}", p.display()));
                }
            }
        }
        match sync_mod_locales_for_mode_name(mods_dir, MODE_OFF) {
            Ok(warnings) => {
                for warning in warnings {
                    eprintln!("{warning}");
                }
            }
            Err(err) => eprintln!("Failed to sync mod locales: {err}"),
        }
        return Ok(inspect_in_dir_with_expected_sha(
            Some(mods_dir),
            &font,
            expected_dll_sha256,
        ));
    }

    let (installed, _) = fast_pack_present(mods_dir);
    ensure!(
        installed,
        "Arabic pack files are not installed in {}",
        mods_dir.display()
    );
    let base_dll = mods_dir.join(MOD_FILES[0].rel_dest);
    if mode == MODE_SUBTITLES {
        for p in [&fr_dll, &fr_ini] {
            if let Err(err) = fs::remove_file(p) {
                if err.kind() != std::io::ErrorKind::NotFound {
                    return Err(err).with_context(|| format!("Removing {}", p.display()));
                }
            }
        }
        atomic_copy_verified(&base_dll, &subs_dll, expected_dll_sha256)
            .with_context(|| format!("Activating {}", subs_dll.display()))?;
        write_mod_ini(&subs_ini, true, &font)?;
    } else {
        for p in [&subs_dll, &subs_ini] {
            if let Err(err) = fs::remove_file(p) {
                if err.kind() != std::io::ErrorKind::NotFound {
                    return Err(err).with_context(|| format!("Removing {}", p.display()));
                }
            }
        }
        atomic_copy_verified(&base_dll, &fr_dll, expected_dll_sha256)
            .with_context(|| format!("Activating {}", fr_dll.display()))?;
        write_mod_ini(&fr_ini, false, &font)?;
    }
    match sync_mod_locales_for_mode_name(mods_dir, &mode) {
        Ok(warnings) => {
            for warning in warnings {
                eprintln!("{warning}");
            }
        }
        Err(err) => eprintln!("Failed to sync mod locales: {err}"),
    }
    Ok(inspect_in_dir_with_expected_sha(
        Some(mods_dir),
        &font,
        expected_dll_sha256,
    ))
}

/// Switches the active Arabic mode (`off` | `subtitles` | `full`) and font inside `mods_dir`.
pub fn apply_mode_in_dir(
    mods_dir: &Path,
    raw_mode: &str,
    raw_font: &str,
) -> Result<ArabicModStatus> {
    let _guard = INSTALL_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    apply_mode_in_dir_with_expected_sha(mods_dir, raw_mode, raw_font, MOD_FILES[0].sha256)
}

/// Switches the active Arabic mode (`off` | `subtitles` | `full`) and font inside `<engine_root>/mods/`.
pub fn apply_mode(engine_root: &Path, raw_mode: &str, raw_font: &str) -> Result<ArabicModStatus> {
    let mods_dir =
        resolve_mods_dir(Some(engine_root), None).unwrap_or_else(|| engine_root.join("mods"));
    apply_mode_in_dir(&mods_dir, raw_mode, raw_font)
}

/// Returns the Arabic localization directory under a port root (`<port_root>/arabic`).
pub fn arabic_dir_for_port_root(port_root: &Path) -> PathBuf {
    port_root.join("arabic")
}

/// Inspects the installed Arabic mod status and active mode in `arabic_dir`.
pub fn status_in_arabic_dir(arabic_dir: &Path) -> ArabicModStatus {
    inspect_in_dir(Some(arabic_dir), DEFAULT_FONT)
}

/// Switches the active Arabic mode (`off` | `subtitles` | `full`) and font inside `arabic_dir`.
pub fn apply_mode_in_arabic_dir(
    arabic_dir: &Path,
    mode: &str,
    font: &str,
) -> Result<ArabicModStatus> {
    apply_mode_in_dir(arabic_dir, mode, font)
}

/// Ensures the Arabic localization pack is installed, verified, and configured in `arabic_dir`.
pub fn ensure_in_arabic_dir(
    app: &AppHandle,
    arabic_dir: &Path,
    mode: &str,
    font: &str,
    fast_preflight: bool,
) -> Result<ArabicModStatus> {
    ensure_installed_for_mode(app, arabic_dir, mode, font, fast_preflight)
}

/// Downloads and SHA-256 verifies the Tetn5/GTA6-Arabic pack into `arabic_dir`
/// WITHOUT activating any `.dll` or `.ini`. Returns `Ok(true)` if downloaded now,
/// or `Ok(false)` if the pack was already completely present.
pub fn ensure_pack_installed_in_arabic_dir(
    app: &AppHandle,
    arabic_dir: &Path,
    fast_preflight: bool,
) -> Result<bool> {
    let _guard = INSTALL_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    let (present, _) = fast_pack_present(arabic_dir);
    if present {
        return Ok(false);
    }
    download_and_extract_in_dir(app, arabic_dir, fast_preflight)?;
    Ok(true)
}

/// Returns the active Arabic localization mode name in `arabic_dir`: `"full"`, `"subtitles"`, or `"off"`.
pub fn active_mode_name_in_arabic_dir(arabic_dir: &Path) -> &'static str {
    active_mode_name(arabic_dir)
}

fn is_non_reparse_entry(meta: &fs::Metadata) -> bool {
    if meta.file_type().is_symlink() {
        return false;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return false;
        }
    }
    true
}

pub fn expected_dll_sha256() -> &'static str {
    MOD_FILES[0].sha256
}

/// Returns `true` when all expected Arabic pack files are present in `arabic_dir`
/// and `arabic_data` is not a reparse point.
pub fn is_pack_installed(arabic_dir: &Path) -> bool {
    let Ok(dir_meta) = fs::symlink_metadata(arabic_dir) else {
        return false;
    };
    if !dir_meta.is_dir() || !is_non_reparse_entry(&dir_meta) {
        return false;
    }
    let data_dir = arabic_dir.join("arabic_data");
    let Ok(dm) = fs::symlink_metadata(&data_dir) else {
        return false;
    };
    if !dm.is_dir() || !is_non_reparse_entry(&dm) {
        return false;
    }
    fast_pack_present(arabic_dir).0
}

pub(crate) fn active_dll_path_in_arabic_dir_with_expected_sha(
    arabic_dir: &Path,
    mode: &str,
    expected_dll_sha: Option<&str>,
) -> Option<PathBuf> {
    let norm_mode = normalize_mode(mode);
    let (dll_name, ini_name, expect_subs) = match norm_mode.as_str() {
        MODE_FULL => ("gta6_arabic_fr.dll", "gta6_arabic_fr.ini", false),
        MODE_SUBTITLES => ("gta6_arabic_subs.dll", "gta6_arabic_subs.ini", true),
        _ => return None,
    };

    let dir_meta = fs::symlink_metadata(arabic_dir).ok()?;
    if !dir_meta.is_dir() || !is_non_reparse_entry(&dir_meta) {
        return None;
    }
    let data_dir = arabic_dir.join("arabic_data");
    let dm = fs::symlink_metadata(&data_dir).ok()?;
    if !dm.is_dir() || !is_non_reparse_entry(&dm) {
        return None;
    }
    if !fast_pack_present(arabic_dir).0 {
        return None;
    }

    let candidate = arabic_dir.join(dll_name);
    let file_meta = fs::symlink_metadata(&candidate).ok()?;
    if !file_meta.is_file() || !is_non_reparse_entry(&file_meta) {
        return None;
    }
    if let Some(sha) = expected_dll_sha {
        if !file_matches_sha256(&candidate, sha) {
            return None;
        }
    }

    let ini_path = arabic_dir.join(ini_name);
    let ini_meta = fs::symlink_metadata(&ini_path).ok()?;
    if !ini_meta.is_file() || !is_non_reparse_entry(&ini_meta) {
        return None;
    }
    let (enabled, _, subs_only) = read_ini_values(&ini_path);
    if !enabled.unwrap_or(true) || subs_only.unwrap_or(false) != expect_subs {
        return None;
    }

    let resolved = fs::canonicalize(&candidate).unwrap_or(candidate);
    #[cfg(windows)]
    let resolved = {
        let s = resolved.to_string_lossy();
        if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
            PathBuf::from(format!(r"\\{rest}"))
        } else if let Some(rest) = s.strip_prefix(r"\\?\") {
            PathBuf::from(rest)
        } else {
            resolved
        }
    };
    Some(resolved)
}

/// Returns the path to the active Arabic DLL in `arabic_dir` for `mode`, if the pack is complete,
/// the DLL matches its expected SHA-256, and the matching `.ini` matches `mode`.
pub fn active_dll_path_in_arabic_dir(arabic_dir: &Path, mode: &str) -> Option<PathBuf> {
    active_dll_path_in_arabic_dir_with_expected_sha(arabic_dir, mode, Some(MOD_FILES[0].sha256))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seed_fake_arabic_pack(root: &Path) -> String {
        let mods = root.join("mods");
        let mut fake_dll_sha = String::new();
        for (idx, spec) in MOD_FILES.iter().enumerate() {
            let dest = mods.join(spec.rel_dest);
            fs::create_dir_all(dest.parent().unwrap()).unwrap();
            let file = std::fs::File::create(&dest).unwrap();
            file.set_len(spec.bytes).unwrap();
            if idx == 0 {
                let reader = fs::File::open(&dest).unwrap();
                fake_dll_sha = hash_stream(reader, MAX_MEMBER).unwrap();
            }
        }
        fake_dll_sha
    }

    #[test]
    fn normalizes_modes_and_fonts_with_safe_defaults() {
        assert_eq!(normalize_mode("subtitles"), MODE_SUBTITLES);
        assert_eq!(normalize_mode("SUBS"), MODE_SUBTITLES);
        assert_eq!(normalize_mode("full"), MODE_FULL);
        assert_eq!(normalize_mode("unknown"), MODE_OFF);

        assert_eq!(normalize_font("ibm_plex"), "ibm_plex");
        assert_eq!(normalize_font("THMANYAH_SANS"), "thmanyah_sans");
        assert_eq!(normalize_font("tajawal_comfort"), DEFAULT_FONT);
    }

    #[test]
    fn switches_between_off_subtitles_and_full_arabic_cleanly() {
        let temp = tempfile::tempdir().unwrap();
        let fake_sha = seed_fake_arabic_pack(temp.path());
        let mods = temp.path().join("mods");

        let initial = inspect_in_dir_with_expected_sha(Some(&mods), DEFAULT_FONT, &fake_sha);
        assert!(initial.installed);
        assert_eq!(initial.active_mode, MODE_OFF);

        let subs =
            apply_mode_in_dir_with_expected_sha(&mods, MODE_SUBTITLES, "thmanyah_sans", &fake_sha)
                .unwrap();
        assert_eq!(subs.active_mode, MODE_SUBTITLES);
        assert_eq!(subs.active_font, "thmanyah_sans");
        assert!(mods.join("gta6_arabic_subs.dll").is_file());
        assert!(!mods.join("gta6_arabic_fr.dll").exists());
        let subs_ini = fs::read_to_string(mods.join("gta6_arabic_subs.ini")).unwrap();
        assert!(subs_ini.contains("target_language = all"));
        assert!(subs_ini.contains("subtitles_only = true"));
        assert!(subs_ini.contains("font = thmanyah_sans"));

        let full = apply_mode_in_dir_with_expected_sha(&mods, MODE_FULL, "tahoma", &fake_sha)
            .unwrap();
        assert_eq!(full.active_mode, MODE_FULL);
        assert_eq!(full.active_font, "tahoma");
        assert!(mods.join("gta6_arabic_fr.dll").is_file());
        assert!(!mods.join("gta6_arabic_subs.dll").exists());
        assert!(!mods.join("gta6_arabic_subs.ini").exists());
        let fr_ini = fs::read_to_string(mods.join("gta6_arabic_fr.ini")).unwrap();
        assert!(fr_ini.contains("target_language = all"));
        assert!(fr_ini.contains("subtitles_only = false"));
        assert!(fr_ini.contains("font = tahoma"));

        let off =
            apply_mode_in_dir_with_expected_sha(&mods, MODE_OFF, "tahoma", &fake_sha).unwrap();
        assert_eq!(off.active_mode, MODE_OFF);
        assert!(off.installed);
        assert!(!mods.join("gta6_arabic_fr.dll").exists());
        assert!(!mods.join("gta6_arabic_subs.dll").exists());
        assert!(!mods.join("gta6_arabic_fr.ini").exists());
        assert!(!mods.join("gta6_arabic_subs.ini").exists());
    }

    #[test]
    fn resolve_mods_dir_respects_priority() {
        let engine = Path::new("/engine");
        let custom = Path::new("/custom/mods");

        // Save and restore LARP_MODS_DIR to avoid leaking state across parallel tests.
        let prev = std::env::var_os("LARP_MODS_DIR");
        unsafe {
            std::env::set_var("LARP_MODS_DIR", "/env/mods");
        }
        assert_eq!(
            resolve_mods_dir(Some(engine), Some(custom)),
            Some(custom.to_path_buf())
        );
        assert_eq!(
            resolve_mods_dir(Some(engine), None),
            Some(PathBuf::from("/env/mods"))
        );
        unsafe {
            std::env::remove_var("LARP_MODS_DIR");
        }
        assert_eq!(
            resolve_mods_dir(Some(engine), None),
            Some(engine.join("mods"))
        );
        assert_eq!(resolve_mods_dir(None, None), None);
        if let Some(val) = prev {
            unsafe {
                std::env::set_var("LARP_MODS_DIR", val);
            }
        }
    }

    #[test]
    fn verify_or_repair_active_dll_handles_missing_corrupt_and_bad_backup() {
        let temp = tempfile::tempdir().unwrap();
        let fake_sha = seed_fake_arabic_pack(temp.path());
        let mods = temp.path().join("mods");
        let backup = mods.join(MOD_FILES[0].rel_dest);
        let active = mods.join("gta6_arabic_fr.dll");

        // Missing active DLL -> no repair needed, stays absent.
        assert!(!verify_or_repair_active_dll_with_expected_sha(&mods, &fake_sha).unwrap());
        assert!(!active.exists());

        // Corrupt active DLL with valid backup -> repaired atomically.
        fs::write(&active, b"corrupt-dll-bytes").unwrap();
        assert!(verify_or_repair_active_dll_with_expected_sha(&mods, &fake_sha).unwrap());
        assert!(file_matches_sha256(&active, &fake_sha));

        // Corrupt active DLL with bad backup -> returns error.
        fs::write(&active, b"corrupt-again").unwrap();
        fs::write(&backup, b"corrupt-backup").unwrap();
        assert!(verify_or_repair_active_dll_with_expected_sha(&mods, &fake_sha).is_err());
    }

    #[test]
    fn inspect_in_dir_rejects_wrong_sha256_dll() {
        let temp = tempfile::tempdir().unwrap();
        let _fake_sha = seed_fake_arabic_pack(temp.path());
        let mods = temp.path().join("mods");
        fs::write(mods.join("gta6_arabic_fr.dll"), b"not-the-real-dll").unwrap();
        write_mod_ini(&mods.join("gta6_arabic_fr.ini"), false, "ibm_plex").unwrap();

        let status = inspect_in_dir(Some(&mods), DEFAULT_FONT);
        assert!(status.installed);
        assert_eq!(status.active_mode, MODE_OFF);
    }

    #[test]
    fn off_mode_leaves_directory_untouched() {
        let temp = tempfile::tempdir().unwrap();
        let missing_mods = temp.path().join("nonexistent_mods");

        let status = inspect_in_dir(Some(&missing_mods), DEFAULT_FONT);
        assert!(!status.installed);
        assert_eq!(status.active_mode, MODE_OFF);
        assert!(!status.repaired);
        assert!(!missing_mods.exists());

        let applied = apply_mode_in_dir(&missing_mods, MODE_OFF, DEFAULT_FONT).unwrap();
        assert_eq!(applied.active_mode, MODE_OFF);
        assert!(!missing_mods.exists());
    }

    #[test]
    fn sync_mod_locales_for_mode_flips_vise_and_mango_languages() {
        let temp = tempfile::tempdir().unwrap();
        let mods = temp.path().join("mods");
        let mango_dir = mods.join("MangoMenu");
        fs::create_dir_all(&mango_dir).unwrap();

        let vise_path = mods.join("vise-menu-settings.json");
        fs::write(
            &vise_path,
            r#"{"godmode":true,"ui":{"language":"en","scale":1.2}}"#,
        )
        .unwrap();

        // Without MangoMenu.asi present, sync must not create a brand-new settings.ini.
        let _ = sync_mod_locales_for_mode(&mods, true);
        assert!(!mango_dir.join("settings.ini").exists());

        fs::write(mods.join("MangoMenu.asi"), b"dummy").unwrap();
        let _ = sync_mod_locales_for_mode(&mods, true);
        let vise_ar: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&vise_path).unwrap()).unwrap();
        assert_eq!(vise_ar["ui"]["language"], "ar");
        assert_eq!(vise_ar["godmode"], true);
        assert_eq!(
            fs::read_to_string(mango_dir.join("settings.ini")).unwrap(),
            "language = ar-SA\n"
        );

        let _ = sync_mod_locales_for_mode(&mods, false);
        let vise_en: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&vise_path).unwrap()).unwrap();
        assert_eq!(vise_en["ui"]["language"], "en");
        assert_eq!(vise_en["godmode"], true);
        assert_eq!(
            fs::read_to_string(mango_dir.join("settings.ini")).unwrap(),
            "language = en-US\n"
        );

        // Malformed vise-menu-settings.json must not abort MangoMenu/settings.ini sync,
        // and non-[general] section language keys must stay untouched.
        fs::write(&vise_path, b"{not valid json").unwrap();
        fs::write(
            mango_dir.join("settings.ini"),
            "[other]\r\nlanguage = fr-FR\r\n",
        )
        .unwrap();
        let warnings = sync_mod_locales_for_mode(&mods, true).unwrap();
        assert_eq!(warnings.len(), 1);
        assert_eq!(
            fs::read_to_string(mango_dir.join("settings.ini")).unwrap(),
            "language = ar-SA\r\n[other]\r\nlanguage = fr-FR\r\n"
        );
    }

    #[test]
    fn sync_mod_locales_for_mode_writes_dukkan_locale_luau() {
        let temp = tempfile::tempdir().unwrap();
        let mods = temp.path().join("mods");
        fs::create_dir_all(&mods).unwrap();
        let state_path = mods.join("dukkan-locale.txt");
        let locale_path = mods.join("scripts").join("lib").join("dukkan_locale.luau");
        fs::create_dir_all(locale_path.parent().unwrap()).unwrap();
        let mango_dir = mods.join("MangoMenu");
        fs::create_dir_all(&mango_dir).unwrap();
        fs::write(mods.join("MangoMenu.asi"), b"dummy").unwrap();
        let vise_path = mods.join("vise-menu-settings.json");
        fs::write(&vise_path, r#"{"ui":{"language":"en"}}"#).unwrap();

        let warnings = sync_mod_locales_for_mode_name(&mods, MODE_FULL).unwrap();
        assert!(warnings.is_empty());
        assert_eq!(fs::read_to_string(&state_path).unwrap(), "full\n");
        let full_luau = fs::read_to_string(&locale_path).unwrap();
        assert!(full_luau.contains("arabic = true,"));
        assert!(full_luau.contains("mode = \"full\","));
        assert!(full_luau.contains("function DukkanLocale.t("));
        assert!(full_luau.contains("function DukkanLocale.pick("));
        assert!(full_luau.contains("function DukkanLocale.set_override("));
        let vise_full: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&vise_path).unwrap()).unwrap();
        assert_eq!(vise_full["ui"]["language"], "ar");
        assert_eq!(
            fs::read_to_string(mango_dir.join("settings.ini")).unwrap(),
            "language = ar-SA\n"
        );

        let warnings = sync_mod_locales_for_mode_name(&mods, MODE_SUBTITLES).unwrap();
        assert!(warnings.is_empty());
        assert_eq!(fs::read_to_string(&state_path).unwrap(), "subtitles\n");
        let subs_luau = fs::read_to_string(&locale_path).unwrap();
        assert!(subs_luau.contains("arabic = false,"));
        assert!(subs_luau.contains("mode = \"subtitles\","));
        let vise_subs: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&vise_path).unwrap()).unwrap();
        assert_eq!(vise_subs["ui"]["language"], "en");
        assert_eq!(
            fs::read_to_string(mango_dir.join("settings.ini")).unwrap(),
            "language = en-US\n"
        );

        let warnings = sync_mod_locales_for_mode(&mods, false).unwrap();
        assert!(warnings.is_empty());
        assert_eq!(fs::read_to_string(&state_path).unwrap(), "off\n");
        let off_luau = fs::read_to_string(&locale_path).unwrap();
        assert!(off_luau.contains("arabic = false,"));
        assert!(off_luau.contains("mode = \"off\","));
        let vise_off: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&vise_path).unwrap()).unwrap();
        assert_eq!(vise_off["ui"]["language"], "en");
        assert_eq!(
            fs::read_to_string(mango_dir.join("settings.ini")).unwrap(),
            "language = en-US\n"
        );
    }

    #[test]
    fn sync_vise_menu_locale_handles_plugins_dir() {
        let temp = tempfile::tempdir().unwrap();
        let mods = temp.path().join("mods");
        let plugins = mods.join("plugins");
        fs::create_dir_all(&plugins).unwrap();
        fs::write(plugins.join("vise-menu.asi"), b"stub").unwrap();

        let warnings = sync_mod_locales_for_mode(&mods, true).unwrap();
        assert!(warnings.is_empty());
        let vise_path = plugins.join("vise-menu-settings.json");
        assert!(vise_path.is_file());
        let parsed: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&vise_path).unwrap()).unwrap();
        assert_eq!(parsed["ui"]["language"], "ar");
        assert_eq!(parsed["ui"]["toggle_vk"], 115);

        let warnings = sync_mod_locales_for_mode(&mods, false).unwrap();
        assert!(warnings.is_empty());
        let parsed: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&vise_path).unwrap()).unwrap();
        assert_eq!(parsed["ui"]["language"], "en");
    }
    #[test]
    fn sync_vise_creates_fresh_settings_in_full_arabic() {
        let temp = tempfile::tempdir().unwrap();
        let mods = temp.path().join("mods");
        fs::create_dir_all(&mods).unwrap();
        fs::write(mods.join("vise-menu.asi"), b"stub").unwrap();

        let warnings = sync_mod_locales_for_mode(&mods, true).unwrap();
        assert!(warnings.is_empty());
        let vise_path = mods.join("vise-menu-settings.json");
        assert!(vise_path.is_file());
        let parsed: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&vise_path).unwrap()).unwrap();
        assert_eq!(parsed["version"], 1);
        assert_eq!(parsed["ui"]["language"], "ar");
        assert_eq!(parsed["ui"]["toggle_vk"], 115);
        assert_eq!(parsed["ui"]["gamepad_combo"], 0);
        assert_eq!(parsed["ui"]["gamepad_enabled"], true);
    }

    #[test]
    fn sync_vise_migrates_legacy_toggle_vk_preserving_user_fields() {
        let temp = tempfile::tempdir().unwrap();
        let mods = temp.path().join("mods");
        fs::create_dir_all(&mods).unwrap();
        let vise_path = mods.join("vise-menu-settings.json");
        fs::write(
            &vise_path,
            r#"{"version":1,"ui":{"language":"en","toggle_vk":45,"pos_x":120,"pos_y":80,"width":340},"theme":"dark","bookmarks":["beach"]}"#,
        )
        .unwrap();

        let warnings = sync_mod_locales_for_mode(&mods, true).unwrap();
        assert!(warnings.is_empty());
        let parsed: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&vise_path).unwrap()).unwrap();
        assert_eq!(parsed["ui"]["language"], "ar");
        assert_eq!(parsed["ui"]["toggle_vk"], 115);
        assert_eq!(parsed["ui"]["pos_x"], 120);
        assert_eq!(parsed["ui"]["pos_y"], 80);
        assert_eq!(parsed["ui"]["width"], 340);
        assert_eq!(parsed["theme"], "dark");
        assert_eq!(parsed["bookmarks"][0], "beach");
    }

    #[test]
    fn sync_mango_migrates_legacy_keys_preserving_layout_and_overrides() {
        let temp = tempfile::tempdir().unwrap();
        let mods = temp.path().join("mods");
        let mango_dir = mods.join("MangoMenu");
        fs::create_dir_all(&mango_dir).unwrap();
        let ini_path = mango_dir.join("settings.ini");
        fs::write(
            &ini_path,
            "# user comment\nmenu_width = 420\ntheme_file = custom.ini\nmenu_key = F11\nnoclip_key = F3\nclean_key = auto\nghost_key = F8\nfirst_person_key = F9\nwaypoint_key = auto\nlanguage = en-US\n",
        )
        .unwrap();

        let warnings = sync_mod_locales_for_mode(&mods, true).unwrap();
        assert!(warnings.is_empty());
        let out = fs::read_to_string(&ini_path).unwrap();
        assert!(out.contains("# user comment"));
        assert!(out.contains("menu_width = 420"));
        assert!(out.contains("theme_file = custom.ini"));
        assert!(out.contains("menu_key = F4"));
        assert!(out.contains("noclip_key = none"));
        assert!(out.contains("clean_key = none"));
        assert!(out.contains("ghost_key = F8"));
        assert!(out.contains("first_person_key = none"));
        assert!(out.contains("waypoint_key = none"));
        assert!(out.contains("language = ar-SA"));
    }

    #[test]
    fn sync_mango_menu_locale_updates_plugins_layout() {
        let temp = tempfile::tempdir().unwrap();
        let mods = temp.path().join("mods");
        let plugins_dir = mods.join("plugins");
        let mango_dir = plugins_dir.join("MangoMenu");
        fs::create_dir_all(&mango_dir).unwrap();
        fs::write(plugins_dir.join("MangoMenu.asi"), b"dummy").unwrap();

        let warnings = sync_mod_locales_for_mode_name(&mods, MODE_FULL).unwrap();
        assert!(warnings.is_empty());
        assert_eq!(
            fs::read_to_string(mango_dir.join("settings.ini")).unwrap(),
            "language = ar-SA\n"
        );

        fs::write(
            mango_dir.join("settings.ini"),
            "menu_key=F4\nnoclip_key=F3\nlanguage=ar-SA\n",
        )
        .unwrap();
        let warnings = sync_mod_locales_for_mode_name(&mods, MODE_SUBTITLES).unwrap();
        assert!(warnings.is_empty());
        let out = fs::read_to_string(mango_dir.join("settings.ini")).unwrap();
        assert!(out.contains("noclip_key = none"));
        assert!(out.contains("language = en-US"));
    }

    #[test]
    fn arabic_dir_for_port_root_appends_arabic_subdir() {
        let root = Path::new("port-root");
        assert_eq!(arabic_dir_for_port_root(root), root.join("arabic"));
    }

    #[test]
    fn active_dll_path_in_arabic_dir_resolves_valid_modes_and_rejects_off_or_missing() {
        let temp = tempfile::tempdir().unwrap();
        let arabic_dir = arabic_dir_for_port_root(temp.path());
        fs::create_dir_all(&arabic_dir).unwrap();

        assert_eq!(active_dll_path_in_arabic_dir(&arabic_dir, "off"), None);
        assert_eq!(active_dll_path_in_arabic_dir(&arabic_dir, "none"), None);
        assert_eq!(active_dll_path_in_arabic_dir(&arabic_dir, ""), None);
        assert_eq!(active_dll_path_in_arabic_dir(&arabic_dir, "full"), None);
        assert_eq!(active_dll_path_in_arabic_dir(&arabic_dir, "subs"), None);

        // Seed a complete pack into arabic_dir (sparse files matching MOD_FILES sizes).
        let mut fake_dll_sha = String::new();
        for (idx, spec) in MOD_FILES.iter().enumerate() {
            let dest = arabic_dir.join(spec.rel_dest);
            fs::create_dir_all(dest.parent().unwrap()).unwrap();
            let file = fs::File::create(&dest).unwrap();
            file.set_len(spec.bytes).unwrap();
            if idx == 0 {
                let reader = fs::File::open(&dest).unwrap();
                fake_dll_sha = hash_stream(reader, MAX_MEMBER).unwrap();
            }
        }
        let dll_src = arabic_dir.join(MOD_FILES[0].rel_dest);
        let fr_dll = arabic_dir.join("gta6_arabic_fr.dll");
        let subs_dll = arabic_dir.join("gta6_arabic_subs.dll");
        fs::copy(&dll_src, &fr_dll).unwrap();
        fs::copy(&dll_src, &subs_dll).unwrap();

        // Missing INI must return None so launch materialization repairs it.
        assert_eq!(
            active_dll_path_in_arabic_dir_with_expected_sha(&arabic_dir, "full", Some(&fake_dll_sha)),
            None
        );

        // Mismatched INI (subtitles_only=true for full) must return None.
        fs::write(
            arabic_dir.join("gta6_arabic_fr.ini"),
            b"[arabic]\nenabled = true\nsubtitles_only = true\n",
        )
        .unwrap();
        assert_eq!(
            active_dll_path_in_arabic_dir_with_expected_sha(&arabic_dir, "full", Some(&fake_dll_sha)),
            None
        );

        // Valid matching INIs resolve cleanly.
        fs::write(
            arabic_dir.join("gta6_arabic_fr.ini"),
            b"[arabic]\nenabled = true\nsubtitles_only = false\n",
        )
        .unwrap();
        fs::write(
            arabic_dir.join("gta6_arabic_subs.ini"),
            b"[arabic]\nenabled = true\nsubtitles_only = true\n",
        )
        .unwrap();

        // Corrupt SHA must return None.
        assert_eq!(
            active_dll_path_in_arabic_dir_with_expected_sha(
                &arabic_dir,
                "full",
                Some("0000000000000000000000000000000000000000000000000000000000000000"),
            ),
            None
        );

        let full_path = active_dll_path_in_arabic_dir_with_expected_sha(
            &arabic_dir,
            "full",
            Some(&fake_dll_sha),
        )
        .unwrap();
        let subs_path = active_dll_path_in_arabic_dir_with_expected_sha(
            &arabic_dir,
            "subs",
            Some(&fake_dll_sha),
        )
        .unwrap();
        assert_eq!(
            full_path.file_name().and_then(|n| n.to_str()),
            Some("gta6_arabic_fr.dll")
        );
        assert_eq!(
            subs_path.file_name().and_then(|n| n.to_str()),
            Some("gta6_arabic_subs.dll")
        );
        #[cfg(windows)]
        assert!(!full_path.to_string_lossy().starts_with(r"\\?\"));

        // Missing arabic_data file must return None.
        fs::remove_file(arabic_dir.join(MOD_FILES[1].rel_dest)).unwrap();
        assert_eq!(
            active_dll_path_in_arabic_dir_with_expected_sha(&arabic_dir, "full", Some(&fake_dll_sha)),
            None
        );

        // active_mode_name recognizes both full and subtitles from dukkan-locale.txt.
        let locale_only = temp.path().join("locale-only");
        fs::create_dir_all(&locale_only).unwrap();
        fs::write(locale_only.join("dukkan-locale.txt"), "full\n").unwrap();
        assert_eq!(active_mode_name(&locale_only), MODE_FULL);
        fs::write(locale_only.join("dukkan-locale.txt"), "subtitles\n").unwrap();
        assert_eq!(active_mode_name(&locale_only), MODE_SUBTITLES);
    }

    #[test]
    fn preinstalled_pack_stays_off_until_toggled_offline() {
        let temp = tempfile::tempdir().unwrap();
        let arabic_dir = arabic_dir_for_port_root(temp.path());
        fs::create_dir_all(&arabic_dir).unwrap();

        let mut fake_dll_sha = String::new();
        for (idx, spec) in MOD_FILES.iter().enumerate() {
            let dest = arabic_dir.join(spec.rel_dest);
            fs::create_dir_all(dest.parent().unwrap()).unwrap();
            let file = fs::File::create(&dest).unwrap();
            file.set_len(spec.bytes).unwrap();
            if idx == 0 {
                let reader = fs::File::open(&dest).unwrap();
                fake_dll_sha = hash_stream(reader, MAX_MEMBER).unwrap();
            }
        }

        // Default English (off): pack is present on disk, zero DLLs active.
        let off = apply_mode_in_dir_with_expected_sha(
            &arabic_dir,
            MODE_OFF,
            DEFAULT_FONT,
            &fake_dll_sha,
        )
        .unwrap();
        assert!(off.installed);
        assert_eq!(off.missing_count, 0);
        assert_eq!(off.active_mode, MODE_OFF);
        assert!(!arabic_dir.join("gta6_arabic_fr.dll").exists());
        assert!(!arabic_dir.join("gta6_arabic_subs.dll").exists());

        // Offline toggle: off -> subtitles -> full -> off with zero network calls.
        let subs = apply_mode_in_dir_with_expected_sha(
            &arabic_dir,
            MODE_SUBTITLES,
            DEFAULT_FONT,
            &fake_dll_sha,
        )
        .unwrap();
        assert_eq!(subs.active_mode, MODE_SUBTITLES);
        assert!(arabic_dir.join("gta6_arabic_subs.dll").is_file());
        assert!(!arabic_dir.join("gta6_arabic_fr.dll").exists());

        let full = apply_mode_in_dir_with_expected_sha(
            &arabic_dir,
            MODE_FULL,
            "tahoma",
            &fake_dll_sha,
        )
        .unwrap();
        assert_eq!(full.active_mode, MODE_FULL);
        assert_eq!(full.active_font, "tahoma");
        assert!(arabic_dir.join("gta6_arabic_fr.dll").is_file());
        assert!(!arabic_dir.join("gta6_arabic_subs.dll").exists());

        let off_again = apply_mode_in_dir_with_expected_sha(
            &arabic_dir,
            MODE_OFF,
            "tahoma",
            &fake_dll_sha,
        )
        .unwrap();
        assert!(off_again.installed);
        assert_eq!(off_again.missing_count, 0);
        assert_eq!(off_again.active_mode, MODE_OFF);
        assert!(!arabic_dir.join("gta6_arabic_fr.dll").exists());
        assert!(!arabic_dir.join("gta6_arabic_subs.dll").exists());
    }
}
