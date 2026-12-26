use std::{
    path::{Component, Path, PathBuf},
    time::{Duration, Instant},
};

use anyhow::Result;
use futures_util::future::join_all;
use reqwest::Client;
use serde::Serialize;

pub const VC_REDIST_URL: &str = "https://aka.ms/vs/17/release/vc_redist.x64.exe";
pub const NVIDIA_DRIVER_DOWNLOAD_URL: &str = "https://www.nvidia.com/en-us/geforce/drivers/";
pub const MIN_NVIDIA_DRIVER: (u32, u32) = (572, 16);
pub const MAX_DISK_HEADROOM_BYTES: u64 = 24 * 1024 * 1024 * 1024; // 24 GiB cap
pub const RESUME_MIN_DISK_HEADROOM_BYTES: u64 = 12 * 1024 * 1024 * 1024; // 12 GiB floor for Cohort D resume
pub const GIB_BYTES: u64 = 1024 * 1024 * 1024;
pub const CACHE_V08_RESERVE_BYTES: u64 = 6 * GIB_BYTES;
pub const PORT_DIR_RESERVE_BYTES: u64 = 2 * GIB_BYTES;
pub const EXTRA_INSTALL_RESERVE_BYTES: u64 = CACHE_V08_RESERVE_BYTES + PORT_DIR_RESERVE_BYTES; // 8 GiB
const MAX_VCPP_DOWNLOAD_BYTES: u64 = 64 * 1024 * 1024;

pub fn extra_install_reserve_for_size(total_bytes: u64) -> u64 {
    if total_bytes >= GIB_BYTES {
        EXTRA_INSTALL_RESERVE_BYTES
    } else {
        0
    }
}

pub trait FilesystemChecker: Send + Sync {
    fn filesystem_name(&self, path: &Path) -> Result<String>;
}

pub trait DiskSpaceProvider: Send + Sync {
    fn available_bytes(&self, path: &Path) -> Result<u64>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum DriveMediaKind {
    Ssd,
    Hdd,
    Unknown,
}

impl DriveMediaKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ssd => "ssd",
            Self::Hdd => "hdd",
            Self::Unknown => "unknown",
        }
    }

    pub fn is_ssd(self) -> bool {
        self == Self::Ssd
    }
}

pub trait DriveMediaProvider: Send + Sync {
    fn drive_media_kind(&self, path: &Path) -> DriveMediaKind;
    fn has_any_ssd(&self) -> bool;
}

pub struct OsSystemProvider;

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MirrorProbeResult {
    pub host: String,
    pub probe_url: String,
    pub reachable: bool,
    pub status_code: Option<u16>,
    pub latency_ms: u64,
    pub detail: String,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckItem {
    pub id: String,
    pub level: String, // "green" | "yellow" | "red"
    pub title_en: String,
    pub title_ar: String,
    pub detail_en: String,
    pub detail_ar: String,
    pub action_url: Option<String>,
    pub action_label_en: Option<String>,
    pub action_label_ar: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub action_kind: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VcppInstallResult {
    pub ok: bool,
    pub cancelled: bool,
    pub reboot_recommended: bool,
    pub message_en: String,
    pub message_ar: String,
}

pub fn is_trusted_vcpp_host(host: &str) -> bool {
    let lower = host.trim().trim_end_matches('.').to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "aka.ms" | "download.visualstudio.microsoft.com" | "download.microsoft.com" | "go.microsoft.com"
    ) || lower.ends_with(".download.visualstudio.microsoft.com")
        || lower.ends_with(".download.microsoft.com")
}

pub fn classify_vcpp_exit_code(code: i32) -> VcppInstallResult {
    match code {
        0 => VcppInstallResult {
            ok: true,
            cancelled: false,
            reboot_recommended: false,
            message_en: "Microsoft Visual C++ Runtime installed successfully!".to_owned(),
            message_ar: "تم تثبيت حزمة التشغيل (Microsoft Visual C++) بنجاح!".to_owned(),
        },
        3010 => VcppInstallResult {
            ok: true,
            cancelled: false,
            reboot_recommended: true,
            message_en: "Microsoft Visual C++ Runtime installed! Restarting your PC later is recommended if a game doesn't open."
                .to_owned(),
            message_ar: "تم تثبيت حزمة التشغيل (Microsoft Visual C++)! يُنصح بإعادة تشغيل الجهاز لاحقاً إذا لم تفتح اللعبة."
                .to_owned(),
        },
        1638 => VcppInstallResult {
            ok: true,
            cancelled: false,
            reboot_recommended: false,
            message_en: "A newer Microsoft Visual C++ Runtime is already installed on your PC."
                .to_owned(),
            message_ar: "يوجد بالفعل إصدار أحدث من حزمة تشغيل (Microsoft Visual C++) على جهازك."
                .to_owned(),
        },
        1602 | 1223 => VcppInstallResult {
            ok: false,
            cancelled: true,
            reboot_recommended: false,
            message_en: "Installation was cancelled. You can click the Install button again anytime."
                .to_owned(),
            message_ar: "تم إلغاء التثبيت. يمكنك الضغط على زر التثبيت مجدداً في أي وقت.".to_owned(),
        },
        other => VcppInstallResult {
            ok: false,
            cancelled: false,
            reboot_recommended: false,
            message_en: format!(
                "Microsoft installer exited with code {other}. Try clicking 'Or download in browser' below and running vc_redist.x64.exe manually."
            ),
            message_ar: format!(
                "انتهى مثبّت Microsoft بالرمز ({other}). جرّب خيار «التحميل عبر المتصفح» بالأسفل وشغّل الملف يدوياً."
            ),
        },
    }
}

pub async fn download_and_install_vcpp() -> Result<VcppInstallResult> {
    use anyhow::{anyhow, ensure};
    use futures_util::StreamExt;
    use std::io::Write;

    let setup_ver = crate::installer::SETUP_VERSION;
    let client = Client::builder()
        .user_agent(format!("DukkanGamesLauncher/{setup_ver}"))
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(180))
        .redirect(reqwest::redirect::Policy::custom(|attempt| {
            if attempt.previous().len() >= 6 {
                return attempt.stop();
            }
            let url = attempt.url();
            if url.scheme() == "https" && url.host_str().is_some_and(is_trusted_vcpp_host) {
                attempt.follow()
            } else {
                attempt.stop()
            }
        }))
        .build()?;

    let resp = client
        .get(VC_REDIST_URL)
        .send()
        .await?
        .error_for_status()?;
    ensure!(
        resp.url().scheme() == "https" && resp.url().host_str().is_some_and(is_trusted_vcpp_host),
        "Refusing Microsoft Visual C++ download from untrusted host: {}",
        resp.url()
    );
    if let Some(len) = resp.content_length() {
        ensure!(
            len <= MAX_VCPP_DOWNLOAD_BYTES,
            "vc_redist.x64.exe exceeds size limit ({len} bytes)"
        );
    }

    let ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let temp_path = std::env::temp_dir().join(format!(
        "dukkan-vc_redist-x64-{}-{ms}.exe",
        std::process::id()
    ));

    struct TempCleanup(PathBuf);
    impl Drop for TempCleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }
    let _cleanup = TempCleanup(temp_path.clone());

    {
        let mut file = std::fs::File::create(&temp_path)?;
        let mut total: u64 = 0;
        let mut magic = [0u8; 2];
        let mut magic_len = 0usize;
        let mut stream = resp.bytes_stream();
        while let Some(chunk_res) = tokio::time::timeout(Duration::from_secs(30), stream.next())
            .await
            .map_err(|_| anyhow!("Timed out while downloading vc_redist.x64.exe"))?
        {
            let chunk = chunk_res?;
            total = total.saturating_add(chunk.len() as u64);
            ensure!(
                total <= MAX_VCPP_DOWNLOAD_BYTES,
                "vc_redist.x64.exe exceeded maximum allowed size"
            );
            for &b in chunk.iter() {
                if magic_len < 2 {
                    magic[magic_len] = b;
                    magic_len += 1;
                } else {
                    break;
                }
            }
            file.write_all(&chunk)?;
        }
        file.flush()?;
        ensure!(
            magic_len == 2 && &magic == b"MZ",
            "Downloaded file from Microsoft is not a valid Windows executable"
        );
    }

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        use std::process::Command;

        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let path_for_sig = temp_path.clone();
        let path_for_run = temp_path.clone();
        tokio::task::spawn_blocking(move || -> Result<VcppInstallResult> {
            let verify_script = concat!(
                "$ErrorActionPreference='Stop';",
                "$sig = Get-AuthenticodeSignature -LiteralPath $env:DKN_VCREDIST;",
                "$subj = [string]$sig.SignerCertificate.Subject;",
                "if ($sig.Status -ne 'Valid' -or $subj -notmatch 'Microsoft Corporation') {",
                "  Write-Output ('INVALID:' + $sig.Status + ':' + $subj);",
                "  exit 2",
                "}",
                "Write-Output 'VALID'"
            );
            let verify_out = Command::new("powershell.exe")
                .args([
                    "-NoProfile",
                    "-NonInteractive",
                    "-WindowStyle",
                    "Hidden",
                    "-Command",
                    verify_script,
                ])
                .env("DKN_VCREDIST", &path_for_sig)
                .creation_flags(CREATE_NO_WINDOW)
                .output()?;
            let stdout = String::from_utf8_lossy(&verify_out.stdout);
            ensure!(
                verify_out.status.success() && stdout.trim() == "VALID",
                "Downloaded vc_redist.x64.exe failed Microsoft Authenticode signature verification"
            );

            let run_script = concat!(
                "$ErrorActionPreference='Stop';",
                "try {",
                "  $p = Start-Process -FilePath $env:DKN_VCREDIST -ArgumentList '/install','/passive','/norestart' -Verb RunAs -Wait -PassThru;",
                "  Write-Output ('EXIT:' + $p.ExitCode);",
                "} catch {",
                "  $ex = $_.Exception;",
                "  $code = $null;",
                "  if ($ex -and $ex.PSObject.Properties['NativeErrorCode']) { $code = $ex.NativeErrorCode }",
                "  elseif ($ex -and $ex.InnerException -and $ex.InnerException.PSObject.Properties['NativeErrorCode']) { $code = $ex.InnerException.NativeErrorCode };",
                "  if ($code -eq 1223) { Write-Output 'EXIT:1223' } else { throw }",
                "}"
            );
            let run_out = Command::new("powershell.exe")
                .args([
                    "-NoProfile",
                    "-NonInteractive",
                    "-WindowStyle",
                    "Hidden",
                    "-Command",
                    run_script,
                ])
                .env("DKN_VCREDIST", &path_for_run)
                .creation_flags(CREATE_NO_WINDOW)
                .output()?;
            let run_stdout = String::from_utf8_lossy(&run_out.stdout);
            if let Some(code_str) = run_stdout
                .lines()
                .find_map(|l| l.trim().strip_prefix("EXIT:"))
                && let Ok(code) = code_str.trim().parse::<i32>()
            {
                return Ok(classify_vcpp_exit_code(code));
            }
            let err_text = String::from_utf8_lossy(&run_out.stderr).trim().to_owned();
            if err_text.to_ascii_lowercase().contains("canceled by the user") || err_text.contains("1223") {
                return Ok(classify_vcpp_exit_code(1223));
            }
            Ok(classify_vcpp_exit_code(-1))
        })
        .await?
    }

    #[cfg(not(windows))]
    {
        Ok(VcppInstallResult {
            ok: false,
            cancelled: false,
            reboot_recommended: false,
            message_en: "Microsoft Visual C++ Runtime installation is only supported on Windows.".to_owned(),
            message_ar: "تثبيت حزمة Microsoft Visual C++ مدعوم على نظام ويندوز فقط.".to_owned(),
        })
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DriveInfo {
    pub letter: String,
    pub root_path: String,
    pub label: String,
    pub filesystem: String,
    pub free_bytes: u64,
    pub total_bytes: u64,
    pub is_ntfs: bool,
    pub is_ssd: bool,
    pub drive_kind: String,
    pub enough_space: bool,
    pub recommended: bool,
    pub has_existing_game: bool,
    pub gta_root: String,
    pub game_dir: String,
    pub port_dir: String,
}

/// Normalizes a chosen drive root or base folder into `<Base>\GTA 6\Game Files` and
/// `<Base>\GTA 6\DukkanGames Port`, strictly preventing `GTA 6\GTA 6` double nesting.
pub fn derive_gta6_layout(selected: &str) -> (String, String, String) {
    let trimmed = selected.trim().trim_end_matches(['\\', '/']);
    let normalized = if trimmed.len() == 2 && trimmed.as_bytes()[1] == b':' {
        format!("{trimmed}\\")
    } else if trimmed.is_empty() {
        "C:\\".to_owned()
    } else {
        trimmed.to_owned()
    };
    let lower = normalized.replace('/', "\\").to_ascii_lowercase();
    let root_no_slash = normalized.replace('/', "\\").trim_end_matches('\\').to_owned();
    let gta_root = if lower.ends_with("\\game files")
        || lower.ends_with("\\dukkangames port")
        || lower.ends_with("\\dukkangames engine")
    {
        Path::new(&root_no_slash)
            .parent()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|| format!("{root_no_slash}\\GTA 6"))
    } else if lower.ends_with("\\gta 6") || lower.ends_with("\\gta6") {
        root_no_slash
    } else {
        format!("{root_no_slash}\\GTA 6")
    };
    let game_dir = format!("{gta_root}\\Game Files");
    let port_dir = format!("{gta_root}\\DukkanGames Port");
    (gta_root, game_dir, port_dir)
}

/// Derives the dedicated v3 engine + shader-cache subfolder outside `Game Files`
/// and inside `<GTA 6 Main Folder>`: `<gta_root>\DukkanGames Engine` and
/// `<gta_root>\DukkanGames Engine\cache-v08`.
pub fn derive_engine_and_cache_dirs(gta_root: &str) -> (String, String) {
    let clean = gta_root.trim().replace('/', "\\").trim_end_matches('\\').to_owned();
    let engine_dir = format!("{clean}\\{}", crate::config::ENGINE_SUBDIR_NAME);
    let cache_dir = format!("{engine_dir}\\cache-v08");
    (engine_dir, cache_dir)
}

#[cfg(windows)]
pub fn list_fixed_drives(required_bytes: u64) -> Vec<DriveInfo> {
    use std::os::windows::ffi::OsStrExt;
    use windows::{
        Win32::Storage::FileSystem::{
            GetDiskFreeSpaceExW, GetDriveTypeW, GetLogicalDrives, GetVolumeInformationW,
        },
        core::PCWSTR,
    };

    const DRIVE_REMOVABLE_VAL: u32 = 2;
    const DRIVE_FIXED_VAL: u32 = 3;
    let mask = unsafe { GetLogicalDrives() };
    let sys_drive = std::env::var("SystemDrive")
        .unwrap_or_else(|_| "C:".to_owned())
        .chars()
        .next()
        .map(|c| c.to_ascii_uppercase())
        .unwrap_or('C');

    let mut drives = Vec::new();
    for i in 0..26u32 {
        if (mask & (1 << i)) == 0 {
            continue;
        }
        let letter_char = (b'A' + (i as u8)) as char;
        let root_path = format!("{letter_char}:\\");
        let wide_root: Vec<u16> = Path::new(&root_path)
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let dtype = unsafe { GetDriveTypeW(PCWSTR(wide_root.as_ptr())) };
        if dtype != DRIVE_FIXED_VAL && dtype != DRIVE_REMOVABLE_VAL {
            continue;
        }
        let is_removable = dtype == DRIVE_REMOVABLE_VAL;
        let mut avail = 0u64;
        let mut total = 0u64;
        if unsafe { GetDiskFreeSpaceExW(PCWSTR(wide_root.as_ptr()), Some(&mut avail), Some(&mut total), None) }.is_err() {
            continue;
        }
        let mut vol_buf = vec![0u16; 128];
        let mut fs_buf = vec![0u16; 64];
        let mut label = String::new();
        let mut filesystem = "NTFS".to_owned();
        if unsafe {
            GetVolumeInformationW(
                PCWSTR(wide_root.as_ptr()),
                Some(&mut vol_buf),
                None,
                None,
                None,
                Some(&mut fs_buf),
            )
        }
        .is_ok()
        {
            label = String::from_utf16_lossy(&vol_buf)
                .trim_end_matches('\0')
                .trim()
                .to_owned();
            let fs_str = String::from_utf16_lossy(&fs_buf)
                .trim_end_matches('\0')
                .trim()
                .to_owned();
            if !fs_str.is_empty() {
                filesystem = fs_str;
            }
        }
        let is_ntfs = !is_fat32_or_fat(&filesystem);
        let media_kind = detect_drive_letter_media_kind(letter_char);
        let is_ssd = media_kind.is_ssd();
        if is_removable && !is_ssd {
            continue;
        }
        let needed = required_space_with_headroom(required_bytes);
        let (gta_root, game_dir, port_dir) = derive_gta6_layout(&root_path);
        let has_existing_game = Path::new(&game_dir).join("game_scarlett_master.exe").is_file();
        let enough_space = has_existing_game || needed == 0 || avail >= needed;

        drives.push(DriveInfo {
            letter: format!("{letter_char}:"),
            root_path,
            label,
            filesystem,
            free_bytes: avail,
            total_bytes: total,
            is_ntfs,
            is_ssd,
            drive_kind: media_kind.as_str().to_owned(),
            enough_space,
            recommended: false,
            has_existing_game,
            gta_root,
            game_dir,
            port_dir,
        });
    }

    // SSDs strictly come first; HDDs are never recommended or auto-selected.
    drives.sort_by_key(|d| (!d.is_ssd, d.drive_kind == "hdd", d.letter.clone()));

    let best_idx = drives
        .iter()
        .enumerate()
        .filter(|(_, d)| d.is_ntfs && d.is_ssd && d.enough_space)
        .max_by_key(|(_, d)| {
            let existing_bonus = if d.has_existing_game { 2u8 } else { 0u8 };
            let non_sys = if !d.letter.starts_with(sys_drive) { 1u8 } else { 0u8 };
            (existing_bonus, non_sys, d.free_bytes)
        })
        .map(|(idx, _)| idx);
    if let Some(idx) = best_idx {
        drives[idx].recommended = true;
    }
    drives
}

#[cfg(not(windows))]
pub fn list_fixed_drives(_required_bytes: u64) -> Vec<DriveInfo> {
    Vec::new()
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PreflightReport {
    pub can_proceed: bool,
    pub os_summary: String,
    pub gpu_summary: String,
    pub filesystem: String,
    pub available_bytes: u64,
    pub required_bytes: u64,
    pub remaining_needed_bytes: u64,
    pub checks: Vec<CheckItem>,
    pub mirrors: Vec<MirrorProbeResult>,
}

pub fn required_space_with_headroom_cap(total_bytes: u64, headroom_cap_bytes: u64) -> u64 {
    total_bytes
        .saturating_add(total_bytes.div_ceil(10).min(headroom_cap_bytes))
        .saturating_add(extra_install_reserve_for_size(total_bytes))
}

pub fn required_space_with_headroom(total_bytes: u64) -> u64 {
    required_space_with_headroom_cap(total_bytes, MAX_DISK_HEADROOM_BYTES)
}

pub fn remaining_space_needed_with_cap(
    total_bytes: u64,
    already_on_disk_bytes: u64,
    headroom_cap_bytes: u64,
) -> u64 {
    required_space_with_headroom_cap(total_bytes, headroom_cap_bytes)
        .saturating_sub(already_on_disk_bytes)
}

pub fn remaining_space_needed(total_bytes: u64, already_on_disk_bytes: u64) -> u64 {
    remaining_space_needed_with_cap(total_bytes, already_on_disk_bytes, MAX_DISK_HEADROOM_BYTES)
}

#[cfg(windows)]
fn detect_volume_media_kind(vol_path: &str) -> DriveMediaKind {
    use std::ffi::c_void;
    use std::mem::{size_of, zeroed};
    use std::os::windows::ffi::OsStrExt;
    use windows::{
        Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE},
        Win32::Storage::FileSystem::{
            CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
        },
        Win32::System::IO::DeviceIoControl,
        Win32::System::Ioctl::{
            DEVICE_SEEK_PENALTY_DESCRIPTOR, IOCTL_STORAGE_QUERY_PROPERTY,
            PropertyStandardQuery, STORAGE_DEVICE_DESCRIPTOR, STORAGE_PROPERTY_QUERY,
            StorageDeviceProperty, StorageDeviceSeekPenaltyProperty,
        },
        core::PCWSTR,
    };

    struct HandleGuard(HANDLE);
    impl Drop for HandleGuard {
        fn drop(&mut self) {
            if !self.0.is_invalid() {
                unsafe {
                    let _ = CloseHandle(self.0);
                }
            }
        }
    }

    let wide_vol: Vec<u16> = Path::new(vol_path)
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();

    if let Ok(handle) = unsafe {
        CreateFileW(
            PCWSTR(wide_vol.as_ptr()),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
            None,
        )
    } && handle != INVALID_HANDLE_VALUE
    {
        let _guard = HandleGuard(handle);

        // 1) Seek penalty check (false = SSD/NVMe, true = rotational HDD)
        let mut query: STORAGE_PROPERTY_QUERY = unsafe { zeroed() };
        query.PropertyId = StorageDeviceSeekPenaltyProperty;
        query.QueryType = PropertyStandardQuery;
        let mut seek_desc: DEVICE_SEEK_PENALTY_DESCRIPTOR = unsafe { zeroed() };
        let mut bytes_returned: u32 = 0;
        let seek_ok = unsafe {
            DeviceIoControl(
                handle,
                IOCTL_STORAGE_QUERY_PROPERTY,
                Some(&query as *const _ as *const c_void),
                size_of::<STORAGE_PROPERTY_QUERY>() as u32,
                Some(&mut seek_desc as *mut _ as *mut c_void),
                size_of::<DEVICE_SEEK_PENALTY_DESCRIPTOR>() as u32,
                Some(&mut bytes_returned),
                None,
            )
        };
        if seek_ok.is_ok() && bytes_returned >= size_of::<DEVICE_SEEK_PENALTY_DESCRIPTOR>() as u32 {
            let incur_raw: u8 = unsafe { *(&seek_desc.IncursSeekPenalty as *const _ as *const u8) };
            return if incur_raw != 0 {
                DriveMediaKind::Hdd
            } else {
                DriveMediaKind::Ssd
            };
        }

        // 2) BusType fallback for controllers reporting NVMe without seek-penalty descriptor
        query.PropertyId = StorageDeviceProperty;
        query.QueryType = PropertyStandardQuery;
        let mut buf = [0u8; 1024];
        let mut dev_returned: u32 = 0;
        let dev_ok = unsafe {
            DeviceIoControl(
                handle,
                IOCTL_STORAGE_QUERY_PROPERTY,
                Some(&query as *const _ as *const c_void),
                size_of::<STORAGE_PROPERTY_QUERY>() as u32,
                Some(buf.as_mut_ptr() as *mut c_void),
                buf.len() as u32,
                Some(&mut dev_returned),
                None,
            )
        };
        if dev_ok.is_ok() && dev_returned as usize >= size_of::<STORAGE_DEVICE_DESCRIPTOR>() {
            let desc = unsafe { &*(buf.as_ptr() as *const STORAGE_DEVICE_DESCRIPTOR) };
            // 17 == BusTypeNvme
            if desc.BusType.0 == 17 {
                return DriveMediaKind::Ssd;
            }
        }
    }
    DriveMediaKind::Unknown
}

#[cfg(windows)]
fn resolve_mount_point_volume_path(path: &Path) -> Option<String> {
    use std::os::windows::ffi::OsStrExt;
    use windows::{
        Win32::Storage::FileSystem::{GetVolumeNameForVolumeMountPointW, GetVolumePathNameW},
        core::PCWSTR,
    };

    let existing = find_existing_dir(path);
    let raw = existing.to_string_lossy();
    let stripped = raw.strip_prefix(r"\\?\").unwrap_or(&raw);
    let wide: Vec<u16> = Path::new(stripped)
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let mut mp_buf = vec![0u16; 512];
    if unsafe { GetVolumePathNameW(PCWSTR(wide.as_ptr()), &mut mp_buf) }.is_err() {
        return None;
    }
    let mp_len = mp_buf.iter().position(|&c| c == 0).unwrap_or(mp_buf.len());
    mp_buf.truncate(mp_len + 1);
    let mut vol_buf = vec![0u16; 256];
    if unsafe { GetVolumeNameForVolumeMountPointW(PCWSTR(mp_buf.as_ptr()), &mut vol_buf) }.is_err()
    {
        return None;
    }
    let vol_guid = String::from_utf16_lossy(&vol_buf)
        .trim_end_matches('\0')
        .trim_end_matches('\\')
        .to_owned();
    (!vol_guid.is_empty()).then_some(vol_guid)
}

#[cfg(windows)]
fn detect_drive_letter_media_kind_fallback(letter: char) -> DriveMediaKind {
    use std::os::windows::process::CommandExt;
    use std::process::Command;
    // 3) CIM MSFT_PhysicalDisk fallback for Storage Spaces / spanned volumes
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let letter_str = letter.to_string();
    if let Ok(out) = Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-WindowStyle",
            "Hidden",
            "-Command",
            "$ErrorActionPreference='SilentlyContinue'; $p=Get-Partition -DriveLetter $env:DKN_DRV; if($p){ ($p | Get-Disk | Get-PhysicalDisk | Select-Object -ExpandProperty MediaType) -join ',' }",
        ])
        .env("DKN_DRV", &letter_str)
        .creation_flags(CREATE_NO_WINDOW)
        .output()
    {
        let stdout = String::from_utf8_lossy(&out.stdout).to_ascii_uppercase();
        let tokens: Vec<&str> = stdout
            .split([',', '\r', '\n', ' ', '\t'])
            .filter(|t| !t.is_empty())
            .collect();
        // Check SSD/SCM BEFORE HDD so hybrid/tiered "SSD,HDD" pools report SSD.
        if tokens.iter().any(|t| *t == "SSD" || *t == "SCM") {
            return DriveMediaKind::Ssd;
        }
        if tokens.iter().any(|t| *t == "HDD") {
            return DriveMediaKind::Hdd;
        }
    }
    DriveMediaKind::Unknown
}

#[cfg(windows)]
fn detect_drive_letter_media_kind(letter: char) -> DriveMediaKind {
    let direct = detect_volume_media_kind(&format!(r"\\.\{letter}:"));
    if direct != DriveMediaKind::Unknown {
        return direct;
    }
    detect_drive_letter_media_kind_fallback(letter)
}

#[cfg(not(windows))]
fn detect_drive_letter_media_kind(_letter: char) -> DriveMediaKind {
    DriveMediaKind::Unknown
}

#[cfg(windows)]
impl DriveMediaProvider for OsSystemProvider {
    fn drive_media_kind(&self, path: &Path) -> DriveMediaKind {
        if !path.is_absolute() {
            return DriveMediaKind::Unknown;
        }
        // Resolve mount points / junctions first so volume-mounted SSDs or HDDs are accurate.
        if let Some(vol_guid) = resolve_mount_point_volume_path(path) {
            let kind = detect_volume_media_kind(&vol_guid);
            if kind != DriveMediaKind::Unknown {
                return kind;
            }
        }
        let Ok(root) = extract_volume_root(path) else {
            return DriveMediaKind::Unknown;
        };
        let raw = root.to_string_lossy();
        let clean = raw
            .strip_prefix(r"\\?\")
            .or_else(|| raw.strip_prefix(r"\\.\"))
            .unwrap_or(&raw);
        match clean.chars().next() {
            Some(ch) if ch.is_ascii_alphabetic() => {
                detect_drive_letter_media_kind(ch.to_ascii_uppercase())
            }
            _ => DriveMediaKind::Unknown,
        }
    }

    fn has_any_ssd(&self) -> bool {
        list_fixed_drives(0).iter().any(|d| d.is_ssd)
    }
}

pub fn assert_target_is_not_hdd_with(path: &Path, media: &dyn DriveMediaProvider) -> Result<()> {
    if !path.is_absolute() {
        anyhow::bail!("Target path must be an absolute path: {}", path.display());
    }
    if media.drive_media_kind(path) == DriveMediaKind::Hdd {
        anyhow::bail!(
            "GTA VI requires an SSD for new downloads. Selected path '{}' is on a mechanical HDD.",
            path.display()
        );
    }
    Ok(())
}

pub fn assert_target_is_not_hdd(path: &Path) -> Result<()> {
    assert_target_is_not_hdd_with(path, &OsSystemProvider)
}

#[cfg(not(windows))]
impl DriveMediaProvider for OsSystemProvider {
    fn drive_media_kind(&self, _path: &Path) -> DriveMediaKind {
        DriveMediaKind::Ssd
    }

    fn has_any_ssd(&self) -> bool {
        true
    }
}

pub fn validate_target_drive_media(kind: DriveMediaKind, any_ssd_present: bool) -> CheckItem {
    match kind {
        DriveMediaKind::Ssd => CheckItem {
            id: "drive_type".to_owned(),
            level: "green".to_owned(),
            title_en: "Drive Type: SSD Ready".to_owned(),
            title_ar: "نوع القرص: SSD سريع وجاهز".to_owned(),
            detail_en: "Solid-state drive verified for smooth loading and streaming.".to_owned(),
            detail_ar: "تم التأكد أن القرص من نوع SSD السريع المناسب للعبة.".to_owned(),
            action_url: None,
            action_label_en: None,
            action_label_ar: None,
            action_kind: None,
        },
        DriveMediaKind::Hdd => CheckItem {
            id: "drive_type".to_owned(),
            level: "red".to_owned(),
            title_en: "Drive Type: HDD (SSD Required)".to_owned(),
            title_ar: "نوع القرص: HDD (يتطلب قرص SSD فقط)".to_owned(),
            detail_en: if any_ssd_present {
                "GTA VI must be installed on an SSD, not a mechanical HDD. Select an SSD drive above to continue.".to_owned()
            } else {
                "No SSD drive was detected on this PC. GTA VI requires an SSD and cannot be downloaded onto an HDD.".to_owned()
            },
            detail_ar: if any_ssd_present {
                "يجب تثبيت GTA VI على قرص SSD سريع وليس على قرص HDD عادي. اختر قرص SSD بالأعلى للمتابعة.".to_owned()
            } else {
                "لم يتم اكتشاف أي قرص SSD على جهازك. لعبة GTA VI تتطلب قرص SSD ولا يمكن تحميلها على HDD.".to_owned()
            },
            action_url: None,
            action_label_en: None,
            action_label_ar: None,
            action_kind: None,
        },
        DriveMediaKind::Unknown => {
            if !any_ssd_present {
                CheckItem {
                    id: "drive_type".to_owned(),
                    level: "yellow".to_owned(),
                    title_en: "Drive Type: SSD check unconfirmed".to_owned(),
                    title_ar: "نوع القرص: تعذر تأكيد SSD تلقائياً".to_owned(),
                    detail_en: "Could not confirm whether this drive is an SSD (e.g., VM or RAID). GTA VI requires an SSD — continue only if this drive is solid-state.".to_owned(),
                    detail_ar: "تعذر التأكد تلقائياً إن كان هذا القرص من نوع SSD (مثل جهاز افتراضي أو مصفوفة RAID). تتطلب GTA VI قرص SSD — تابع فقط إذا كان القرص سريعاً (SSD).".to_owned(),
                    action_url: None,
                    action_label_en: None,
                    action_label_ar: None,
                    action_kind: None,
                }
            } else {
                CheckItem {
                    id: "drive_type".to_owned(),
                    level: "yellow".to_owned(),
                    title_en: "Drive Type: SSD check unconfirmed".to_owned(),
                    title_ar: "نوع القرص: تعذر تأكيد SSD تلقائياً".to_owned(),
                    detail_en: "Make sure this folder is on an SSD rather than a mechanical HDD.".to_owned(),
                    detail_ar: "تأكد أن هذا المجلد يقع على قرص SSD وليس على قرص HDD عادي.".to_owned(),
                    action_url: None,
                    action_label_en: None,
                    action_label_ar: None,
                    action_kind: None,
                }
            }
        }
    }
}

pub fn format_gb(bytes: u64) -> f64 {
    (bytes as f64) / (1024.0 * 1024.0 * 1024.0)
}

pub fn is_fat32_or_fat(fs_name: &str) -> bool {
    let upper = fs_name.trim().to_ascii_uppercase();
    upper == "FAT32" || upper == "FAT" || upper == "FAT16"
}

pub fn validate_target_filesystem(fs_name: &str) -> CheckItem {
    let clean = fs_name.trim();
    if is_fat32_or_fat(clean) {
        CheckItem {
            id: "filesystem".to_owned(),
            level: "red".to_owned(),
            title_en: format!("Drive format {clean} is not supported"),
            title_ar: format!("هذا القرص يعمل بنظام {clean} ولا يصلح للعبة"),
            detail_en: "FAT32 cannot store files bigger than 4 GB. Click 'Change Drive' above and pick a normal Windows NTFS drive (like C: or D:)."
                .to_owned(),
            detail_ar: "نظام FAT32 لا يدعم الملفات التي تتجاوز 4 غيغابايت. اضغط «تغيير القرص» بالأعلى واختر قرصاً عادياً بنظام NTFS (مثل C أو D)."
                .to_owned(),
            action_url: None,
            action_label_en: None,
            action_label_ar: None,
            action_kind: None,
        }
    } else if clean.eq_ignore_ascii_case("NTFS") {
        CheckItem {
            id: "filesystem".to_owned(),
            level: "green".to_owned(),
            title_en: "Drive Format: Ready (NTFS)".to_owned(),
            title_ar: "نظام القرص: جاهز (NTFS)".to_owned(),
            detail_en: "Supports large game files smoothly.".to_owned(),
            detail_ar: "يدعم ملفات اللعبة الكبيرة بدون أي مشاكل.".to_owned(),
            action_url: None,
            action_label_en: None,
            action_label_ar: None,
            action_kind: None,
        }
    } else {
        CheckItem {
            id: "filesystem".to_owned(),
            level: "yellow".to_owned(),
            title_en: format!("Drive format: {clean} (NTFS recommended)"),
            title_ar: format!("نظام القرص: {clean} (يُفضّل NTFS)"),
            detail_en: "This drive is not NTFS. You can continue, or choose a normal NTFS drive for best results.".to_owned(),
            detail_ar: "هذا القرص ليس NTFS؛ يمكنك المتابعة أو اختيار قرص NTFS عادي لأفضل استقرار.".to_owned(),
            action_url: None,
            action_label_en: None,
            action_label_ar: None,
            action_kind: None,
        }
    }
}

pub fn evaluate_disk_gate(
    available_bytes: u64,
    total_manifest_bytes: u64,
    already_on_disk_bytes: u64,
) -> (bool, CheckItem) {
    if total_manifest_bytes == 0 {
        let avail_gb = format_gb(available_bytes);
        if available_bytes == 0 {
            return (
                false,
                CheckItem {
                    id: "disk_space".to_owned(),
                    level: "red".to_owned(),
                    title_en: "Could not confirm free space on this drive".to_owned(),
                    title_ar: "تعذر التأكد من المساحة الفارغة على هذا القرص".to_owned(),
                    detail_en: "Click 'Change Drive / Folder' above and pick a valid NTFS drive (like C: or D:) with plenty of free space.".to_owned(),
                    detail_ar: "اضغط «تغيير القرص / المجلد» بالأعلى واختر قرص NTFS صالح (مثل C أو D) فيه مساحة فارغة كافية.".to_owned(),
                    action_url: None,
                    action_label_en: None,
                    action_label_ar: None,
                    action_kind: None,
                },
            );
        }
        const TEN_GB: u64 = 10 * 1024 * 1024 * 1024;
        if available_bytes < TEN_GB {
            return (
                true,
                CheckItem {
                    id: "disk_space".to_owned(),
                    level: "yellow".to_owned(),
                    title_en: format!("Low Free Space: {avail_gb:.1} GB available"),
                    title_ar: format!("المساحة المتوفرة قليلة: {avail_gb:.1} غيغابايت"),
                    detail_en: "This drive is very low on space. If you plan to download the game here, click 'Change Drive' to pick a bigger drive.".to_owned(),
                    detail_ar: "المساحة على هذا القرص قليلة جداً. إذا كنت ستحمّل اللعبة هنا، اضغط «تغيير القرص» واختر قرصاً بمساحة أكبر.".to_owned(),
                    action_url: None,
                    action_label_en: None,
                    action_label_ar: None,
                    action_kind: None,
                },
            );
        }
        return (
            true,
            CheckItem {
                id: "disk_space".to_owned(),
                level: "green".to_owned(),
                title_en: format!("Free Space: {avail_gb:.1} GB available"),
                title_ar: format!("المساحة المتوفرة: {avail_gb:.1} غيغابايت"),
                detail_en: "Exact game download size will be verified automatically in Step 3.".to_owned(),
                detail_ar: "سيتم التحقق من حجم اللعبة الدقيق تلقائياً في الخطوة 3.".to_owned(),
                action_url: None,
                action_label_en: None,
                action_label_ar: None,
                action_kind: None,
            },
        );
    }

    let required_total = required_space_with_headroom(total_manifest_bytes);
    let remaining_needed = required_total.saturating_sub(already_on_disk_bytes);
    if available_bytes >= remaining_needed {
        let avail_gb = format_gb(available_bytes);
        let need_gb = format_gb(remaining_needed);
        (
            true,
            CheckItem {
                id: "disk_space".to_owned(),
                level: "green".to_owned(),
                title_en: format!("Free Space: {avail_gb:.1} GB available"),
                title_ar: format!("المساحة المتوفرة: {avail_gb:.1} غيغابايت"),
                detail_en: format!("Enough room for the game ({need_gb:.1} GB needed)."),
                detail_ar: format!("المساحة كافية لتثبيت اللعبة (المطلوب {need_gb:.1} غيغابايت)."),
                action_url: None,
                action_label_en: None,
                action_label_ar: None,
                action_kind: None,
            },
        )
    } else {
        let deficit = remaining_needed.saturating_sub(available_bytes);
        let deficit_gb = format_gb(deficit).max(0.01);
        let need_gb = format_gb(remaining_needed);
        let avail_gb = format_gb(available_bytes);
        (
            false,
            CheckItem {
                id: "disk_space".to_owned(),
                level: "red".to_owned(),
                title_en: format!("Not enough space (need {need_gb:.1} GB, free {avail_gb:.1} GB)"),
                title_ar: format!("المساحة غير كافية (المطلوب {need_gb:.1} غيغابايت، المتوفر {avail_gb:.1} غيغابايت)"),
                detail_en: format!(
                    "Free up at least {deficit_gb:.2} GB on this drive, or click 'Change Drive' to pick another drive."
                ),
                detail_ar: format!(
                    "يرجى توفير {deficit_gb:.2} غيغابايت إضافية أو الضغط على «تغيير القرص» لاختيار قرص فيه مساحة أكبر."
                ),
                action_url: None,
                action_label_en: None,
                action_label_ar: None,
                action_kind: None,
            },
        )
    }
}

fn find_existing_dir(path: &Path) -> PathBuf {
    let mut cur = path.to_path_buf();
    while !cur.exists() {
        if let Some(parent) = cur.parent() {
            if parent == cur {
                break;
            }
            cur = parent.to_path_buf();
        } else {
            break;
        }
    }
    if cur.is_file() {
        cur.parent().unwrap_or(&cur).to_path_buf()
    } else {
        cur
    }
}

fn extract_volume_root(path: &Path) -> Result<PathBuf> {
    if !path.is_absolute() {
        anyhow::bail!("Relative path is not supported for drive lookup: {}", path.display());
    }
    let existing = find_existing_dir(path);
    let raw = existing.to_string_lossy();
    let normalized_str = raw
        .strip_prefix(r"\\?\")
        .or_else(|| raw.strip_prefix(r"\\.\"))
        .unwrap_or(&raw);
    let normalized = Path::new(normalized_str);
    let mut comps = normalized.components();
    if let Some(Component::Prefix(prefix)) = comps.next() {
        let mut root = PathBuf::from(prefix.as_os_str());
        root.push("\\");
        return Ok(root);
    }
    anyhow::bail!("Could not determine volume root for path: {}", path.display())
}

#[cfg(windows)]
impl FilesystemChecker for OsSystemProvider {
    fn filesystem_name(&self, path: &Path) -> Result<String> {
        use std::os::windows::ffi::OsStrExt;
        use windows::{Win32::Storage::FileSystem::GetVolumeInformationW, core::PCWSTR};

        let root = extract_volume_root(path)?;
        let wide_root: Vec<u16> = root
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let mut fs_buf = vec![0u16; 64];
        unsafe {
            GetVolumeInformationW(
                PCWSTR(wide_root.as_ptr()),
                None,
                None,
                None,
                None,
                Some(&mut fs_buf),
            )?;
        }
        let fs_name = String::from_utf16_lossy(&fs_buf)
            .trim_end_matches('\0')
            .to_owned();
        Ok(if fs_name.is_empty() {
            "UNKNOWN".to_owned()
        } else {
            fs_name
        })
    }
}

#[cfg(not(windows))]
impl FilesystemChecker for OsSystemProvider {
    fn filesystem_name(&self, _path: &Path) -> Result<String> {
        Ok("NTFS".to_owned())
    }
}

#[cfg(windows)]
impl DiskSpaceProvider for OsSystemProvider {
    fn available_bytes(&self, path: &Path) -> Result<u64> {
        use std::os::windows::ffi::OsStrExt;
        use windows::{Win32::Storage::FileSystem::GetDiskFreeSpaceExW, core::PCWSTR};

        let target = find_existing_dir(path);
        let wide: Vec<u16> = target
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let mut avail: u64 = 0;
        unsafe {
            GetDiskFreeSpaceExW(PCWSTR(wide.as_ptr()), Some(&mut avail), None, None)?;
        }
        Ok(avail)
    }
}

#[cfg(not(windows))]
impl DiskSpaceProvider for OsSystemProvider {
    fn available_bytes(&self, _path: &Path) -> Result<u64> {
        Ok(100 * 1024 * 1024 * 1024)
    }
}

#[cfg(windows)]
fn detect_os_and_vcpp() -> (CheckItem, String, CheckItem) {
    use windows::{
        Wdk::System::SystemServices::RtlGetVersion,
        Win32::Foundation::ERROR_SUCCESS,
        Win32::System::Registry::{
            HKEY, HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_64KEY, REG_VALUE_TYPE, RegCloseKey,
            RegOpenKeyExW, RegQueryValueExW,
        },
        Win32::System::SystemInformation::OSVERSIONINFOW,
        core::w,
    };

    let mut ver = OSVERSIONINFOW {
        dwOSVersionInfoSize: std::mem::size_of::<OSVERSIONINFOW>() as u32,
        ..Default::default()
    };
    let (os_ok, os_summary) = if unsafe { RtlGetVersion(&mut ver) }.is_ok() {
        let name = if ver.dwBuildNumber >= 22000 {
            "Win11 x64"
        } else if ver.dwMajorVersion >= 10 {
            "Win10 x64"
        } else {
            "Windows (Old)"
        };
        let is_x64 = cfg!(target_pointer_width = "64");
        (
            ver.dwMajorVersion >= 10 && is_x64,
            format!("{name} ({})", ver.dwBuildNumber),
        )
    } else {
        (cfg!(target_pointer_width = "64"), "Windows x64".to_owned())
    };

    let os_item = if os_ok {
        CheckItem {
            id: "os".to_owned(),
            level: "green".to_owned(),
            title_en: format!("Windows: {os_summary}"),
            title_ar: format!("نظام ويندوز: {os_summary}"),
            detail_en: "Your Windows version is supported.".to_owned(),
            detail_ar: "إصدار ويندوز على جهازك مدعوم بالكامل.".to_owned(),
            action_url: None,
            action_label_en: None,
            action_label_ar: None,
            action_kind: None,
        }
    } else {
        CheckItem {
            id: "os".to_owned(),
            level: "red".to_owned(),
            title_en: format!("Unsupported Windows: {os_summary}"),
            title_ar: format!("نظام ويندوز غير مدعوم: {os_summary}"),
            detail_en: "Windows 10 or Windows 11 (64-bit) is required.".to_owned(),
            detail_ar: "يتطلب ويندوز 10 أو ويندوز 11 بنواة 64 بت.".to_owned(),
            action_url: None,
            action_label_en: None,
            action_label_ar: None,
            action_kind: None,
        }
    };

    let vcpp_installed = unsafe {
        let mut hkey = HKEY::default();
        let st = RegOpenKeyExW(
            HKEY_LOCAL_MACHINE,
            w!("SOFTWARE\\Microsoft\\VisualStudio\\14.0\\VC\\Runtimes\\x64"),
            Some(0),
            KEY_READ | KEY_WOW64_64KEY,
            &mut hkey,
        );
        if st == ERROR_SUCCESS {
            let mut val: u32 = 0;
            let mut size = std::mem::size_of::<u32>() as u32;
            let mut rtype = REG_VALUE_TYPE::default();
            let q = RegQueryValueExW(
                hkey,
                w!("Installed"),
                None,
                Some(&mut rtype),
                Some(&mut val as *mut u32 as *mut u8),
                Some(&mut size),
            );
            let _ = RegCloseKey(hkey);
            q == ERROR_SUCCESS && val == 1
        } else {
            false
        }
    };

    let vcpp_item = if vcpp_installed {
        CheckItem {
            id: "vcpp".to_owned(),
            level: "green".to_owned(),
            title_en: "Microsoft Visual C++ Runtime: Installed".to_owned(),
            title_ar: "حزمة التشغيل (Microsoft Visual C++): مثبّتة".to_owned(),
            detail_en: "All required Windows libraries are ready.".to_owned(),
            detail_ar: "جميع مكتبات التشغيل المطلوبة موجودة.".to_owned(),
            action_url: None,
            action_label_en: None,
            action_label_ar: None,
            action_kind: None,
        }
    } else {
        CheckItem {
            id: "vcpp".to_owned(),
            level: "yellow".to_owned(),
            title_en: "Microsoft Visual C++ Runtime missing (Recommended)".to_owned(),
            title_ar: "حزمة التشغيل (Microsoft Visual C++) ناقصة".to_owned(),
            detail_en: "Click below to automatically download & install the verified Microsoft Runtime package."
                .to_owned(),
            detail_ar: "اضغط الزر بالأسفل لتحميل وتثبيت حزمة التشغيل الرسمية من Microsoft تلقائياً."
                .to_owned(),
            action_url: Some(VC_REDIST_URL.to_owned()),
            action_label_en: Some("Or download in browser ↗".to_owned()),
            action_label_ar: Some("أو التحميل عبر المتصفح ↗".to_owned()),
            action_kind: Some("install_vcpp".to_owned()),
        }
    };

    (os_item, os_summary, vcpp_item)
}

#[cfg(not(windows))]
fn detect_os_and_vcpp() -> (CheckItem, String, CheckItem) {
    (
        CheckItem {
            id: "os".to_owned(),
            level: "green".to_owned(),
            title_en: "OS: Non-Windows test host".to_owned(),
            title_ar: "نظام التشغيل: بيئة اختبار".to_owned(),
            detail_en: "OK".to_owned(),
            detail_ar: "جيد".to_owned(),
            action_url: None,
            action_label_en: None,
            action_label_ar: None,
            action_kind: None,
        },
        std::env::consts::OS.to_owned(),
        CheckItem {
            id: "vcpp".to_owned(),
            level: "green".to_owned(),
            title_en: "VC++ check skipped".to_owned(),
            title_ar: "تم تخطي فحص VC++".to_owned(),
            detail_en: "OK".to_owned(),
            detail_ar: "جيد".to_owned(),
            action_url: None,
            action_label_en: None,
            action_label_ar: None,
            action_kind: None,
        },
    )
}

/// Returns any missing `x86-64-v3` CPU instruction-set features on x86/x86_64 hosts.
pub fn missing_x86_64_v3_features() -> Vec<&'static str> {
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    {
        let mut missing = Vec::new();
        if !std::is_x86_feature_detected!("avx2") {
            missing.push("avx2");
        }
        if !std::is_x86_feature_detected!("bmi1") {
            missing.push("bmi1");
        }
        if !std::is_x86_feature_detected!("bmi2") {
            missing.push("bmi2");
        }
        if !std::is_x86_feature_detected!("fma") {
            missing.push("fma");
        }
        if !std::is_x86_feature_detected!("f16c") {
            missing.push("f16c");
        }
        if !std::is_x86_feature_detected!("movbe") {
            missing.push("movbe");
        }
        if !std::is_x86_feature_detected!("lzcnt") {
            missing.push("lzcnt");
        }
        if !std::is_x86_feature_detected!("popcnt") {
            missing.push("popcnt");
        }
        if !std::is_x86_feature_detected!("sse4.2") {
            missing.push("sse4.2");
        }
        missing
    }
    #[cfg(not(any(target_arch = "x86", target_arch = "x86_64")))]
    {
        Vec::new()
    }
}

/// Evaluates whether the current CPU satisfies the full `x86-64-v3` baseline.
pub fn has_x86_64_v3_support() -> bool {
    missing_x86_64_v3_features().is_empty()
}

/// Evaluates the 4-tier conservative rating (`"ok"`, `"good"`, `"tight"`, `"bad"`) matching the website.
pub fn rate_vram_tier(vram_gb: f64) -> &'static str {
    if vram_gb <= 0.0 {
        "tight"
    } else if vram_gb >= 12.0 {
        "ok"
    } else if vram_gb >= 8.0 {
        "good"
    } else if vram_gb >= 6.0 {
        "tight"
    } else {
        "bad"
    }
}

/// Evaluates the 4-tier conservative RAM rating (`"ok"`, `"good"`, `"tight"`, `"bad"`) matching the website.
pub fn rate_ram_tier(ram_gb: f64) -> &'static str {
    if ram_gb <= 0.0 {
        "tight"
    } else if ram_gb >= 31.0 {
        "ok"
    } else if ram_gb >= 15.0 {
        "good"
    } else if ram_gb >= 12.0 {
        "tight"
    } else {
        "bad"
    }
}

/// Returns the more conservative (worse) of two 4-tier ratings (`ok` < `good` < `tight` < `bad`).
pub fn combine_conservative_tier(a: &str, b: &str) -> &'static str {
    fn rank(t: &str) -> u8 {
        match t {
            "bad" => 3,
            "tight" => 2,
            "good" => 1,
            _ => 0,
        }
    }
    match rank(a).max(rank(b)) {
        3 => "bad",
        2 => "tight",
        1 => "good",
        _ => "ok",
    }
}

/// 1-click helper for enabling Large Pages (`SeLockMemoryPrivilege`) without auto-elevating at startup.
/// Only recommended for systems with more than 16 GB of RAM.
pub fn enable_large_pages_admin(ram_gb: f64) -> Result<String> {
    if ram_gb <= 16.0 {
        anyhow::bail!(
            "Large Pages require more than 16 GB of RAM (detected {ram_gb:.1} GB). Keep standard pages enabled."
        );
    }
    #[cfg(windows)]
    {
        Ok(
            "To enable Large Pages safely without auto-elevating at startup: run `secpol.msc` as Administrator, open Local Policies -> User Rights Assignment -> 'Lock pages in memory', add your Windows user account, then sign out and back in."
                .to_owned(),
        )
    }
    #[cfg(not(windows))]
    {
        Err(anyhow::anyhow!(
            "Large Pages configuration is only supported on Windows."
        ))
    }
}

#[cfg(windows)]
fn detect_hvci_and_vbs() -> (bool, bool) {
    use std::os::windows::process::CommandExt;
    use std::process::Command;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    let query_enabled = |subkey: &str| -> bool {
        Command::new("reg.exe")
            .args(["query", subkey, "/v", "Enabled"])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).contains("0x1"))
            .unwrap_or(false)
    };

    let vbs = query_enabled(r"HKLM\SYSTEM\CurrentControlSet\Control\DeviceGuard");
    let hvci = query_enabled(
        r"HKLM\SYSTEM\CurrentControlSet\Control\DeviceGuard\Scenarios\HypervisorEnforcedCodeIntegrity",
    );
    (hvci, vbs)
}

#[cfg(not(windows))]
fn detect_hvci_and_vbs() -> (bool, bool) {
    (false, false)
}

#[cfg(windows)]
fn detect_windows_power_saver() -> bool {
    use std::os::windows::process::CommandExt;
    use std::process::Command;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    Command::new("powercfg.exe")
        .args(["/getactivescheme"])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| {
            let s = String::from_utf8_lossy(&o.stdout).to_ascii_lowercase();
            s.contains("a1841308-3541-4fab-bc81-f71556f20b4a") || s.contains("power saver")
        })
        .unwrap_or(false)
}

#[cfg(not(windows))]
fn detect_windows_power_saver() -> bool {
    false
}

#[derive(Clone, Debug)]
pub struct HardwareFacts {
    pub gpu_name: Option<String>,
    pub gpu_vendor: u32,
    pub is_nvidia: bool,
    pub is_rtx: bool,
    pub nvidia_driver: Option<(u32, u32)>,
    pub has_avx2: bool,
    pub has_x86_64_v3: bool,
    pub vram_gb: f64,
    pub ram_gb: f64,
    pub total_commit_gb: f64,
    pub hvci_enabled: bool,
    pub vbs_enabled: bool,
    pub power_saver_active: bool,
}

pub trait HardwareProvider: Send + Sync {
    fn collect_hardware(&self) -> HardwareFacts;
}

/// Extracts NVIDIA's user-mode driver version (`572.16`) from DXGI `a.b.c.d`.
pub fn nvidia_driver_from_umd(umd: u64) -> (u32, u32) {
    let c = ((umd >> 16) & 0xffff) as u32;
    let d = (umd & 0xffff) as u32;
    let joined = (c % 10) * 10000 + d;
    (joined / 100, joined % 100)
}

#[cfg(windows)]
impl HardwareProvider for OsSystemProvider {
    fn collect_hardware(&self) -> HardwareFacts {
        use windows::{
            Win32::Graphics::Dxgi::{
                CreateDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE, DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE,
                IDXGIAdapter1, IDXGIDevice, IDXGIFactory1, IDXGIFactory6,
            },
            Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX},
            core::Interface,
        };

        let (hvci_enabled, vbs_enabled) = detect_hvci_and_vbs();
        let power_saver_active = detect_windows_power_saver();
        let mut facts = HardwareFacts {
            gpu_name: None,
            gpu_vendor: 0,
            is_nvidia: false,
            is_rtx: false,
            nvidia_driver: None,
            #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
            has_avx2: std::is_x86_feature_detected!("avx2"),
            #[cfg(not(any(target_arch = "x86", target_arch = "x86_64")))]
            has_avx2: true,
            has_x86_64_v3: has_x86_64_v3_support(),
            vram_gb: 0.0,
            ram_gb: 0.0,
            total_commit_gb: 0.0,
            hvci_enabled,
            vbs_enabled,
            power_saver_active,
        };

        unsafe {
            let mut memory = MEMORYSTATUSEX {
                dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
                ..Default::default()
            };
            if GlobalMemoryStatusEx(&mut memory).is_ok() {
                facts.ram_gb = memory.ullTotalPhys as f64 / (1u64 << 30) as f64;
                facts.total_commit_gb = memory.ullTotalPageFile as f64 / (1u64 << 30) as f64;
            }

            if let Ok(factory) = CreateDXGIFactory1::<IDXGIFactory1>() {
                let mut adapters: Vec<IDXGIAdapter1> = Vec::new();
                if let Ok(f6) = factory.cast::<IDXGIFactory6>() {
                    let mut i = 0;
                    while let Ok(a) = f6.EnumAdapterByGpuPreference::<IDXGIAdapter1>(
                        i,
                        DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE,
                    ) {
                        adapters.push(a);
                        i += 1;
                    }
                } else {
                    let mut i = 0;
                    while let Ok(a) = factory.EnumAdapters1(i) {
                        adapters.push(a);
                        i += 1;
                    }
                }
                let hardware: Vec<_> = adapters
                    .into_iter()
                    .filter_map(|a| a.GetDesc1().ok().map(|d| (a, d)))
                    .filter(|(_, d)| d.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 == 0)
                    .filter(|(_, d)| {
                        d.DedicatedVideoMemory > 0 || matches!(d.VendorId, 0x10de | 0x1002 | 0x8086)
                    })
                    .collect();

                // Prefer discrete NVIDIA RTX card if present on multi-GPU / Optimus systems.
                let chosen = hardware
                    .iter()
                    .find(|(_, d)| {
                        let name = String::from_utf16_lossy(&d.Description).to_ascii_lowercase();
                        d.VendorId == 0x10de && name.contains("rtx")
                    })
                    .or_else(|| hardware.iter().find(|(_, d)| d.VendorId == 0x10de))
                    .or_else(|| hardware.first());

                if let Some((adapter, desc)) = chosen {
                    let gpu_name = String::from_utf16_lossy(&desc.Description)
                        .trim_end_matches('\0')
                        .trim()
                        .to_owned();
                    let lower = gpu_name.to_ascii_lowercase();
                    facts.gpu_vendor = desc.VendorId;
                    facts.vram_gb = desc.DedicatedVideoMemory as f64 / (1u64 << 30) as f64;
                    facts.is_nvidia = desc.VendorId == 0x10de || lower.contains("nvidia") || lower.contains("rtx") || lower.contains("gtx");
                    facts.is_rtx = lower.contains("rtx");
                    if let Ok(umd) = adapter.CheckInterfaceSupport(&IDXGIDevice::IID)
                        && desc.VendorId == 0x10de
                    {
                        facts.nvidia_driver = Some(nvidia_driver_from_umd(umd as u64));
                    }
                    facts.gpu_name = Some(gpu_name);
                }
            }
        }
        facts
    }
}

#[cfg(not(windows))]
impl HardwareProvider for OsSystemProvider {
    fn collect_hardware(&self) -> HardwareFacts {
        HardwareFacts {
            gpu_name: None,
            gpu_vendor: 0,
            is_nvidia: false,
            is_rtx: false,
            nvidia_driver: None,
            #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
            has_avx2: std::is_x86_feature_detected!("avx2"),
            #[cfg(not(any(target_arch = "x86", target_arch = "x86_64")))]
            has_avx2: true,
            has_x86_64_v3: has_x86_64_v3_support(),
            vram_gb: 0.0,
            ram_gb: 0.0,
            total_commit_gb: 0.0,
            hvci_enabled: false,
            vbs_enabled: false,
            power_saver_active: false,
        }
    }
}

pub fn evaluate_hardware_checks(facts: &HardwareFacts) -> (CheckItem, Option<CheckItem>, CheckItem, CheckItem, String) {
    let gpu_display = facts.gpu_name.clone().unwrap_or_else(|| "Unknown GPU".to_owned());
    let gpu_check = if facts.is_rtx {
        CheckItem {
            id: "gpu".to_owned(),
            level: "green".to_owned(),
            title_en: format!("GPU: {gpu_display}"),
            title_ar: format!("كرت الشاشة: {gpu_display}"),
            detail_en: "Compatible NVIDIA RTX graphics card detected.".to_owned(),
            detail_ar: "كرت الشاشة متوافق وجاهز (NVIDIA RTX).".to_owned(),
            action_url: None,
            action_label_en: None,
            action_label_ar: None,
            action_kind: None,
        }
    } else {
        CheckItem {
            id: "gpu".to_owned(),
            level: "red".to_owned(),
            title_en: format!("Unsupported GPU: {gpu_display}"),
            title_ar: format!("كرت غير مدعوم: {gpu_display}"),
            detail_en: if facts.is_nvidia {
                "NVIDIA GTX and non-RTX cards are not supported. GTA VI requires an NVIDIA GeForce RTX 20, 30, 40, or 50 series card."
                    .to_owned()
            } else {
                "GTA VI requires an NVIDIA GeForce RTX 20, 30, 40, or 50 graphics card (AMD Radeon & Intel GPUs are not supported)."
                    .to_owned()
            },
            detail_ar: if facts.is_nvidia {
                "كروت GTX غير مدعومة — لعبة GTA VI تتطلب كرت NVIDIA GeForce RTX (فئة 20 / 30 / 40 / 50).".to_owned()
            } else {
                "لعبة GTA VI تتطلب كرت NVIDIA GeForce RTX (فئة 20 / 30 / 40 / 50). كروت AMD و Intel غير مدعومة حالياً.".to_owned()
            },
            action_url: None,
            action_label_en: None,
            action_label_ar: None,
            action_kind: None,
        }
    };

    let driver_check = if facts.is_rtx {
        match facts.nvidia_driver {
            Some((maj, min)) if (maj, min) >= MIN_NVIDIA_DRIVER => Some(CheckItem {
                id: "driver".to_owned(),
                level: "green".to_owned(),
                title_en: format!("NVIDIA Driver: {maj}.{min:02}"),
                title_ar: format!("تعريف NVIDIA: {maj}.{min:02}"),
                detail_en: "Driver meets 572.16+ requirement.".to_owned(),
                detail_ar: "التعريف محدّث ومطابق لشرط 572.16+.".to_owned(),
                action_url: None,
                action_label_en: None,
                action_label_ar: None,
                action_kind: None,
            }),
            Some((maj, min)) => Some(CheckItem {
                id: "driver".to_owned(),
                level: "red".to_owned(),
                title_en: format!("Driver Update Required ({maj}.{min:02} < 572.16)"),
                title_ar: format!("يلزم تحديث التعريف ({maj}.{min:02} < 572.16)"),
                detail_en: format!(
                    "Your NVIDIA driver ({maj}.{min:02}) is below 572.16. Update to the latest NVIDIA Game Ready Driver, then click Re-Check PC."
                ),
                detail_ar: format!(
                    "تعريف كرت الشاشة لديك ({maj}.{min:02}) أقدم من 572.16 المطلوب. حمّل أحدث تعريف من NVIDIA وثبّته ثم اضغط «إعادة الفحص»."
                ),
                action_url: Some(NVIDIA_DRIVER_DOWNLOAD_URL.to_owned()),
                action_label_en: Some("Download NVIDIA Driver".to_owned()),
                action_label_ar: Some("تحميل تعريف NVIDIA".to_owned()),
                action_kind: Some("open_driver".to_owned()),
            }),
            None => Some(CheckItem {
                id: "driver".to_owned(),
                level: "yellow".to_owned(),
                title_en: "NVIDIA Driver: verify 572.16+".to_owned(),
                title_ar: "تعريف NVIDIA: تأكد أنه 572.16+".to_owned(),
                detail_en: "Could not read driver version — make sure NVIDIA Game Ready Driver 572.16+ is installed.".to_owned(),
                detail_ar: "تعذر قراءة رقم التعريف — تأكد من تثبيت تعريف NVIDIA 572.16+ لتجنب أي أعطال.".to_owned(),
                action_url: Some(NVIDIA_DRIVER_DOWNLOAD_URL.to_owned()),
                action_label_en: Some("Download NVIDIA Driver".to_owned()),
                action_label_ar: Some("تحميل تعريف NVIDIA".to_owned()),
                action_kind: Some("open_driver".to_owned()),
            }),
        }
    } else {
        None
    };

    let cpu_check = if facts.has_avx2 && facts.has_x86_64_v3 {
        CheckItem {
            id: "cpu".to_owned(),
            level: "green".to_owned(),
            title_en: "Processor: x86-64-v3 Ready".to_owned(),
            title_ar: "المعالج: يدعم x86-64-v3".to_owned(),
            detail_en: "CPU supports required x86-64-v3 instructions (AVX2, BMI1, BMI2, FMA, F16C, MOVBE, LZCNT, POPCNT, SSE4.2).".to_owned(),
            detail_ar: "المعالج يدعم جميع تعليمات x86-64-v3 المطلوبة (AVX2, BMI1, BMI2, FMA, F16C, MOVBE, LZCNT, POPCNT, SSE4.2).".to_owned(),
            action_url: None,
            action_label_en: None,
            action_label_ar: None,
            action_kind: None,
        }
    } else {
        CheckItem {
            id: "cpu".to_owned(),
            level: "red".to_owned(),
            title_en: "Unsupported CPU: x86-64-v3 Required".to_owned(),
            title_ar: "المعالج غير مدعوم: يتطلب x86-64-v3".to_owned(),
            detail_en: "Your processor does not support the full x86-64-v3 instruction set (AVX2, BMI1, BMI2, FMA, F16C, MOVBE, LZCNT, POPCNT, SSE4.2) required by GTA VI.".to_owned(),
            detail_ar: "معالج جهازك لا يدعم جميع تعليمات x86-64-v3 الأساسية المطلوبة لتشغيل اللعبة.".to_owned(),
            action_url: None,
            action_label_en: None,
            action_label_ar: None,
            action_kind: None,
        }
    };

    let ram_check = if facts.ram_gb <= 0.0 {
        CheckItem {
            id: "ram".to_owned(),
            level: "yellow".to_owned(),
            title_en: "RAM: check unconfirmed (16 GB+ recommended)".to_owned(),
            title_ar: "الرام: تعذر الفحص (يُفضّل 16+ غيغابايت)".to_owned(),
            detail_en: "16 GB+ system RAM is recommended.".to_owned(),
            detail_ar: "يُفضّل وجود 16 غيغابايت رام فأكثر لأفضل أداء.".to_owned(),
            action_url: None,
            action_label_en: None,
            action_label_ar: None,
            action_kind: None,
        }
    } else if facts.ram_gb < 15.0 {
        CheckItem {
            id: "ram".to_owned(),
            level: "yellow".to_owned(),
            title_en: format!("RAM: {:.0} GB (16 GB+ recommended)", facts.ram_gb),
            title_ar: format!("الرام: {:.0} غيغابايت (يُفضّل 16+)", facts.ram_gb),
            detail_en: "Less than 16 GB RAM detected — keep Windows Pagefile System Managed and close heavy apps before playing.".to_owned(),
            detail_ar: "الذاكرة أقل من 16 غيغابايت — يُفضّل إبقاء Pagefile تلقائياً وإغلاق البرامج الأخرى أثناء اللعب.".to_owned(),
            action_url: None,
            action_label_en: None,
            action_label_ar: None,
            action_kind: None,
        }
    } else {
        CheckItem {
            id: "ram".to_owned(),
            level: "green".to_owned(),
            title_en: format!("RAM: {:.0} GB Ready", facts.ram_gb),
            title_ar: format!("الرام: {:.0} غيغابايت كافية", facts.ram_gb),
            detail_en: "System memory meets 16 GB+ requirement.".to_owned(),
            detail_ar: "ذاكرة الرام مطابقة لمتطلبات التشغيل.".to_owned(),
            action_url: None,
            action_label_en: None,
            action_label_ar: None,
            action_kind: None,
        }
    };

    (gpu_check, driver_check, cpu_check, ram_check, gpu_display)
}

pub fn collect_os_gpu_summary() -> (String, String) {
    let (_, os_summary, _) = detect_os_and_vcpp();
    let hw = OsSystemProvider.collect_hardware();
    (os_summary, hw.gpu_name.unwrap_or_else(|| "Unknown GPU".to_owned()))
}

pub async fn probe_mirrors(client: &Client, probe_urls: &[String]) -> Vec<MirrorProbeResult> {
    let futures = probe_urls.iter().map(|url_str| {
        let url_owned = url_str.clone();
        async move {
            let host = reqwest::Url::parse(&url_owned)
                .ok()
                .and_then(|u| u.host_str().map(|s| s.to_owned()))
                .unwrap_or_else(|| url_owned.clone());
            let started = Instant::now();
            let res = client
                .head(&url_owned)
                .timeout(Duration::from_secs(5))
                .send()
                .await;

            let final_res = match res {
                Ok(resp) if resp.status().as_u16() == 405 => {
                    client
                        .get(&url_owned)
                        .header("Range", "bytes=0-0")
                        .timeout(Duration::from_secs(5))
                        .send()
                        .await
                }
                other => other,
            };

            let elapsed = started.elapsed().as_millis() as u64;
            match final_res {
                Ok(r) => {
                    let code = r.status().as_u16();
                    let ok = r.status().is_success() || code == 206;
                    MirrorProbeResult {
                        host,
                        probe_url: url_owned,
                        reachable: ok,
                        status_code: Some(code),
                        latency_ms: elapsed,
                        detail: if ok {
                            format!("HTTP {code} ({elapsed} ms)")
                        } else {
                            format!("HTTP {code} unavailable")
                        },
                    }
                }
                Err(err) => MirrorProbeResult {
                    host,
                    probe_url: url_owned,
                    reachable: false,
                    status_code: None,
                    latency_ms: elapsed,
                    detail: format!("Unreachable: {err}"),
                },
            }
        }
    });
    join_all(futures).await
}

pub async fn run_preflight_checks_with_hardware(
    client: &Client,
    target_dir: &Path,
    total_manifest_bytes: u64,
    already_on_disk_bytes: u64,
    mirror_probe_urls: &[String],
    fs_checker: &dyn FilesystemChecker,
    space_provider: &dyn DiskSpaceProvider,
    media_provider: &dyn DriveMediaProvider,
    hw_provider: &dyn HardwareProvider,
) -> PreflightReport {
    let (os_check, os_summary, vcpp_check) = detect_os_and_vcpp();
    let hw_facts = hw_provider.collect_hardware();
    let (gpu_check, driver_check, cpu_check, ram_check, gpu_summary) = evaluate_hardware_checks(&hw_facts);
    let vram_tier = rate_vram_tier(hw_facts.vram_gb);
    let vram_check = if hw_facts.vram_gb <= 0.0 {
        CheckItem {
            id: "vram".to_owned(),
            level: "yellow".to_owned(),
            title_en: "VRAM: DedicatedVideoMemory unconfirmed".to_owned(),
            title_ar: "ذاكرة الكرت (VRAM): تعذر القراءة".to_owned(),
            detail_en: "Could not read dedicated GPU VRAM via DXGI. 8 GB+ VRAM is recommended.".to_owned(),
            detail_ar: "تعذر قراءة ذاكرة كرت الشاشة عبر DXGI. يُنصح بوجود 8 غيغابايت فأكثر.".to_owned(),
            action_url: None,
            action_label_en: None,
            action_label_ar: None,
            action_kind: None,
        }
    } else {
        let level = match vram_tier {
            "bad" => "red",
            "tight" => "yellow",
            _ => "green",
        };
        CheckItem {
            id: "vram".to_owned(),
            level: level.to_owned(),
            title_en: format!("VRAM: {:.1} GB ({vram_tier})", hw_facts.vram_gb),
            title_ar: format!("ذاكرة الكرت (VRAM): {:.1} غيغابايت ({vram_tier})", hw_facts.vram_gb),
            detail_en: match vram_tier {
                "bad" => "Dedicated GPU VRAM is below 6 GB. Textures may fail to allocate.".to_owned(),
                "tight" => "Dedicated GPU VRAM is tight (6-8 GB). Use Medium textures for stability.".to_owned(),
                _ => "Dedicated GPU VRAM meets requirements.".to_owned(),
            },
            detail_ar: match vram_tier {
                "bad" => "ذاكرة كرت الشاشة أقل من 6 غيغابايت. قد تواجه مشاكل في تحميل الرسوميات.".to_owned(),
                "tight" => "ذاكرة كرت الشاشة محدودة (6-8 غيغابايت). يُفضّل اختيار إعدادات متوسطة.".to_owned(),
                _ => "ذاكرة كرت الشاشة كافية ومناسبة للتشغيل.".to_owned(),
            },
            action_url: None,
            action_label_en: None,
            action_label_ar: None,
            action_kind: None,
        }
    };
    let commit_check = if hw_facts.total_commit_gb > 0.0 && hw_facts.total_commit_gb < 32.0 {
        CheckItem {
            id: "commit_limit".to_owned(),
            level: "yellow".to_owned(),
            title_en: format!("Total Commit Limit (RAM + Pagefile): {:.1} GB", hw_facts.total_commit_gb),
            title_ar: format!("إجمالي الذاكرة الافتراضية (RAM + Pagefile): {:.1} غيغابايت", hw_facts.total_commit_gb),
            detail_en: "Total Commit Limit (RAM + Pagefile) is below 32 GB. Keep Windows Pagefile System Managed.".to_owned(),
            detail_ar: "إجمالي RAM + Pagefile أقل من 32 غيغابايت. يُفضّل إبقاء Pagefile تلقائياً في ويندوز.".to_owned(),
            action_url: None,
            action_label_en: None,
            action_label_ar: None,
            action_kind: None,
        }
    } else if hw_facts.total_commit_gb >= 32.0 {
        CheckItem {
            id: "commit_limit".to_owned(),
            level: "green".to_owned(),
            title_en: format!("Total Commit Limit (RAM + Pagefile): {:.1} GB", hw_facts.total_commit_gb),
            title_ar: format!("إجمالي الذاكرة الافتراضية (RAM + Pagefile): {:.1} غيغابايت", hw_facts.total_commit_gb),
            detail_en: "Total Commit Limit (RAM + Pagefile) meets 32 GB+ recommendation.".to_owned(),
            detail_ar: "إجمالي RAM + Pagefile مطابق للتوصية (32+ غيغابايت).".to_owned(),
            action_url: None,
            action_label_en: None,
            action_label_ar: None,
            action_kind: None,
        }
    } else {
        CheckItem {
            id: "commit_limit".to_owned(),
            level: "yellow".to_owned(),
            title_en: "Total Commit Limit (RAM + Pagefile): unconfirmed".to_owned(),
            title_ar: "إجمالي الذاكرة الافتراضية (RAM + Pagefile): تعذر القراءة".to_owned(),
            detail_en: "Keep Windows Pagefile set to System Managed for stability.".to_owned(),
            detail_ar: "يُفضّل إبقاء Pagefile على الوضع التلقائي لاستقرار الأداء.".to_owned(),
            action_url: None,
            action_label_en: None,
            action_label_ar: None,
            action_kind: None,
        }
    };
    let hvci_vbs_check = if hw_facts.hvci_enabled || hw_facts.vbs_enabled {
        Some(CheckItem {
            id: "hvci_vbs".to_owned(),
            level: "yellow".to_owned(),
            title_en: "Memory Integrity (HVCI/VBS) Enabled".to_owned(),
            title_ar: "تكامل الذاكرة (HVCI/VBS) مفعّل".to_owned(),
            detail_en: "HVCI/VBS is enabled and may reduce FPS slightly. This warning does not block launching.".to_owned(),
            detail_ar: "ميزة HVCI/VBS مفعّلة وقد تقلل الأداء قليلاً. هذا التحذير لا يمنع التشغيل.".to_owned(),
            action_url: None,
            action_label_en: None,
            action_label_ar: None,
            action_kind: None,
        })
    } else {
        None
    };
    let power_saver_check = if hw_facts.power_saver_active {
        Some(CheckItem {
            id: "power_saver".to_owned(),
            level: "yellow".to_owned(),
            title_en: "Windows Power Saver Active".to_owned(),
            title_ar: "وضع توفير الطاقة مفعّل".to_owned(),
            detail_en: "Switch Windows power plan to Balanced or High Performance for best frame pacing.".to_owned(),
            detail_ar: "يُفضّل تحويل خطة الطاقة إلى متوازن أو أداء عالٍ لأفضل سلاسة.".to_owned(),
            action_url: None,
            action_label_en: None,
            action_label_ar: None,
            action_kind: None,
        })
    } else {
        None
    };

    let drive_media_check = validate_target_drive_media(
        media_provider.drive_media_kind(target_dir),
        media_provider.has_any_ssd(),
    );

    let fs_name = fs_checker
        .filesystem_name(target_dir)
        .unwrap_or_else(|_| "UNKNOWN".to_owned());
    let fs_check = validate_target_filesystem(&fs_name);

    let available_bytes = space_provider.available_bytes(target_dir).unwrap_or(0);
    let required_bytes = required_space_with_headroom(total_manifest_bytes);
    let remaining_needed_bytes = remaining_space_needed(total_manifest_bytes, already_on_disk_bytes);
    let (space_ok, disk_check) =
        evaluate_disk_gate(available_bytes, total_manifest_bytes, already_on_disk_bytes);

    let mirrors = probe_mirrors(client, mirror_probe_urls).await;
    let mirror_check = if mirror_probe_urls.is_empty() {
        CheckItem {
            id: "mirrors".to_owned(),
            level: "yellow".to_owned(),
            title_en: "Download servers will connect on Step 3".to_owned(),
            title_ar: "سيرفرات التحميل جاهزة للاتصال في الخطوة 3".to_owned(),
            detail_en: "You can download automatically in Step 3 or choose an existing folder on your PC."
                .to_owned(),
            detail_ar: "يمكنك التحميل تلقائياً في الخطوة 3 أو اختيار مجلد اللعبة الموجود على جهازك."
                .to_owned(),
            action_url: None,
            action_label_en: None,
            action_label_ar: None,
            action_kind: None,
        }
    } else if mirrors.iter().any(|m| m.reachable) {
        let up = mirrors.iter().filter(|m| m.reachable).count();
        CheckItem {
            id: "mirrors".to_owned(),
            level: "green".to_owned(),
            title_en: format!("Download Servers: {up}/{} online", mirrors.len()),
            title_ar: format!("سيرفرات التحميل: {up} من {} متصلة وجاهزة", mirrors.len()),
            detail_en: "Fast connection verified.".to_owned(),
            detail_ar: "تم التحقق من الاتصال بالسيرفرات بنجاح.".to_owned(),
            action_url: None,
            action_label_en: None,
            action_label_ar: None,
            action_kind: None,
        }
    } else {
        CheckItem {
            id: "mirrors".to_owned(),
            level: "yellow".to_owned(),
            title_en: "Download servers not reachable right now".to_owned(),
            title_ar: "تعذر الوصول إلى سيرفرات التحميل حالياً".to_owned(),
            detail_en: "You can retry later or select an existing local folder on your PC."
                .to_owned(),
            detail_ar: "يمكنك المحاولة لاحقاً أو اختيار مجلد محلي جاهز على جهازك."
                .to_owned(),
            action_url: None,
            action_label_en: None,
            action_label_ar: None,
            action_kind: None,
        }
    };

    let os_ok = os_check.level != "red";
    let gpu_ok = gpu_check.level != "red";
    let driver_ok = driver_check.as_ref().is_none_or(|c| c.level != "red");
    let cpu_ok = cpu_check.level != "red";
    let fs_ok = fs_check.level != "red";
    let media_ok = drive_media_check.level != "red";
    let can_proceed = os_ok && gpu_ok && driver_ok && cpu_ok && fs_ok && space_ok && media_ok;

    let mut checks = vec![os_check, gpu_check];
    if let Some(drv) = driver_check {
        checks.push(drv);
    }
    checks.extend([cpu_check, vram_check, ram_check, commit_check, vcpp_check, drive_media_check, fs_check, disk_check, mirror_check]);
    if let Some(hvci) = hvci_vbs_check {
        checks.push(hvci);
    }
    if let Some(pwr) = power_saver_check {
        checks.push(pwr);
    }

    PreflightReport {
        can_proceed,
        os_summary,
        gpu_summary,
        filesystem: fs_name,
        available_bytes,
        required_bytes,
        remaining_needed_bytes,
        checks,
        mirrors,
    }
}

pub async fn run_preflight_checks(
    client: &Client,
    target_dir: &Path,
    total_manifest_bytes: u64,
    already_on_disk_bytes: u64,
    mirror_probe_urls: &[String],
    fs_checker: &dyn FilesystemChecker,
    space_provider: &dyn DiskSpaceProvider,
    media_provider: &dyn DriveMediaProvider,
) -> PreflightReport {
    run_preflight_checks_with_hardware(
        client,
        target_dir,
        total_manifest_bytes,
        already_on_disk_bytes,
        mirror_probe_urls,
        fs_checker,
        space_provider,
        media_provider,
        &OsSystemProvider,
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    struct MockFs(&'static str);
    impl FilesystemChecker for MockFs {
        fn filesystem_name(&self, _path: &Path) -> Result<String> {
            Ok(self.0.to_owned())
        }
    }

    struct MockSpace(u64);
    impl DiskSpaceProvider for MockSpace {
        fn available_bytes(&self, _path: &Path) -> Result<u64> {
            Ok(self.0)
        }
    }

    struct MockMedia(DriveMediaKind, bool);
    impl DriveMediaProvider for MockMedia {
        fn drive_media_kind(&self, _path: &Path) -> DriveMediaKind {
            self.0
        }
        fn has_any_ssd(&self) -> bool {
            self.1
        }
    }

    struct MockHardware(HardwareFacts);
    impl MockHardware {
        fn rtx_ready() -> Self {
            Self(HardwareFacts {
                gpu_name: Some("NVIDIA GeForce RTX 4070".to_owned()),
                gpu_vendor: 0x10de,
                is_nvidia: true,
                is_rtx: true,
                nvidia_driver: Some((576, 28)),
                has_avx2: true,
                has_x86_64_v3: true,
                vram_gb: 12.0,
                ram_gb: 32.0,
                total_commit_gb: 40.0,
                hvci_enabled: false,
                vbs_enabled: false,
                power_saver_active: false,
            })
        }
    }
    impl HardwareProvider for MockHardware {
        fn collect_hardware(&self) -> HardwareFacts {
            self.0.clone()
        }
    }

    #[test]
    fn fat32_is_rejected_with_bilingual_4gb_message() {
        let item = validate_target_filesystem("FAT32");
        assert_eq!(item.level, "red");
        assert!(item.detail_en.contains("4 GB"));
        assert!(item.detail_ar.contains("FAT32"));
        assert!(item.detail_ar.contains("NTFS"));
    }

    #[test]
    fn disk_gate_caps_headroom_at_twenty_four_gib_and_accounts_for_journal_bytes() {
        // 209 GiB manifest gets +24 GiB headroom for fresh installs (capped from +20.9 GiB at 240+ GiB)
        // plus shared 8 GiB reserve (6 GiB cache + 2 GiB port dir) for installs >= 1 GiB.
        let gib = 1024u64 * 1024 * 1024;
        assert_eq!(required_space_with_headroom(260 * gib), (260 + 24 + 8) * gib);
        assert_eq!(
            remaining_space_needed_with_cap(260 * gib, 100 * gib, RESUME_MIN_DISK_HEADROOM_BYTES),
            (160 + 12 + 8) * gib
        );
        assert_eq!(
            remaining_space_needed_with_cap(260 * gib, 100 * gib, MAX_DISK_HEADROOM_BYTES),
            (160 + 24 + 8) * gib
        );

        // total = 1000 -> required = 1100
        let (ok_fail, item_fail) = evaluate_disk_gate(1050, 1000, 0);
        assert!(!ok_fail);
        assert_eq!(item_fail.level, "red");
        assert!(item_fail.detail_en.contains("Free up at least"));

        // With 200 bytes already verified/partial on disk -> remaining = 900 -> 1050 passes
        let (ok_resume, item_ok) = evaluate_disk_gate(1050, 1000, 200);
        assert!(ok_resume);
        assert_eq!(item_ok.level, "green");

        // When manifest size is unknown (0), 0 available bytes must NOT claim "Plenty of free space"
        let (zero_ok, zero_item) = evaluate_disk_gate(0, 0, 0);
        assert!(!zero_ok);
        assert_eq!(zero_item.level, "red");

        let (low_ok, low_item) = evaluate_disk_gate(2 * 1024 * 1024 * 1024, 0, 0);
        assert!(low_ok);
        assert_eq!(low_item.level, "yellow");
    }

    #[tokio::test]
    async fn preflight_blocks_fat32_and_insufficient_disk_cleanly() {
        let client = Client::new();
        let rep = run_preflight_checks_with_hardware(
            &client,
            Path::new("D:\\Games"),
            10_000_000_000,
            0,
            &[],
            &MockFs("FAT32"),
            &MockSpace(1_000_000_000),
            &MockMedia(DriveMediaKind::Ssd, true),
            &MockHardware::rtx_ready(),
        )
        .await;
        assert!(!rep.can_proceed);
        assert_eq!(rep.filesystem, "FAT32");
        assert!(rep.checks.iter().any(|c| c.id == "filesystem" && c.level == "red"));
        assert!(rep.checks.iter().any(|c| c.id == "disk_space" && c.level == "red"));
    }

    #[tokio::test]
    async fn preflight_blocks_hdd_and_flags_no_ssd() {
        let client = Client::new();
        let hdd_rep = run_preflight_checks_with_hardware(
            &client,
            Path::new("E:\\GTA 6\\Game Files"),
            10_000_000_000,
            0,
            &[],
            &MockFs("NTFS"),
            &MockSpace(500_000_000_000),
            &MockMedia(DriveMediaKind::Hdd, true),
            &MockHardware::rtx_ready(),
        )
        .await;
        assert!(!hdd_rep.can_proceed);
        let hdd_item = hdd_rep.checks.iter().find(|c| c.id == "drive_type").unwrap();
        assert_eq!(hdd_item.level, "red");
        assert!(hdd_item.detail_en.contains("SSD"));

        let no_ssd_rep = run_preflight_checks_with_hardware(
            &client,
            Path::new("E:\\GTA 6\\Game Files"),
            10_000_000_000,
            0,
            &[],
            &MockFs("NTFS"),
            &MockSpace(500_000_000_000),
            &MockMedia(DriveMediaKind::Unknown, false),
            &MockHardware::rtx_ready(),
        )
        .await;
        assert!(no_ssd_rep.can_proceed);
        assert!(no_ssd_rep
            .checks
            .iter()
            .any(|c| c.id == "drive_type" && c.level == "yellow"));

        let ssd_rep = run_preflight_checks_with_hardware(
            &client,
            Path::new("G:\\GTA 6\\Game Files"),
            10_000_000_000,
            0,
            &[],
            &MockFs("NTFS"),
            &MockSpace(500_000_000_000),
            &MockMedia(DriveMediaKind::Ssd, true),
            &MockHardware::rtx_ready(),
        )
        .await;
        assert!(ssd_rep.can_proceed);
        assert!(ssd_rep.checks.iter().any(|c| c.id == "drive_type" && c.level == "green"));
    }

    #[tokio::test]
    async fn preflight_hardware_gate_blocks_non_rtx_old_driver_no_avx2_and_warns_low_ram() {
        let client = Client::new();

        // Non-RTX GPU -> red block
        let non_rtx = MockHardware(HardwareFacts {
            gpu_name: Some("AMD Radeon RX 7800 XT".to_owned()),
            gpu_vendor: 0x1002,
            is_nvidia: false,
            is_rtx: false,
            nvidia_driver: None,
            has_avx2: true,
            has_x86_64_v3: true,
            vram_gb: 16.0,
            ram_gb: 32.0,
            total_commit_gb: 40.0,
            hvci_enabled: false,
            vbs_enabled: false,
            power_saver_active: false,
        });
        let r_gpu = run_preflight_checks_with_hardware(
            &client, Path::new("G:\\GTA 6\\Game Files"), 10_000_000_000, 0, &[],
            &MockFs("NTFS"), &MockSpace(500_000_000_000), &MockMedia(DriveMediaKind::Ssd, true), &non_rtx,
        ).await;
        assert!(!r_gpu.can_proceed);
        assert!(r_gpu.checks.iter().any(|c| c.id == "gpu" && c.level == "red"));

        // Old NVIDIA Driver 566.36 -> red block with actionUrl to NVIDIA
        let old_drv = MockHardware(HardwareFacts {
            gpu_name: Some("NVIDIA GeForce RTX 3060".to_owned()),
            gpu_vendor: 0x10de,
            is_nvidia: true,
            is_rtx: true,
            nvidia_driver: Some((566, 36)),
            has_avx2: true,
            has_x86_64_v3: true,
            vram_gb: 12.0,
            ram_gb: 16.0,
            total_commit_gb: 32.0,
            hvci_enabled: false,
            vbs_enabled: false,
            power_saver_active: false,
        });
        let r_drv = run_preflight_checks_with_hardware(
            &client, Path::new("G:\\GTA 6\\Game Files"), 10_000_000_000, 0, &[],
            &MockFs("NTFS"), &MockSpace(500_000_000_000), &MockMedia(DriveMediaKind::Ssd, true), &old_drv,
        ).await;
        assert!(!r_drv.can_proceed);
        let drv_item = r_drv.checks.iter().find(|c| c.id == "driver").unwrap();
        assert_eq!(drv_item.level, "red");
        assert_eq!(drv_item.action_url.as_deref(), Some(NVIDIA_DRIVER_DOWNLOAD_URL));

        // Missing AVX2 / x86-64-v3 -> red block
        let no_avx = MockHardware(HardwareFacts {
            has_avx2: false,
            has_x86_64_v3: false,
            ..MockHardware::rtx_ready().0
        });
        let r_cpu = run_preflight_checks_with_hardware(
            &client, Path::new("G:\\GTA 6\\Game Files"), 10_000_000_000, 0, &[],
            &MockFs("NTFS"), &MockSpace(500_000_000_000), &MockMedia(DriveMediaKind::Ssd, true), &no_avx,
        ).await;
        assert!(!r_cpu.can_proceed);
        assert!(r_cpu.checks.iter().any(|c| c.id == "cpu" && c.level == "red"));

        // 8 GB RAM -> yellow warning, does NOT block can_proceed
        let low_ram = MockHardware(HardwareFacts {
            ram_gb: 8.0,
            ..MockHardware::rtx_ready().0
        });
        let r_ram = run_preflight_checks_with_hardware(
            &client, Path::new("G:\\GTA 6\\Game Files"), 10_000_000_000, 0, &[],
            &MockFs("NTFS"), &MockSpace(500_000_000_000), &MockMedia(DriveMediaKind::Ssd, true), &low_ram,
        ).await;
        assert!(r_ram.can_proceed);
        assert!(r_ram.checks.iter().any(|c| c.id == "ram" && c.level == "yellow"));
    }

    #[cfg(windows)]
    #[test]
    fn windows_drive_probe_never_recommends_hdd() {
        let drives = list_fixed_drives(0);
        for d in &drives {
            if d.drive_kind == "hdd" {
                assert!(!d.is_ssd);
                assert!(!d.recommended, "HDD drive {} must never be recommended", d.letter);
            }
        }
    }

    #[test]
    fn vcpp_host_allowlist_and_exit_codes_behave_safely() {
        assert!(is_trusted_vcpp_host("aka.ms"));
        assert!(is_trusted_vcpp_host("download.visualstudio.microsoft.com"));
        assert!(is_trusted_vcpp_host("download.microsoft.com"));
        assert!(is_trusted_vcpp_host("go.microsoft.com"));
        assert!(!is_trusted_vcpp_host("aka.ms.evil.com"));
        assert!(!is_trusted_vcpp_host("evil.example"));
        assert!(!is_trusted_vcpp_host(""));

        let ok = classify_vcpp_exit_code(0);
        assert!(ok.ok && !ok.cancelled && !ok.reboot_recommended);

        let reboot = classify_vcpp_exit_code(3010);
        assert!(reboot.ok && reboot.reboot_recommended);

        let newer = classify_vcpp_exit_code(1638);
        assert!(newer.ok && !newer.cancelled);

        let cancel1 = classify_vcpp_exit_code(1602);
        let cancel2 = classify_vcpp_exit_code(1223);
        assert!(!cancel1.ok && cancel1.cancelled);
        assert!(!cancel2.ok && cancel2.cancelled);

        let fail = classify_vcpp_exit_code(1603);
        assert!(!fail.ok && !fail.cancelled);
        assert!(fail.message_en.contains("1603"));
    }

    #[test]
    fn derive_gta6_layout_never_double_nests_folders() {
        assert_eq!(
            derive_gta6_layout("G:\\"),
            ("G:\\GTA 6".to_owned(), "G:\\GTA 6\\Game Files".to_owned(), "G:\\GTA 6\\DukkanGames Port".to_owned())
        );
        assert_eq!(
            derive_gta6_layout("G:"),
            ("G:\\GTA 6".to_owned(), "G:\\GTA 6\\Game Files".to_owned(), "G:\\GTA 6\\DukkanGames Port".to_owned())
        );
        assert_eq!(
            derive_gta6_layout("G:\\GTA 6"),
            ("G:\\GTA 6".to_owned(), "G:\\GTA 6\\Game Files".to_owned(), "G:\\GTA 6\\DukkanGames Port".to_owned())
        );
        assert_eq!(
            derive_gta6_layout("G:\\GTA 6\\Game Files\\"),
            ("G:\\GTA 6".to_owned(), "G:\\GTA 6\\Game Files".to_owned(), "G:\\GTA 6\\DukkanGames Port".to_owned())
        );
        assert_eq!(
            derive_gta6_layout("D:\\Games"),
            ("D:\\Games\\GTA 6".to_owned(), "D:\\Games\\GTA 6\\Game Files".to_owned(), "D:\\Games\\GTA 6\\DukkanGames Port".to_owned())
        );
    }

    #[test]
    fn memory_tier_parity_and_large_pages_gate() {
        assert_eq!(rate_vram_tier(16.0), "ok");
        assert_eq!(rate_vram_tier(8.0), "good");
        assert_eq!(rate_vram_tier(6.0), "tight");
        assert_eq!(rate_vram_tier(4.0), "bad");

        assert_eq!(rate_ram_tier(32.0), "ok");
        assert_eq!(rate_ram_tier(16.0), "good");
        assert_eq!(rate_ram_tier(12.0), "tight");
        assert_eq!(rate_ram_tier(8.0), "bad");

        assert_eq!(combine_conservative_tier("ok", "tight"), "tight");
        assert_eq!(combine_conservative_tier("good", "bad"), "bad");

        assert!(enable_large_pages_admin(16.0).is_err());
        #[cfg(windows)]
        assert!(enable_large_pages_admin(32.0).is_ok());
    }

    #[test]
    fn assert_target_is_not_hdd_blocks_hdd_and_relative_allows_ssd_and_unknown() {
        struct FixedMedia(DriveMediaKind);
        impl DriveMediaProvider for FixedMedia {
            fn drive_media_kind(&self, _path: &Path) -> DriveMediaKind {
                self.0
            }
            fn has_any_ssd(&self) -> bool {
                true
            }
        }
        assert!(assert_target_is_not_hdd_with(Path::new("relative\\dir"), &FixedMedia(DriveMediaKind::Ssd)).is_err());
        assert!(assert_target_is_not_hdd_with(Path::new(r"E:\GTA 6\Game Files"), &FixedMedia(DriveMediaKind::Hdd)).is_err());
        assert!(assert_target_is_not_hdd_with(Path::new(r"G:\GTA 6\Game Files"), &FixedMedia(DriveMediaKind::Ssd)).is_ok());
        assert!(assert_target_is_not_hdd_with(Path::new(r"F:\GTA 6\Game Files"), &FixedMedia(DriveMediaKind::Unknown)).is_ok());
    }
}
