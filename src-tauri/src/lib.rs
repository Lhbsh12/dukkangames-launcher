pub mod activation;
pub mod arabic_mod;
pub mod bindings;
pub mod budget;
pub mod config;
pub mod cpu;
pub mod diagnostics;
pub mod dukkan_config;
pub mod engine_mgr;
pub mod fingerprint;
pub mod gamedownloader;
pub mod hardware;
pub mod installer;
pub mod lmb_settings;
pub mod mod_catalog;
pub mod mod_health;
pub mod mods;
pub mod ops_lock;
pub mod pcsetup;
pub mod port_commands;
pub mod preflight;
pub mod process;
pub mod profiles;
pub mod receipt_gate;
pub mod rollback;
pub mod runtimes;
pub mod settings;
pub mod shader_prep;
pub mod steam;
pub mod storage;
pub mod telemetry;
pub mod updater;

pub use config::Config;

use std::{
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

pub type Reply<T> = std::result::Result<T, String>;

pub fn reply<T>(res: anyhow::Result<T>) -> Reply<T> {
    res.map_err(|e| format!("{e:#}"))
}

#[derive(Clone)]
pub struct Launcher {
    pub base: PathBuf,
    pub runner: process::Runner,
    pub operations: Arc<Mutex<()>>,
    pub settings_io: Arc<Mutex<()>>,
    pub op_lock: Arc<ops_lock::OpLock>,
    pub legacy_compat_child: Arc<Mutex<Option<std::process::Child>>>,
    pub cancel_flag: Arc<AtomicBool>,
    pub client: Client,
}

impl Launcher {
    pub fn new(base: PathBuf) -> Self {
        let client = Client::builder()
            .user_agent(format!("DukkanGamesLauncher/{SETUP_VERSION}"))
            .http1_only()
            .pool_max_idle_per_host(24)
            .pool_idle_timeout(Duration::from_secs(30))
            .connect_timeout(Duration::from_secs(10))
            .tcp_nodelay(true)
            .build()
            .unwrap_or_else(|_| Client::new());
        Self {
            base,
            runner: process::Runner::default(),
            operations: Arc::new(Mutex::new(())),
            settings_io: Arc::new(Mutex::new(())),
            op_lock: Arc::new(ops_lock::OpLock::new()),
            legacy_compat_child: Arc::new(Mutex::new(None)),
            cancel_flag: Arc::new(AtomicBool::new(false)),
            client,
        }
    }
}

/// Opens an external `http://` or `https://` URL using `ShellExecuteW` on Windows.
/// Strictly blocks all other schemes (`file://`, `javascript:`, `cmd:`, etc.).
pub fn open_external_url_safe(url: &str) -> Result<(), String> {
    let trimmed = url.trim();
    let parsed = reqwest::Url::parse(trimmed).map_err(|_| "Invalid URL".to_owned())?;
    let scheme = parsed.scheme();
    if scheme != "https" && scheme != "http" {
        return Err("Only HTTP/HTTPS external URLs are permitted".to_owned());
    }
    if parsed.host_str().is_none_or(|h| h.trim().is_empty()) {
        return Err("External URL must have a valid host".to_owned());
    }
    #[cfg(windows)]
    {
        #[link(name = "shell32")]
        unsafe extern "system" {
            fn ShellExecuteW(
                hwnd: isize,
                lp_operation: *const u16,
                lp_file: *const u16,
                lp_parameters: *const u16,
                lp_directory: *const u16,
                n_show_cmd: i32,
            ) -> isize;
        }
        let op: Vec<u16> = "open\0".encode_utf16().collect();
        let target: Vec<u16> = parsed
            .as_str()
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let rc = unsafe {
            ShellExecuteW(
                0,
                op.as_ptr(),
                target.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                1,
            )
        };
        if rc <= 32 {
            return Err(format!("Could not open browser (ShellExecute code {rc})"));
        }
    }
    Ok(())
}

/// Loads a user-selected custom wallpaper image as a base64 data URI.
/// Only permits `.png`, `.jpg`, `.jpeg`, `.webp` files up to 16 MiB.
/// Does NOT require `assetProtocol`.
pub fn load_custom_wallpaper_data_uri(path: &Path) -> Result<String, String> {
    if storage::has_reparse_component(path) {
        return Err("Wallpaper path cannot traverse symlinks or junctions".to_owned());
    }
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    let mime = match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        _ => return Err("Unsupported wallpaper format. Allowed: PNG, JPG, JPEG, WEBP.".to_owned()),
    };
    let meta = std::fs::metadata(path).map_err(|e| format!("Cannot read wallpaper file: {e}"))?;
    if !meta.is_file() {
        return Err("Wallpaper path must be a regular file".to_owned());
    }
    const MAX_WALLPAPER_BYTES: u64 = 16 * 1024 * 1024;
    if meta.len() > MAX_WALLPAPER_BYTES {
        return Err("Wallpaper image exceeds 16 MB limit".to_owned());
    }
    let bytes = std::fs::read(path).map_err(|e| format!("Failed reading wallpaper: {e}"))?;
    let encoded = activation::encode_base64(&bytes);
    Ok(format!("data:{mime};base64,{encoded}"))
}

use reqwest::Client;
use serde::Serialize;

use crate::{
    activation::{
        DEFAULT_API_BASE, default_activation_cache_path, default_port_receipt_path,
    },
    fingerprint::collect_fingerprint,
    gamedownloader::{
        DownloadProgressEvent, DownloaderConfig, MANIFEST_PUBLIC_KEY, OfflineBundleInfo,
        VerifyRepairReport, detect_offline_bundle, fetch_verified_manifest_with_timeout,
        verify_and_repair,
    },
    installer::{
        DEFAULT_PORT_REPO, SETUP_VERSION, default_game_data_dir, default_port_config_path,
        default_port_install_dir, detect_installed_port, load_saved_port_config_primary,
        save_port_config,
    },
    preflight::{FilesystemChecker, derive_gta6_layout, is_fat32_or_fat, list_fixed_drives},
};

pub struct DownloaderRuntimeState {
    pub cancel_flag: Arc<AtomicBool>,
    pub client: Client,
}

impl Default for DownloaderRuntimeState {
    fn default() -> Self {
        let client = Client::builder()
            .user_agent(format!("DukkanGamesLauncher/{SETUP_VERSION}"))
            .http1_only()
            .pool_max_idle_per_host(24)
            .pool_idle_timeout(Duration::from_secs(30))
            .connect_timeout(Duration::from_secs(10))
            .tcp_nodelay(true)
            .build()
            .unwrap_or_else(|_| Client::new());
        Self {
            cancel_flag: Arc::new(AtomicBool::new(false)),
            client,
        }
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ClipboardReadResult {
    pub ok: bool,
    pub text: Option<String>,
}

/// Reads plain UTF-16 text directly from the Windows clipboard without WebView2 permission popups.
#[cfg(windows)]
pub fn read_windows_clipboard_text() -> ClipboardReadResult {
    use windows::Win32::Foundation::HGLOBAL;
    use windows::Win32::System::DataExchange::{
        CloseClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard,
    };
    use windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};

    const CF_UNICODETEXT: u32 = 13;
    unsafe {
        if OpenClipboard(None).is_err() {
            return ClipboardReadResult { ok: false, text: None };
        }
        // Empty clipboard or non-text clipboard (e.g. screenshot) is valid — don't fall back to WebView2 permission prompt.
        if IsClipboardFormatAvailable(CF_UNICODETEXT).is_err() {
            let _ = CloseClipboard();
            return ClipboardReadResult { ok: true, text: None };
        }
        let result = (|| -> Option<String> {
            let handle = GetClipboardData(CF_UNICODETEXT).ok()?;
            let hglobal = HGLOBAL(handle.0);
            let max_bytes = GlobalSize(hglobal);
            if max_bytes < 2 {
                return None;
            }
            let ptr = GlobalLock(hglobal) as *const u16;
            if ptr.is_null() {
                return None;
            }
            let max_units = (max_bytes / 2).min(4096);
            let slice = std::slice::from_raw_parts(ptr, max_units);
            let len = slice.iter().position(|&c| c == 0).unwrap_or(slice.len());
            let text = String::from_utf16_lossy(&slice[..len]);
            let _ = GlobalUnlock(hglobal);
            let trimmed = text.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_owned())
            }
        })();
        let _ = CloseClipboard();
        ClipboardReadResult { ok: true, text: result }
    }
}

#[cfg(not(windows))]
pub fn read_windows_clipboard_text() -> ClipboardReadResult {
    ClipboardReadResult { ok: false, text: None }
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InitialWizardState {
    pub detected_locale: String,
    pub audio_muted: bool,
    pub setup_version: String,
    pub default_api_base: String,
    pub default_port_repo: String,
    pub default_port_dir: String,
    pub is_port_installed: bool,
    pub default_game_data_dir: String,
    pub default_manifest_url: String,
    pub has_cached_activation: bool,
    pub cached_code_prefix: Option<String>,
    pub cached_activated_at: Option<String>,
    pub cached_release_repo: Option<String>,
    pub cached_release_min_version: Option<String>,
    pub offline_bundle: OfflineBundleInfo,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ManifestPreview {
    pub game_id: String,
    pub data_version: String,
    pub total_bytes: u64,
    pub min_client_version: String,
    pub update_required: bool,
    pub file_count: usize,
    pub critical_count: usize,
    pub optional_count: usize,
    pub roots_hash: String,
    pub mirror_hosts: Vec<String>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExistingFolderResult {
    pub ok: bool,
    pub cancelled: bool,
    pub path: String,
    pub verified: Option<VerifyRepairReport>,
    pub message_en: String,
    pub message_ar: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warning_en: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warning_ar: Option<String>,
    #[serde(default)]
    pub drive_kind: String,
}

fn drive_hdd_warning(path: &Path) -> (String, Option<String>, Option<String>) {
    use crate::preflight::{DriveMediaKind, DriveMediaProvider, OsSystemProvider};
    let kind = OsSystemProvider.drive_media_kind(path);
    let kind_str = kind.as_str().to_owned();
    if kind == DriveMediaKind::Hdd {
        (
            kind_str,
            Some("This existing game folder is on a mechanical HDD. The game will still open, but moving it to an SSD is strongly recommended for smooth loading and streaming.".to_owned()),
            Some("مجلد اللعبة الحالي يقع على قرص HDD عادي. ستعمل اللعبة، لكن ننصح بشدة بنقلها إلى قرص SSD للحصول على تحميل وأداء أفضل بكثير.".to_owned()),
        )
    } else {
        (kind_str, None, None)
    }
}

fn paused_existing_folder_result(path: &str) -> ExistingFolderResult {
    ExistingFolderResult {
        ok: false,
        cancelled: true,
        path: path.to_owned(),
        verified: None,
        message_en: "Folder check paused cleanly. Click 'Use This Folder' again when you're ready."
            .to_owned(),
        message_ar: "تم إيقاف فحص المجلد مؤقتاً. اضغط «اعتماد هذا المجلد» مجدداً عندما تكون جاهزاً."
            .to_owned(),
        warning_en: None,
        warning_ar: None,
        drive_kind: String::new(),
    }
}

fn config_save_error_result(path: &str, err: &anyhow::Error) -> ExistingFolderResult {
    ExistingFolderResult {
        ok: false,
        cancelled: false,
        path: path.to_owned(),
        verified: None,
        message_en: format!(
            "Could not save your game folder settings ({err}). Make sure DukkanGames Port is closed and try again."
        ),
        message_ar:
            "تعذر حفظ إعدادات مجلد اللعبة. تأكد من إغلاق مشغّل دكّان الألعاب بورت ثم حاول مجدداً."
                .to_owned(),
        warning_en: None,
        warning_ar: None,
        drive_kind: String::new(),
    }
}

pub async fn wait_for_cancel(cancel_flag: Option<&AtomicBool>) {
    match cancel_flag {
        Some(flag) => {
            while !flag.load(Ordering::SeqCst) {
                tokio::time::sleep(Duration::from_millis(40)).await;
            }
        }
        None => std::future::pending::<()>().await,
    }
}

#[allow(clippy::too_many_arguments)]
pub async fn evaluate_existing_folder<F>(
    client: &Client,
    target_dir: &str,
    manifest_url: Option<&str>,
    public_key: &[u8; 32],
    config_path: &Path,
    fs_checker: &dyn FilesystemChecker,
    cfg: &DownloaderConfig,
    cancel_flag: Option<&AtomicBool>,
    on_progress: F,
) -> ExistingFolderResult
where
    F: FnMut(DownloadProgressEvent),
{
    let trimmed = target_dir.trim();
    if cancel_flag.is_some_and(|c| c.load(Ordering::SeqCst)) {
        return paused_existing_folder_result(trimmed);
    }
    let path = PathBuf::from(trimmed);
    if !path.is_dir() {
        return ExistingFolderResult {
            ok: false,
            cancelled: false,
            path: target_dir.to_owned(),
            verified: None,
            message_en: "That folder does not exist. Click 'Browse' and pick the folder with your game files.".to_owned(),
            message_ar: "المجلد غير موجود. اضغط «اختيار» وحدد المجلد الذي يحتوي على ملفات اللعبة.".to_owned(),
            warning_en: None,
            warning_ar: None,
            drive_kind: String::new(),
        };
    }

    let mut entries = match std::fs::read_dir(&path) {
        Ok(it) => it,
        Err(err) => {
            return ExistingFolderResult {
                ok: false,
                cancelled: false,
                path: target_dir.to_owned(),
                verified: None,
                message_en: format!(
                    "Could not read that folder ({err}). Pick a normal folder you have permission to open."
                ),
                message_ar: "تعذر قراءة هذا المجلد. اختر مجلداً عادياً لديك صلاحية فتحه.".to_owned(),
                warning_en: None,
                warning_ar: None,
                drive_kind: String::new(),
            };
        }
    };
    if entries.next().is_none() {
        return ExistingFolderResult {
            ok: false,
            cancelled: false,
            path: target_dir.to_owned(),
            verified: None,
            message_en: "This folder is empty! Please pick the folder that already has your game files inside it.".to_owned(),
            message_ar: "هذا المجلد فارغ! يرجى اختيار المجلد الذي يحتوي بالفعل على ملفات اللعبة.".to_owned(),
            warning_en: None,
            warning_ar: None,
            drive_kind: String::new(),
        };
    }

    if let Ok(fs_name) = fs_checker.filesystem_name(&path)
        && is_fat32_or_fat(&fs_name)
    {
        return ExistingFolderResult {
            ok: false,
            cancelled: false,
            path: target_dir.to_owned(),
            verified: None,
            message_en: "This folder is on a FAT32 drive (4 GB file limit). Move your game folder to a normal NTFS drive (like C: or D:).".to_owned(),
            message_ar: "هذا المجلد على قرص FAT32 ولا يدعم الملفات الكبيرة. انقل المجلد إلى قرص NTFS عادي (مثل C أو D).".to_owned(),
            warning_en: None,
            warning_ar: None,
            drive_kind: String::new(),
        };
    }

    let (drive_kind, warning_en, warning_ar) = drive_hdd_warning(&path);

    if let Some(url) = manifest_url.map(str::trim).filter(|s| !s.is_empty()) {
        let fetched = tokio::select! {
            biased;
            _ = wait_for_cancel(cancel_flag) => {
                return paused_existing_folder_result(trimmed);
            }
            res = fetch_verified_manifest_with_timeout(client, url, public_key, Duration::from_secs(4)) => res,
        };
        if cancel_flag.is_some_and(|c| c.load(Ordering::SeqCst)) {
            return paused_existing_folder_result(trimmed);
        }
        match fetched {
            Ok(manifest) => {
                return match verify_and_repair(
                    client,
                    &manifest,
                    public_key,
                    &path,
                    cfg,
                    false,
                    cancel_flag,
                    on_progress,
                )
                .await
                {
                    Ok(rep) if rep.cancelled => ExistingFolderResult {
                        ok: false,
                        cancelled: true,
                        path: trimmed.to_owned(),
                        message_en: rep.message_en.clone(),
                        message_ar: rep.message_ar.clone(),
                        verified: Some(rep),
                        warning_en: None,
                        warning_ar: None,
                        drive_kind: drive_kind.clone(),
                    },
                    Ok(rep) if rep.update_required => ExistingFolderResult {
                        ok: false,
                        cancelled: false,
                        path: trimmed.to_owned(),
                        message_en: rep.message_en.clone(),
                        message_ar: rep.message_ar.clone(),
                        verified: Some(rep),
                        warning_en: warning_en.clone(),
                        warning_ar: warning_ar.clone(),
                        drive_kind: drive_kind.clone(),
                    },
                    Ok(rep) if rep.ok => {
                        if let Err(err) = save_port_config(config_path, None, Some(trimmed)) {
                            return config_save_error_result(trimmed, &err);
                        }
                        ExistingFolderResult {
                            ok: true,
                            cancelled: false,
                            path: trimmed.to_owned(),
                            message_en: rep.message_en.clone(),
                            message_ar: rep.message_ar.clone(),
                            verified: Some(rep),
                            warning_en: warning_en.clone(),
                            warning_ar: warning_ar.clone(),
                            drive_kind: drive_kind.clone(),
                        }
                    }
                    Ok(rep) => ExistingFolderResult {
                        ok: false,
                        cancelled: false,
                        path: trimmed.to_owned(),
                        message_en: if rep.verified_ok > 0 {
                            format!(
                                "This folder is missing {} expected game file(s) ({} matched). Pick the exact game folder, or use 'Verify / Repair Files' to download what's missing.",
                                rep.missing_unrepaired, rep.verified_ok
                            )
                        } else {
                            format!(
                                "This folder does not contain matching game files ({} missing). Pick the exact folder that already holds your game data, or use Full Download instead.",
                                rep.missing_unrepaired
                            )
                        },
                        message_ar: if rep.verified_ok > 0 {
                            format!(
                                "هذا المجلد ينقصه {} ملفات من اللعبة ({} مطابقة). اختر مجلد اللعبة الصحيح، أو استخدم «فحص وإصلاح الملفات» لتحميل الملفات الناقصة.",
                                rep.missing_unrepaired, rep.verified_ok
                            )
                        } else {
                            "هذا المجلد لا يحتوي على ملفات اللعبة المطابقة. اختر المجلد الصحيح الذي يحتوي على ملفات اللعبة، أو ارجع للتحميل الكامل.".to_owned()
                        },
                        verified: Some(rep),
                        warning_en: warning_en.clone(),
                        warning_ar: warning_ar.clone(),
                        drive_kind: drive_kind.clone(),
                    },
                    Err(err) => ExistingFolderResult {
                        ok: false,
                        cancelled: false,
                        path: trimmed.to_owned(),
                        verified: None,
                        message_en: format!(
                            "Could not verify the files in that folder ({err}). Make sure the drive is connected and no other program is locking the files, then try again."
                        ),
                        message_ar: "تعذر فحص الملفات داخل هذا المجلد. تأكد أن القرص متصل ولا يوجد برنامج آخر يستخدم الملفات، ثم حاول مجدداً.".to_owned(),
                        warning_en: warning_en.clone(),
                        warning_ar: warning_ar.clone(),
                        drive_kind: drive_kind.clone(),
                    },
                };
            }
            Err(err) => {
                let msg = err.to_string();
                let is_security_or_validation = msg.contains("Invalid manifest")
                    || msg.contains("Unsupported manifest")
                    || msg.contains("signature")
                    || msg.contains("Ed25519")
                    || msg.contains("Manifest URL must use HTTPS");
                if is_security_or_validation {
                    return ExistingFolderResult {
                        ok: false,
                        cancelled: false,
                        path: trimmed.to_owned(),
                        verified: None,
                        message_en: "Could not validate the official file manifest signature or URL. Please try again later or contact support.".to_owned(),
                        message_ar: "تعذر التحقق من توقيع قائمة الملفات الرسمية أو صحتها. يرجى المحاولة لاحقاً أو التواصل مع الدعم.".to_owned(),
                        warning_en: None,
                        warning_ar: None,
                        drive_kind: drive_kind.clone(),
                    };
                }
            }
        }
    }

    if cancel_flag.is_some_and(|c| c.load(Ordering::SeqCst)) {
        return paused_existing_folder_result(trimmed);
    }

    // Offline fallback ONLY when manifest server is unreachable: save non-empty NTFS folder cleanly.
    if let Err(err) = save_port_config(config_path, None, Some(trimmed)) {
        return config_save_error_result(trimmed, &err);
    }
    ExistingFolderResult {
        ok: true,
        cancelled: false,
        path: trimmed.to_owned(),
        verified: None,
        message_en: "Game folder saved! Offline mode — files were not verified online because the update server could not be reached."
            .to_owned(),
        message_ar: "تم حفظ مجلد اللعبة! (لم يتم الفحص عبر الإنترنت لتعذر الوصول للخادم حالياً) — يمكنك المتابعة وتشغيل دكّان الألعاب بورت.".to_owned(),
        warning_en,
        warning_ar,
        drive_kind,
    }
}

#[cfg(windows)]
pub fn detect_windows_locale() -> String {
    use windows::{
        Win32::Foundation::ERROR_SUCCESS,
        Win32::System::Registry::{HKEY, HKEY_CURRENT_USER, KEY_READ, REG_VALUE_TYPE, RegCloseKey, RegOpenKeyExW, RegQueryValueExW},
        core::w,
    };

    unsafe {
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            w!("Control Panel\\International"),
            Some(0),
            KEY_READ,
            &mut hkey,
        ) == ERROR_SUCCESS
        {
            let mut buf = vec![0u8; 128];
            let mut size = buf.len() as u32;
            let mut rtype = REG_VALUE_TYPE::default();
            if RegQueryValueExW(
                hkey,
                w!("LocaleName"),
                None,
                Some(&mut rtype),
                Some(buf.as_mut_ptr()),
                Some(&mut size),
            ) == ERROR_SUCCESS
            {
                let _ = RegCloseKey(hkey);
                let units: Vec<u16> = buf[..size as usize]
                    .chunks_exact(2)
                    .map(|c| u16::from_le_bytes([c[0], c[1]]))
                    .collect();
                let name = String::from_utf16_lossy(&units)
                    .trim_end_matches('\0')
                    .to_ascii_lowercase();
                if name.starts_with("ar") {
                    return "ar".to_owned();
                }
                if !name.is_empty() {
                    return "en".to_owned();
                }
            } else {
                let _ = RegCloseKey(hkey);
            }
        }
    }
    "en".to_owned()
}

#[cfg(not(windows))]
pub fn detect_windows_locale() -> String {
    "en".to_owned()
}

pub fn exe_directory() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
        .unwrap_or_else(|| PathBuf::from("."))
}

pub fn resolve_initial_locale_and_game_dir(
    config_path: &Path,
    _legacy_path: &Path,
    os_locale: String,
    fallback_game_dir: PathBuf,
) -> (String, PathBuf) {
    let mut detected_locale = os_locale;
    let mut game_dir = fallback_game_dir;
    if let Some(saved) = load_saved_port_config_primary(config_path) {
        detected_locale = saved.language;
        if !saved.game_path.is_empty() {
            let candidate = PathBuf::from(&saved.game_path);
            if candidate.is_dir() {
                game_dir = candidate;
            }
        }
    }
    (detected_locale, game_dir)
}

pub fn build_initial_wizard_state() -> InitialWizardState {
    let config_path = default_port_config_path();
    let saved_cfg = load_saved_port_config_primary(&config_path);
    let audio_muted = saved_cfg.as_ref().is_some_and(|c| c.audio_muted);
    let drives = list_fixed_drives(225 * 1024 * 1024 * 1024);
    let default_drive = drives
        .iter()
        .find(|d| d.recommended)
        .or_else(|| drives.iter().find(|d| d.is_ssd))
        .or_else(|| drives.first());
    let default_drive_game = default_drive
        .map(|d| PathBuf::from(&d.game_dir))
        .unwrap_or_else(default_game_data_dir);
    let default_drive_port = default_drive
        .map(|d| PathBuf::from(&d.port_dir))
        .unwrap_or_else(default_port_install_dir);

    let (detected_locale, initial_game_data_dir) = resolve_initial_locale_and_game_dir(
        &config_path,
        &config_path,
        detect_windows_locale(),
        default_drive_game,
    );
    let (_, _, computed_port_dir) = derive_gta6_layout(&initial_game_data_dir.to_string_lossy());
    let port_dir = if !computed_port_dir.is_empty() {
        PathBuf::from(computed_port_dir)
    } else {
        default_drive_port
    };

    let (cached, legacy_prefix) = collect_fingerprint()
        .ok()
        .map(|fp| {
            let extras = crate::activation::legacy_receipt_candidates();
            crate::activation::resolve_verified_activation_with_extras(
                &default_activation_cache_path(),
                &default_port_receipt_path(),
                &extras,
                &fp.machine_hash,
                DEFAULT_PORT_REPO,
            )
        })
        .unwrap_or((None, None));

    let offline_bundle = detect_offline_bundle(&exe_directory(), MANIFEST_PUBLIC_KEY);
    let is_port_installed = detect_installed_port(&port_dir).is_some();

    InitialWizardState {
        detected_locale,
        audio_muted,
        setup_version: SETUP_VERSION.to_owned(),
        default_api_base: DEFAULT_API_BASE.to_owned(),
        default_port_repo: DEFAULT_PORT_REPO.to_owned(),
        default_port_dir: port_dir.to_string_lossy().into_owned(),
        is_port_installed,
        default_game_data_dir: initial_game_data_dir.to_string_lossy().into_owned(),
        default_manifest_url: "https://cdn.dukkangames.com/data/data-manifest.json".to_owned(),
        has_cached_activation: cached.is_some(),
        cached_code_prefix: cached
            .as_ref()
            .map(|c| c.code_prefix.clone())
            .or(legacy_prefix),
        cached_activated_at: cached.as_ref().map(|c| c.activated_at.clone()),
        cached_release_repo: cached.as_ref().map(|c| {
            if c.release.repo.eq_ignore_ascii_case("Lhbsh12/dukkan-port") {
                DEFAULT_PORT_REPO.to_owned()
            } else {
                c.release.repo.clone()
            }
        }),
        cached_release_min_version: cached.as_ref().map(|c| c.release.min_version.clone()),
        offline_bundle,
    }
}
