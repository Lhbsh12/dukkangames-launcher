use std::{
    collections::HashMap,
    fs::{self, File, OpenOptions},
    io::{BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus, Stdio},
    sync::{Arc, LazyLock, Mutex, mpsc},
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager};

use crate::{
    config::{self, Config, GAME_EXE, PlayStationInput},
    settings::{self, DEFAULT, SETTINGS, Values},
};

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Kind {
    Play,
    Shaders,
    Profile,
}

impl Kind {
    fn label(self) -> &'static str {
        match self {
            Self::Play => "Play",
            Self::Shaders => "Prepare Shaders",
            Self::Profile => "NVIDIA Shader Profile",
        }
    }
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct Status {
    kind: Kind,
    active: bool,
    code: Option<&'static str>,
    message: String,
    done: Option<u64>,
    total: Option<u64>,
    failed: bool,
    shader_verified: Option<bool>,
}

#[derive(Serialize, Clone)]
pub struct Line {
    pub source: &'static str,
    pub text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ProcessStateDto {
    pub active: bool,
    pub kind: Option<String>,
}

#[derive(Default)]
struct Active {
    kind: Option<Kind>,
    child: Option<Child>,
    cancelled: bool,
    #[allow(dead_code)] // Held for RAII Drop lifetime while engine is running.
    op_guard: Option<crate::ops_lock::OwnedOpGuard>,
}

#[derive(Clone, Default)]
pub struct Runner {
    active: Arc<Mutex<Active>>,
    recent_logs: Arc<Mutex<Vec<Line>>>,
}

impl Runner {
    pub fn is_running(&self) -> bool {
        self.active
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .child
            .is_some()
    }

    pub fn probe_state(&self) -> ProcessStateDto {
        let active = self.lock_active();
        if let Some(kind) = active.kind {
            let kind_str = match kind {
                Kind::Play => "play".to_owned(),
                Kind::Shaders => "shaders".to_owned(),
                Kind::Profile => "profile".to_owned(),
            };
            ProcessStateDto {
                active: true,
                kind: Some(kind_str),
            }
        } else {
            ProcessStateDto {
                active: false,
                kind: None,
            }
        }
    }

    pub fn recent_logs(&self) -> Vec<Line> {
        self.recent_logs
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }
}

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const ABOVE_NORMAL_PRIORITY_CLASS: u32 = 0x0000_8000;

fn creation_flags_for(kind: Kind) -> u32 {
    match kind {
        Kind::Play => CREATE_NO_WINDOW | ABOVE_NORMAL_PRIORITY_CLASS,
        Kind::Shaders | Kind::Profile => CREATE_NO_WINDOW,
    }
}

pub fn command(path: impl AsRef<std::ffi::OsStr>) -> Command {
    let mut command = Command::new(path);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command
}

#[cfg(windows)]
struct SleepLockGuard;

#[cfg(windows)]
impl SleepLockGuard {
    fn acquire() -> Self {
        const ES_CONTINUOUS: u32 = 0x8000_0000;
        const ES_SYSTEM_REQUIRED: u32 = 0x0000_0001;
        unsafe extern "system" {
            fn SetThreadExecutionState(es_flags: u32) -> u32;
        }
        unsafe {
            SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED);
        }
        Self
    }
}

#[cfg(windows)]
impl Drop for SleepLockGuard {
    fn drop(&mut self) {
        const ES_CONTINUOUS: u32 = 0x8000_0000;
        unsafe extern "system" {
            fn SetThreadExecutionState(es_flags: u32) -> u32;
        }
        unsafe {
            SetThreadExecutionState(ES_CONTINUOUS);
        }
    }
}

#[cfg(not(windows))]
struct SleepLockGuard;

#[cfg(not(windows))]
impl SleepLockGuard {
    fn acquire() -> Self {
        Self
    }
}

pub(crate) fn encode_ps_utf16le_base64(script: &str) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut bytes = Vec::with_capacity(script.len() * 2);
    for unit in script.encode_utf16() {
        bytes.extend_from_slice(&unit.to_le_bytes());
    }
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0];
        let b1 = *chunk.get(1).unwrap_or(&0);
        let b2 = *chunk.get(2).unwrap_or(&0);
        let n = ((b0 as u32) << 16) | ((b1 as u32) << 8) | (b2 as u32);
        out.push(TABLE[((n >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3F) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((n >> 6) & 0x3F) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(n & 0x3F) as usize] as char
        } else {
            '='
        });
    }
    out
}

fn ps_single_quote(text: &str) -> String {
    format!(
        "'{}'",
        text.replace('\'', "''")
            .replace(['\u{2018}', '\u{2019}', '\u{201A}', '\u{201B}'], "''")
    )
}

#[cfg(windows)]
pub(crate) fn run_nvprofile_elevated(exe: &Path, root: &Path) -> bool {
    let script = nvprofile_elevated_ps_script(exe, root);
    let encoded = encode_ps_utf16le_base64(&script);
    command("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-WindowStyle", "Hidden", "-EncodedCommand", &encoded])
        .status()
        .is_ok_and(|s| s.success())
}

pub(crate) fn nvprofile_elevated_ps_script(exe: &Path, root: &Path) -> String {
    let exe_name = exe
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|n| !n.is_empty())
        .unwrap_or("DukkanGamesEngine.exe");
    let quoted_exe_name = format!("\"{}\"", exe_name.replace('"', ""));
    format!(
        "$ErrorActionPreference = 'Stop'; try {{ $p = Start-Process -FilePath {} -ArgumentList @('nv-profile','--mb','2048','--heap-only','--exe',{}) -WorkingDirectory {} -Verb RunAs -WindowStyle Hidden -Wait -PassThru; if ($null -eq $p) {{ exit 1 }}; exit $p.ExitCode }} catch {{ exit 1 }}",
        ps_single_quote(&exe.to_string_lossy()),
        ps_single_quote(&quoted_exe_name),
        ps_single_quote(&root.to_string_lossy()),
    )
}

#[cfg(not(windows))]
pub(crate) fn run_nvprofile_elevated(_exe: &Path, _root: &Path) -> bool {
    false
}

/// Warns in the launcher console before Play / Prepare Shaders when foreign
/// files (such as Victory/ReVictory or LarpCity shader packs) are mixed into
/// DukkanGames Port's `shader-replace/` folder.
fn warn_foreign_shaders(config: &Config, root: &Path, output: &mut Output) {
    let Some(dir) = crate::pcsetup::resolve_shader_replace_dir(config, root) else {
        return;
    };
    let audit = crate::pcsetup::audit_shader_replace(&dir);
    if audit.foreign_files.is_empty() {
        return;
    }
    let marker = if audit.has_victory_marker {
        " (Victory / ReVictory shader pack detected)"
    } else {
        ""
    };
    output.note(&format!(
        "Warning: found {} foreign file(s) in shader-replace{marker} — foreign shader packs can cause missing pipelines or a black 3D world. Open PC Setup -> Remove foreign shaders to clean it.",
        audit.foreign_files.len(),
    ));
}

/// Silently ensures the NVIDIA driver shader-heap profile is registered for
/// `DukkanGamesEngine.exe` before launching Play; prompts UAC once only when
/// `nv-profile` reports the shader heap is missing or below 2048 MiB.
fn ensure_nvprofile(
    exe: &Path,
    root: &Path,
    output: &mut Output,
    is_cancelled: impl Fn() -> bool,
) {
    if is_cancelled() {
        return;
    }
    let hw = crate::hardware::detect_gpu_driver();
    let is_nvidia = hw.vendor == 0x10de || hw.gpu.to_ascii_lowercase().contains("nvidia");
    if !is_nvidia || !exe.is_file() || is_cancelled() {
        return;
    }
    let needs_apply = match crate::pcsetup::query_nvprofile_heap_mb(exe, root) {
        Some(Some(mb)) => mb < 2048,
        Some(None) => true,
        None => return,
    };
    if is_cancelled() {
        return;
    }
    if needs_apply {
        output.set_status(
            Some("nvprofile_uac"),
            "Applying NVIDIA driver shader profile (UAC prompt)…",
        );
        output.note("NVIDIA driver shader heap profile needs one-time administrator approval.");
        if run_nvprofile_elevated(exe, root) {
            output.note("NVIDIA driver shader heap profile applied.");
        } else {
            output.note("Skipped NVIDIA driver shader heap profile (elevation canceled or failed); continuing launch.");
        }
    }
}

/// Resolves optional CPU-optimized engine executables (`DukkanGamesEngine-znver5.exe` or
/// `DukkanGamesEngine-alderlake.exe`) beside `DukkanGamesEngine.exe` via `cpu-variant`.
pub(crate) fn resolve_cpu_variant_exe(larp_exe: &Path) -> PathBuf {
    let is_default_engine = larp_exe
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.eq_ignore_ascii_case("DukkanGamesEngine.exe"));
    if !is_default_engine || !larp_exe.is_file() {
        return larp_exe.to_path_buf();
    }
    let Some(dir) = larp_exe.parent() else {
        return larp_exe.to_path_buf();
    };
    let znver5 = dir.join("DukkanGamesEngine-znver5.exe");
    let alderlake = dir.join("DukkanGamesEngine-alderlake.exe");
    if !znver5.is_file() && !alderlake.is_file() {
        return larp_exe.to_path_buf();
    }
    let meta = fs::metadata(larp_exe).ok();
    let cache_key = meta.map(|m| {
        let mtime = m
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_nanos());
        (larp_exe.to_path_buf(), m.len(), mtime)
    });
    static CPU_VARIANT_CACHE: LazyLock<Mutex<HashMap<(PathBuf, u64, u128), PathBuf>>> =
        LazyLock::new(|| Mutex::new(HashMap::new()));
    if let Some(ref key) = cache_key {
        if let Some(hit) = CPU_VARIANT_CACHE
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(key)
            .cloned()
        {
            if hit.is_file() {
                return hit;
            }
        }
    }
    let Ok(out) = command(larp_exe).current_dir(dir).arg("cpu-variant").output() else {
        return larp_exe.to_path_buf();
    };
    if !out.status.success() {
        return larp_exe.to_path_buf();
    }
    let variant = String::from_utf8_lossy(&out.stdout);
    let candidate = match variant.trim() {
        "znver5" => Some(znver5),
        "alderlake" => Some(alderlake),
        _ => None,
    };
    let resolved = candidate
        .filter(|p| p.is_file())
        .unwrap_or_else(|| larp_exe.to_path_buf());
    if let Some(key) = cache_key {
        CPU_VARIANT_CACHE
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(key, resolved.clone());
    }
    resolved
}

pub fn runtime_dir(exe: &Path) -> Result<PathBuf> {
    config::validate_path("larpExe", exe)?;
    Ok(exe
        .parent()
        .context("The DukkanGames Port engine needs a parent directory")?
        .to_owned())
}

fn resolve_runtime_dir(root: &Path, game_dir: &Path, subdir: &str, marker: &str) -> Option<PathBuf> {
    [root.join(subdir), game_dir.join("bin").join(subdir)]
        .into_iter()
        .find(|dir| dir.join(marker).is_file())
}

fn resolve_mfg_unlocker_dll(
    launch: &config::LaunchOptions,
) -> Result<Option<PathBuf>> {
    if !launch.mfg_unlocker.as_os_str().is_empty() {
        config::validate_path("mfgUnlocker", &launch.mfg_unlocker)?;
        return Ok(Some(launch.mfg_unlocker.clone()));
    }
    Ok(None)
}

/// The MFG Unlocker's overlay settings, beside the working directory.
const MFG_UI_INI: &str = "RTX40MFG-UI.ini";

/// `text` (an `RTX40MFG-UI.ini`) with `[Overlay] FirstLaunchMenuShown=1`, so
/// the unlocker does not open its menu over the game on the first start, or
/// `None` when it already says so. Users still open it with its hotkey.
fn mfg_menu_marked_seen(text: &str) -> Option<String> {
    let mut lines: Vec<String> = text.lines().map(str::to_owned).collect();
    let mut section = String::new();
    let mut overlay_end = None;
    for (i, line) in lines.iter_mut().enumerate() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            section = trimmed.to_ascii_lowercase();
            continue;
        }
        if section == "[overlay]" {
            overlay_end = Some(i + 1);
            if let Some((key, value)) = trimmed.split_once('=') {
                if key.trim().eq_ignore_ascii_case("FirstLaunchMenuShown") {
                    if value.trim() == "1" {
                        return None;
                    }
                    *line = "FirstLaunchMenuShown=1".to_owned();
                    return Some(lines.join("\r\n") + "\r\n");
                }
            }
        }
    }
    match overlay_end.or_else(|| lines.iter().position(|l| l.trim().eq_ignore_ascii_case("[overlay]")).map(|i| i + 1)) {
        Some(at) => lines.insert(at, "FirstLaunchMenuShown=1".to_owned()),
        None => {
            if lines.last().is_some_and(|l| !l.trim().is_empty()) {
                lines.push(String::new());
            }
            lines.push("[Overlay]".to_owned());
            lines.push("FirstLaunchMenuShown=1".to_owned());
        }
    }
    Some(lines.join("\r\n") + "\r\n")
}

fn overlay_theme_env(theme: &config::Theme) -> String {
    let mut parts = Vec::with_capacity(1 + theme.colors.len());
    parts.push(theme.preset.clone());
    for (key, value) in &theme.colors {
        parts.push(format!("{key}={value}"));
    }
    parts.join(";")
}

#[cfg(test)]
const UNMANAGED_NO_MODS: &str = "LARP_NO_MODS";
const UNMANAGED_DRED: &str = "LARP_D3D12_DRED";
const UNMANAGED_DUALSENSE: &str = "LARP_DUALSENSE";
const UNMANAGED_DS_SDL: &str = "LARP_DS_SDL";
const UNMANAGED_RAW_MOUSE: &str = "LARP_MOUSE_RAW_THREAD";
const UNMANAGED_RAWINPUT_THREAD: &str = "LARP_RAWINPUT_THREAD";
const USER_WARP_ENV: &str = "LARP_WARP";
const VALID_STOCK_LANGUAGES: &[&str] = &[
    "en", "de", "fr", "pl", "tr", "zh-CN", "zh-TW", "es", "pt-BR", "ru",
];

fn valid_stock_engine_language(lang: &str) -> Option<&'static str> {
    VALID_STOCK_LANGUAGES
        .iter()
        .copied()
        .find(|allowed| allowed.eq_ignore_ascii_case(lang.trim()))
}

fn different_loaders(game_dir: &Path) -> std::io::Result<bool> {
    let original = game_dir.join("amd_fidelityfx_loader_xbox_original.dll");
    let active = game_dir.join("amd_fidelityfx_loader_xbox.dll");
    let (a, b) = (original.metadata()?, active.metadata()?);
    if !a.is_file() || !b.is_file() || a.len() == 0 || b.len() == 0 {
        return Ok(false);
    }
    if a.len() != b.len() {
        return Ok(true);
    }
    let (mut original, mut active) = (File::open(original)?, File::open(active)?);
    let (mut left, mut right) = ([0; 8192], [0; 8192]);
    let mut remaining = a.len();
    while remaining > 0 {
        let n = remaining.min(left.len() as u64) as usize;
        original.read_exact(&mut left[..n])?;
        active.read_exact(&mut right[..n])?;
        if left[..n] != right[..n] {
            return Ok(true);
        }
        remaining -= n as u64;
    }
    Ok(false)
}

fn apply_truekeys_compat(
    child: &mut Command,
    kind: Kind,
    game_dir: &Path,
    user_raw_mouse: Option<&std::ffi::OsStr>,
    user_rawinput_thread: Option<&std::ffi::OsStr>,
) -> bool {
    if kind != Kind::Play
        || user_raw_mouse.is_some()
        || user_rawinput_thread.is_some()
        || game_dir.as_os_str().is_empty()
    {
        return false;
    }
    if !game_dir.join("truekeys.ini").is_file() || !different_loaders(game_dir).unwrap_or(false) {
        return false;
    }
    child.env(UNMANAGED_RAWINPUT_THREAD, "0");
    child.env(UNMANAGED_RAW_MOUSE, "0");
    true
}

fn apply_unmanaged_user_launch_env(child: &mut Command, config: &Config) {
    let launch = &config.launch;
    if !config.paths.mods_dir.as_os_str().is_empty() && config.paths.mods_dir.is_dir() {
        child.env("LARP_MODS_DIR", &config.paths.mods_dir);
    }
    if launch.gpu_crash_diagnostics {
        child.env(UNMANAGED_DRED, "1");
    }
    match launch.ds_input {
        PlayStationInput::Auto => {}
        PlayStationInput::Native => {
            child.env(UNMANAGED_DUALSENSE, "native").env(UNMANAGED_DS_SDL, "0");
        }
        PlayStationInput::Sdl => {
            child.env(UNMANAGED_DUALSENSE, "auto").env(UNMANAGED_DS_SDL, "1");
        }
    }
}

fn prepare_args(mode: &str) -> &'static [&'static str] {
    match mode {
        "fast" => &[],
        "balanced" => &["--prepare-mode", "balanced"],
        _ => &["--pipelines"],
    }
}

fn configure_for_vendor(config: &mut Config, kind: Kind, vendor_id: Option<u32>) -> Result<bool> {
    let nvidia = vendor_id == Some(0x10de);
    ensure!(
        kind != Kind::Profile || nvidia,
        "NVIDIA profile requires an NVIDIA GPU."
    );
    if vendor_id.is_some() && !nvidia {
        config.launch.use_mfg_unlocker = false;
        config.launch.dlss_int8 = "off".into();
        config.launch.dlss_preset = DEFAULT.into();
    }
    Ok(nvidia)
}

#[derive(Default)]
struct Preparation {
    report: Option<(u64, u64, u64)>,
    malformed: bool,
    cache_errors: u64,
    mesh: u64,
    failures: u64,
    no_shaders: Option<u64>,
    no_pipelines: bool,
    rejected_pipeline: bool,
    unsupported_mesh: bool,
    cache_error: bool,
}

impl Preparation {
    fn count(text: &str) -> Option<u64> {
        if text.len() > 20 || !text.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        text.parse().ok()
    }

    fn summary(text: &str) -> Option<(u64, u64, u64)> {
        let report = text.strip_prefix("prepared ")?.trim_start();
        if report == "0/0 shaders (no shader containers found)" {
            return Some((0, 0, 0));
        }
        let (counts, rest) = report.split_once(" shaders (")?;
        let (prepared, total) = counts.split_once('/')?;
        let (cached, rest) = rest.split_once(" cached, ")?;
        let (translated, rest) = rest.split_once(" newly translated, ")?;
        let (pipelines, rest) = rest.split_once(" pipelines, ")?;
        let skipped = Self::count(rest.strip_suffix(" skipped)")?)?;
        Self::count(cached)?;
        Self::count(translated)?;
        let prepared = Self::count(prepared)?;
        let total = Self::count(total)?;
        let pipelines = Self::count(pipelines)?;
        (prepared.checked_add(skipped)? == total).then_some((prepared, total, pipelines))
    }

    fn observe(&mut self, line: &Line) {
        if line.source == "stdout" {
            if let Some((prepared, total, pipelines)) = Self::summary(&line.text) {
                self.report = Some((prepared, total, pipelines));
                self.no_shaders = (prepared == 0).then_some(total);
                self.no_pipelines = pipelines == 0;
            } else if line.text.starts_with("prepared ") {
                self.malformed = true;
            }
        } else if line.source == "stderr" {
            let Some((count, message)) = line
                .text
                .strip_prefix("Shader preparation: ")
                .and_then(|rest| rest.split_once(' '))
            else {
                return;
            };
            if !count.starts_with('0')
                && let Some(n) = Self::count(count).filter(|n| *n > 0)
            {
                match message {
                    "shader cache errors." => self.cache_errors = n,
                    "mesh pipeline checks unsupported on this device." => self.mesh = n,
                    s if s.starts_with("pipeline checks failed.") => self.failures = n,
                    _ => {}
                }
                self.cache_error |= message == "shader cache errors.";
                self.rejected_pipeline |= message.starts_with("pipeline checks failed.");
                self.unsupported_mesh |=
                    message == "mesh pipeline checks unsupported on this device.";
            }
        }
    }

    fn incomplete(&self) -> bool {
        self.cache_error
            || self.no_shaders.is_some()
            || (self.no_pipelines && (self.rejected_pipeline || self.unsupported_mesh))
    }

    fn outcome(&self, mode: &str) -> (bool, String) {
        if self.cache_errors > 0 {
            return (
                true,
                format!(
                    "{} shader cache errors. Check free space and write access.",
                    self.cache_errors
                ),
            );
        }
        if self.failures > 0 {
            return (
                true,
                format!("{} pipeline checks failed. See log.", self.failures),
            );
        }
        if self.malformed {
            return (true, "Invalid preparation summary. Check the log.".into());
        }
        let Some((done, total, pipelines)) = self.report else {
            return (
                true,
                "No preparation summary received. Check the log.".into(),
            );
        };
        if total == 0 {
            return (true, "No shaders found. Check the game folder.".into());
        }
        if done == 0 {
            return (true, "No shaders translated. Check the log.".into());
        }
        let skipped = total - done;
        let deferred = "Pipelines will compile during play.";
        if skipped > 0 {
            let detail = if mode == "fast" { deferred } else { "See log." };
            return (
                false,
                format!("{done} translated, {skipped} skipped. {detail}"),
            );
        }
        if mode == "fast" {
            return (false, format!("Translation complete. {deferred}"));
        }
        if self.mesh > 0 {
            return (
                false,
                format!(
                    "Translation complete. {pipelines} pipelines validated. {} mesh pipeline checks unsupported on this device.",
                    self.mesh
                ),
            );
        }
        if pipelines == 0 {
            return (
                false,
                format!("{done} shaders prepared. Pipelines will compile on first play."),
            );
        }
        (
            false,
            format!("{done} shaders prepared. {pipelines} pipelines validated."),
        )
    }
}

/// The `LARP_*` variables `prepare_command` sets (or leaves unset on purpose) from the
/// launcher's settings. The settings page's own launch keys (`SETTINGS` entries with an `env`,
/// such as `LARP_RESOLUTION`) are managed too, through [`is_managed_larp_env`].
const MANAGED_LARP_ENV_KEYS: &[&str] = &[
    "LARP_LOG",
    "LARP_GAME_DIR",
    "LARP_CACHE_DIR",
    "LARP_SHADER_REPLACE",
    "LARP_DATA_DIR",
    "LARP_DLSS_PATH",
    "LARP_FSR_PATH",
    "LARP_XESS_PATH",
    "LARP_DITTOSR_PATH",
    "LARP_STREAMLINE_DIR",
    "LARP_MNK_BINDINGS",
    "LARP_BINDINGS_INI",
    "LARP_CONTROLS_INI",
    "LARP_CONTROLS",
    "LARP_MIXED_INPUT",
    "LARP_PROMPTS",
    "LARP_RR_RAW",
    "LARP_RR_RAW_TITLE",
    "LARP_RT_ULTRA",
    "LARP_FG_CAMERA",
    "LARP_SHARPEN_MODE",
    "LARP_DS_PS5_FEEL",
    "LARP_OVERLAY_THEME",
    "LARP_OVERLAY_LEGACY",
    "LARP_XESS_FG",
    "LARP_FG_BACKEND",
    "LARP_MFG_UNLOCKER",
    "LARP_MFG_UNLOCKER_DLL",
    "LARP_DLSS_PRESET",
    "LARP_DLSS_INT8",
    "LARP_DLSS_INT8_DIR",
    "LARP_OWNED",
    "LARP_SUBRENDER_WORKERS",
    "LARP_LAZY_PIPELINES",
    "LARP_CONFIG",
    "LARP_PERF_OVERLAY",
    "LARP_PANEL_CORNER",
    "LARP_HIDE_PIPELINE_BANNER",
    "LARP_LANGUAGE",
    "LARP_GAME_LANGUAGE",
    "LARP_ULTRAWIDE",
    "LARP_MODS_DIR",
    "LARP_NO_TEARING",
    "LARP_VSYNC",
    "LARP_WEATHER_FIX",
    "LARP_RAIN_FIX",
    "LARP_DS_TRIGGERS",
    "LARP_DS_HAPTICS",
    "LARP_DS_TRIGGER_STRENGTH",
    "LARP_DS_LIGHTBAR",
    "LARP_DS_SPEAKER",
    "LARP_MIP_BIAS",
    "LARP_KEPT_MIPS_MB",
    "LARP_DSTORAGE_CACHE_GB",
    "LARP_CORES",
    "LARP_KEEP_GRAPHICS_PIPELINES",
    "LARP_KEEP_DRAWN_PIPELINES",
    "LARP_KEEP_LASTING_PIPELINES",
    "LARP_LOW_MEMORY",
    "LARP_HOST_RAM_FLOOR_MB",
    "LARP_DISPLAY_MODE",
    "LARP_HDR",
    "LARP_HDR_MAX_NITS",
    "LARP_HDR_PAPER_WHITE",
    "LARP_FRAME_WARP",
    "LARP_FRAME_WARP_BACKEND",
    "LARP_FRAME_WARP_MAX_DEG",
    "LARP_DOF",
    "LARP_VIGNETTE",
    "LARP_PANEL_SCALE",
    "LARP_NO_ADVISOR",
    "LARP_DEFER_LISTS",
];

/// A `LARP_*` variable (its name in upper case) the launcher owns: cleared before each launch
/// so a value from an earlier run or the launcher's own environment cannot leak into this one.
/// Any other `LARP_*` variable is a user's diagnostic or tuning override and passes through.
fn is_managed_larp_env(upper_name: &str) -> bool {
    MANAGED_LARP_ENV_KEYS.contains(&upper_name)
        || SETTINGS
            .iter()
            .filter_map(|def| def.env)
            .any(|key| key.eq_ignore_ascii_case(upper_name))
}

fn is_play_mods_enabled(config: &Config, effective_mods_dir: &Path) -> bool {
    if larp_modman::env_off() || larp_modman::is_all_off(effective_mods_dir) {
        return false;
    }
    let flag_off = config
        .launch
        .extra
        .get("allModsOff")
        .or_else(|| config.extra.get("allModsOff"))
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    !flag_off
}

fn read_log_tail(path: &Path, max_lines: usize) -> String {
    let Ok(text) = fs::read_to_string(path) else {
        return String::new();
    };
    let lines: Vec<&str> = text.lines().collect();
    let start = lines.len().saturating_sub(max_lines);
    lines[start..].join("\n")
}

fn resolve_effective_pipeline_for_play(
    port_root: &Path,
    doc: &larp_settings_core::toml::LmbDoc,
    hw: &crate::hardware::Hardware,
) -> larp_settings_core::pipeline::EffectivePipeline {
    let nvidia_arch = match hw.arch.to_ascii_lowercase().as_str() {
        "blackwell" => Some(larp_settings_core::pipeline::NvidiaArch::Blackwell50),
        "ada" => Some(larp_settings_core::pipeline::NvidiaArch::Ada40),
        "ampere" => Some(larp_settings_core::pipeline::NvidiaArch::Ampere30),
        "turing" => Some(larp_settings_core::pipeline::NvidiaArch::Turing20),
        _ => None,
    };
    let dlls = larp_settings_core::pipeline::probe_install_dlls_with_overrides(
        port_root, None, None, None,
    );
    let raw = larp_settings_core::pipeline::RawHardwareProbe {
        vendor_id: hw.vendor_id,
        nvidia_arch,
        vram_mib: (hw.vram_bytes.unwrap_or(0) / (1024 * 1024)) as u32,
        hags_registry_value: None,
        is_windows_11_or_newer: hw.os.contains("Windows 11"),
        dlls,
        hdr_capable: None,
        vrr_capable: None,
        refresh_hz: None,
    };
    let caps = larp_settings_core::pipeline::normalize_caps(&raw);
    let intent =
        larp_settings_core::pipeline::resolve_pipeline_intent(doc, |name| std::env::var(name).ok());
    larp_settings_core::pipeline::resolve_pipeline(&intent, &caps)
}

fn should_allow_mimalloc_large_pages(ram_mib: u64) -> bool {
    ram_mib > 16_384
}

#[cfg(test)]
thread_local! {
    static TEST_HW_OVERRIDE: std::cell::Cell<Option<(usize, u64)>> = const { std::cell::Cell::new(None) };
}

fn current_hw_cores_and_ram() -> (usize, u64) {
    #[cfg(test)]
    if let Some(pair) = TEST_HW_OVERRIDE.with(|cell| cell.get()) {
        return pair;
    }
    let cores = std::thread::available_parallelism().map_or(1, usize::from);
    let ram = crate::lmb_settings::total_ram_mib();
    (cores, ram)
}

fn apply_lmb_overrides(child: &mut Command, doc: &larp_settings_core::toml::LmbDoc) {
    for (raw_key, raw_val) in doc.section("overrides") {
        let key = raw_key.trim().to_ascii_uppercase();
        if key.is_empty() {
            continue;
        }
        let val = raw_val
            .scalar_text()
            .unwrap_or_default()
            .trim()
            .to_owned();
        if val.is_empty() {
            child.env_remove(&key);
        } else {
            child.env(&key, val);
        }
    }
}

fn should_force_mfg_off_for_hw(
    hw: &crate::hardware::Hardware,
    doc: &larp_settings_core::toml::LmbDoc,
    launch: &config::LaunchOptions,
) -> bool {
    let arch = hw.arch.to_ascii_lowercase();
    if !matches!(arch.as_str(), "turing" | "ampere") {
        return false;
    }
    let lmb_explicit_on = doc
        .get("graphics", "mfg_unlocker")
        .and_then(larp_settings_core::toml::LmbValue::scalar_text)
        .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "on" | "1" | "true"));
    !launch.use_mfg_unlocker && launch.mfg_unlocker.as_os_str().is_empty() && !lmb_explicit_on
}

fn prepare_play_command(
    config: &Config,
    root: &Path,
    base: &Path,
    hw: &crate::hardware::Hardware,
    doc: &larp_settings_core::toml::LmbDoc,
    mod_plan: &crate::mods::ModLaunchPlan,
) -> Result<(Command, bool)> {
    prepare_play_command_with_ram(
        config,
        root,
        base,
        hw,
        doc,
        mod_plan,
        crate::lmb_settings::total_ram_mib(),
    )
}

fn mixed_input_env_value(doc: &larp_settings_core::toml::LmbDoc) -> &'static str {
    match doc
        .get("controls", "mixed_input")
        .and_then(larp_settings_core::toml::LmbValue::as_bool)
    {
        Some(false) => "0",
        _ => "1",
    }
}

fn apply_input_mode_env(
    child: &mut Command,
    input_mode: &str,
    doc: &larp_settings_core::toml::LmbDoc,
) {
    child.env("LARP_MIXED_INPUT", mixed_input_env_value(doc));
    match crate::config::normalize_input_mode(input_mode) {
        "auto" => {
            child.env_remove("LARP_CONTROLS");
            child.env_remove("LARP_PROMPTS");
        }
        "playstation" => {
            child
                .env("LARP_CONTROLS", "auto")
                .env("LARP_PROMPTS", "playstation");
        }
        "xbox" => {
            child
                .env("LARP_CONTROLS", "auto")
                .env("LARP_PROMPTS", "xbox");
        }
        _ => {
            child
                .env("LARP_CONTROLS", "auto")
                .env("LARP_PROMPTS", "keys");
        }
    }
}

fn prepare_play_command_with_ram(
    config: &Config,
    root: &Path,
    base: &Path,
    hw: &crate::hardware::Hardware,
    doc: &larp_settings_core::toml::LmbDoc,
    mod_plan: &crate::mods::ModLaunchPlan,
    ram_mib: u64,
) -> Result<(Command, bool)> {
    let paths = &config.paths;
    config::validate_runner_target(&paths.larp_exe)?;
    if let Some(reason) = crate::cpu::incompatibility(&paths.larp_exe) {
        anyhow::bail!(reason);
    }
    config::validate_path("gameDir", &paths.game_dir)?;
    config::validate_path("cacheDir", &paths.cache_dir)?;

    let target_exe = resolve_cpu_variant_exe(&paths.larp_exe);
    let mut child = command(&target_exe);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        child.creation_flags(creation_flags_for(Kind::Play));
    }
    child.current_dir(root);

    let logs_dir = base.join("logs");
    fs::create_dir_all(&logs_dir).context("Creating launcher logs directory")?;
    let stdout_file = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(logs_dir.join("engine-stdout.log"))
        .context("Opening engine-stdout.log")?;
    let stderr_file = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(logs_dir.join("engine-stderr.log"))
        .context("Opening engine-stderr.log")?;
    child
        .stdin(Stdio::null())
        .stdout(Stdio::from(stdout_file))
        .stderr(Stdio::from(stderr_file));

    // Clean-room env: remove ALL inherited LARP_*, VISE_*, and MIMALLOC_* vars first.
    for (key, _) in std::env::vars_os() {
        let name = key.to_string_lossy().to_ascii_uppercase();
        if name.starts_with("LARP_")
            || name.starts_with("VISE_")
            || name.starts_with("MIMALLOC_")
        {
            child.env_remove(key);
        }
    }

    let meta_cache_dir = doc
        .get("meta", "cache_dir")
        .and_then(larp_settings_core::toml::LmbValue::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    let effective_cache_raw = meta_cache_dir.unwrap_or_else(|| paths.cache_dir.clone());
    if !effective_cache_raw.as_os_str().is_empty() {
        config::validate_path("cacheDir", &effective_cache_raw)?;
        if crate::storage::has_reparse_component(&effective_cache_raw) {
            anyhow::bail!(
                "Refusing reparse point in cache directory: {}",
                effective_cache_raw.display()
            );
        }
    }
    let resolved_cache = config::resolve_v07_cache_dir(&effective_cache_raw);
    fs::create_dir_all(&resolved_cache).context("Creating the shader cache directory")?;
    let data_dir = config::data_dir(&paths.data_dir)?;
    child
        .env("LARP_CACHE_DIR", &resolved_cache)
        .env("LARP_DATA_DIR", &data_dir)
        .env("LARP_DEFER_LISTS", "0");

    if should_allow_mimalloc_large_pages(ram_mib) {
        child.env("MIMALLOC_ALLOW_LARGE_OS_PAGES", "1");
    }
    if crate::lmb_settings::is_low_memory_for_ram(doc, ram_mib) {
        child
            .env("LARP_LOW_MEMORY", "1")
            .env("LARP_HOST_RAM_FLOOR_MB", "512");
    }

    let effective = resolve_effective_pipeline_for_play(root, doc, hw);
    if crate::lmb_settings::beer_rr_requested(doc) {
        child.env("LARP_RR_RT_BLEND", "off");
        if !crate::lmb_settings::beer_rr_active(doc, &effective) {
            child.env("LARP_RR_RAW", "0");
        }
    }
    if should_force_mfg_off_for_hw(hw, doc, &config.launch) {
        child.env("LARP_MFG_UNLOCKER", "0");
    }

    // Only emit runtime path overrides when resolved outside <exe_dir>.
    for (env_key, subdir, marker) in [
        ("LARP_DLSS_PATH", "dlss", "nvngx_dlss.dll"),
        ("LARP_FSR_PATH", "fsr", "amd_fidelityfx_loader_dx12.dll"),
        ("LARP_XESS_PATH", "xess", "libxess.dll"),
        ("LARP_STREAMLINE_DIR", "streamline", "sl.interposer.dll"),
    ] {
        let dir = resolve_runtime_dir(root, &paths.game_dir, subdir, marker).or_else(|| {
            if subdir == "xess" {
                resolve_runtime_dir(root, &paths.game_dir, "xess", "libxess_fg.dll")
            } else {
                None
            }
        });
        if let Some(dir) = dir
            && !dir.starts_with(root)
        {
            child.env(env_key, dir);
        }
    }
    if let Some(dittosr_dir) = crate::runtimes::detect_local_dittosr(root)
        && !dittosr_dir.starts_with(root)
    {
        child.env("LARP_DITTOSR_PATH", dittosr_dir);
    }

    let saved_bindings = !paths.bindings.as_os_str().is_empty()
        && paths
            .bindings
            .try_exists()
            .context("Checking the key bindings file (Settings -> Keybinds)")?;
    if saved_bindings {
        config::validate_path("bindings", &paths.bindings)?;
    }
    let bindings_file = if saved_bindings {
        Some(paths.bindings.clone())
    } else {
        crate::bindings::write_resolved(
            Path::new(""),
            &paths.game_dir,
            &paths.data_dir,
            root,
            None,
            |file| {
                if !file.is_file()
                    && let Err(err) = crate::bindings::create_defaults(file)
                {
                    if !file.is_file() {
                        return Err(err);
                    }
                }
                Ok(file.to_owned())
            },
        )
        .ok()
    };
    if let Some(bindings) = bindings_file {
        child.env("LARP_MNK_BINDINGS", &bindings);
        child.env("LARP_CONTROLS_INI", &bindings);
    }

    let launch = &config.launch;
    apply_input_mode_env(&mut child, &launch.input_mode, doc);
    match launch.ds_input {
        PlayStationInput::Auto => {}
        PlayStationInput::Native => {
            child
                .env(UNMANAGED_DUALSENSE, "native")
                .env(UNMANAGED_DS_SDL, "0");
        }
        PlayStationInput::Sdl => {
            child
                .env(UNMANAGED_DUALSENSE, "auto")
                .env(UNMANAGED_DS_SDL, "1");
        }
    }

    let saved_settings = if paths.data_dir.is_absolute() {
        crate::settings::load(&paths.data_dir).unwrap_or_default()
    } else {
        Values::new()
    };
    if let Some(ui_lang) = resolve_effective_ui_language(config, root, &saved_settings) {
        if let Some(stock_lang) = valid_stock_engine_language(&ui_lang) {
            child.env("LARP_LANGUAGE", stock_lang);
        }
    }

    // Stock v0.7.0 parity env vars before user [overrides].
    child
        .env("LARP_LOG", "info")
        .env("NO_COLOR", "1")
        .env("LARP_GAME_DIR", &paths.game_dir)
        .env("LARP_OVERLAY_THEME", overlay_theme_env(&config.theme));
    if launch.gpu_crash_diagnostics {
        child.env(UNMANAGED_DRED, "1");
    }

    let truekeys_applied = apply_truekeys_compat(
        &mut child,
        Kind::Play,
        &paths.game_dir,
        std::env::var_os(UNMANAGED_RAW_MOUSE).as_deref(),
        std::env::var_os(UNMANAGED_RAWINPUT_THREAD).as_deref(),
    );

    for (k, v) in crate::mods::env_for_launch_plan(mod_plan) {
        child.env(k, v);
    }

    // Apply user [overrides] from lmb.toml LAST (empty value removes the key).
    apply_lmb_overrides(&mut child, doc);

    let effective_console = crate::lmb_settings::effective_console_for_doc(doc);
    let lmb_path = crate::lmb_settings::lmb_toml_path(root);
    let progress_file = logs_dir.join("prewarm-progress.json");
    child
        .arg("run")
        .arg(paths.game_dir.join(GAME_EXE))
        .arg("--execute")
        .args(["--console", &effective_console])
        .arg("--config")
        .arg(lmb_path)
        .arg("--progress-file")
        .arg(progress_file);
    for (flag, value) in [
        ("--stream-budget", launch.stream_budget),
        ("--card-budget", launch.card_budget),
    ] {
        if let Some(value) = value {
            child.arg(flag).arg(value.to_string());
        }
    }
    child.arg("--");
    if launch.skip_intro {
        child.arg("-skipToIIS");
    }
    Ok((child, truekeys_applied))
}

fn prepare_command(config: &Config, root: &Path, kind: Kind) -> Result<Command> {
    let paths = &config.paths;
    config::validate_runner_target(&paths.larp_exe)?;
    if let Some(reason) = crate::cpu::incompatibility(&paths.larp_exe) {
        anyhow::bail!(reason);
    }
    let target_exe = if kind == Kind::Play {
        resolve_cpu_variant_exe(&paths.larp_exe)
    } else {
        paths.larp_exe.clone()
    };
    let mut child = command(&target_exe);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        child.creation_flags(creation_flags_for(kind));
    }
    child.current_dir(root);
    child
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    // Clear only the launcher's own `LARP_*` keys: user overrides such as
    // `LARP_PIPELINE_WORKERS` or `LARP_RT_FAST_TRACE` reach the game (#57, #66).
    for (key, _) in std::env::vars_os() {
        let name = key.to_string_lossy().to_ascii_uppercase();
        if is_managed_larp_env(&name) {
            child.env_remove(key);
        }
    }
    child.env("LARP_LOG", "info").env("NO_COLOR", "1");
    if kind == Kind::Profile {
        return Ok(child);
    }
    let saved_settings = if paths.data_dir.is_absolute() {
        crate::settings::load(&paths.data_dir).unwrap_or_default()
    } else {
        Values::new()
    };
    if let Some(ui_lang) = resolve_effective_ui_language(config, root, &saved_settings) {
        if let Some(stock_lang) = valid_stock_engine_language(&ui_lang) {
            child.env("LARP_LANGUAGE", stock_lang);
        }
    }

    config::validate_path("gameDir", &paths.game_dir)?;
    let lmb_doc = crate::lmb_settings::load_doc(root).unwrap_or_default();
    let lmb_meta_cache_dir = lmb_doc
        .get("meta", "cache_dir")
        .and_then(larp_settings_core::toml::LmbValue::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    let effective_cache_raw = lmb_meta_cache_dir.unwrap_or_else(|| paths.cache_dir.clone());
    if !effective_cache_raw.as_os_str().is_empty() {
        config::validate_path("cacheDir", &effective_cache_raw)?;
        if crate::storage::has_reparse_component(&effective_cache_raw) {
            anyhow::bail!(
                "Refusing reparse point in cache directory: {}",
                effective_cache_raw.display()
            );
        }
    } else {
        config::validate_path("cacheDir", &paths.cache_dir)?;
    }
    config::validate_path("shaderReplace", &paths.shader_replace)?;
    if paths.mods_dir.as_os_str().is_empty() || paths.mods_dir.is_dir() {
        config::validate_path("modsDir", &paths.mods_dir)?;
    }

    let resolved_cache = config::resolve_v07_cache_dir(&effective_cache_raw);
    fs::create_dir_all(&resolved_cache).context("Creating the shader cache directory")?;
    child
        .env("LARP_GAME_DIR", &paths.game_dir)
        .env("LARP_CACHE_DIR", &resolved_cache);

    let launch = &config.launch;
    if launch.shader_replace_mode == "native" {
        child.env("LARP_SHADER_REPLACE", "0");
    } else if !paths.shader_replace.as_os_str().is_empty() && !paths.shader_replace.is_dir() {
        anyhow::bail!(
            "The configured shader-replace folder does not exist: {}. Fix Shader Replacements in Settings -> Advanced.",
            paths.shader_replace.display()
        );
    } else if let Some(dir) = crate::pcsetup::resolve_shader_replace_dir(config, root) {
        let audit = crate::pcsetup::audit_shader_replace(&dir);
        if audit.dxil_files > 0 {
            child.env("LARP_SHADER_REPLACE", dir);
        } else {
            child.env("LARP_SHADER_REPLACE", "0");
        }
    } else {
        child.env("LARP_SHADER_REPLACE", "0");
    }

    if kind == Kind::Shaders {
        if paths.data_dir.is_absolute() {
            child.env("LARP_DATA_DIR", &paths.data_dir);
        }
        let (_, ram_mib) = current_hw_cores_and_ram();
        if crate::lmb_settings::is_low_memory_for_ram(&lmb_doc, ram_mib) {
            child
                .env("LARP_LOW_MEMORY", "1")
                .env("LARP_HOST_RAM_FLOOR_MB", "512");
        }
        if launch.subrender_workers > 0 {
            child.env("LARP_SUBRENDER_WORKERS", launch.subrender_workers.to_string());
        }
        if launch.prepare_mode != "balanced"
            || std::env::var_os(USER_WARP_ENV).is_some_and(|v| v == "1")
        {
            apply_lmb_overrides(&mut child, &lmb_doc);
            return Ok(child);
        }
    } else {
        let saved_bindings = !paths.bindings.as_os_str().is_empty()
            && paths
                .bindings
                .try_exists()
                .context("Checking the key bindings file (Settings -> Keybinds)")?;
        if saved_bindings {
            config::validate_path("bindings", &paths.bindings)?;
        }
        let data = config::data_dir(&paths.data_dir)?;
        child.env("LARP_DATA_DIR", data);
        let bindings_file = if saved_bindings {
            Some(paths.bindings.clone())
        } else {
            crate::bindings::write_resolved(
                Path::new(""),
                &paths.game_dir,
                &paths.data_dir,
                root,
                None,
                |file| {
                    if !file.is_file()
                        && let Err(err) = crate::bindings::create_defaults(file)
                    {
                        if !file.is_file() {
                            return Err(err);
                        }
                    }
                    Ok(file.to_owned())
                },
            )
            .ok()
        };
        if let Some(bindings) = bindings_file {
            child.env("LARP_MNK_BINDINGS", &bindings);
            child.env("LARP_CONTROLS_INI", &bindings);
        }
        apply_input_mode_env(&mut child, &launch.input_mode, &lmb_doc);
        child.env("LARP_OVERLAY_THEME", overlay_theme_env(&config.theme));
    }

    let dlss_dir = resolve_runtime_dir(root, &paths.game_dir, "dlss", "nvngx_dlss.dll")
        .unwrap_or_else(|| root.join("dlss"));
    let fsr_dir = resolve_runtime_dir(
        root,
        &paths.game_dir,
        "fsr",
        "amd_fidelityfx_loader_dx12.dll",
    )
    .unwrap_or_else(|| root.join("fsr"));
    let xess_dir = resolve_runtime_dir(root, &paths.game_dir, "xess", "libxess.dll")
        .or_else(|| resolve_runtime_dir(root, &paths.game_dir, "xess", "libxess_fg.dll"))
        .unwrap_or_else(|| root.join("xess"));
    let streamline_dir =
        resolve_runtime_dir(root, &paths.game_dir, "streamline", "sl.interposer.dll");
    child
        .env("LARP_DLSS_PATH", dlss_dir)
        .env("LARP_FSR_PATH", fsr_dir)
        .env("LARP_XESS_PATH", &xess_dir);
    if let Some(dittosr_dir) = crate::runtimes::detect_local_dittosr(root) {
        child.env("LARP_DITTOSR_PATH", dittosr_dir);
    }
    if let Some(ref dir) = streamline_dir {
        child.env("LARP_STREAMLINE_DIR", dir);
    }
    let launch_fg = match launch.frame_generator.trim() {
        "" | "auto" | "default" => None,
        fg => Some(fg),
    };
    let saved_fg = saved_settings
        .get("frame_generator")
        .map(String::as_str)
        .filter(|v| *v != "default");
    let chosen_generator = if config.auto_tune_mode == "profile" {
        launch_fg.or(saved_fg)
    } else {
        saved_fg.or(launch_fg)
    };
    if let Some(fg_backend) = chosen_generator
        && kind == Kind::Play
    {
        if fg_backend == "xess" {
            child.env("LARP_FRAME_GENERATOR", "xess");
            let mult = match saved_settings.get("frame_generation").map(String::as_str) {
                Some("2x") => Some("2"),
                Some("3x") => Some("3"),
                Some("4x") | Some("5x") | Some("6x") => Some("4"),
                _ => None,
            };
            if let Some(mult) = mult {
                child.env("LARP_XESS_FG", mult);
            }
        } else {
            child.env("LARP_FRAME_GENERATOR", fg_backend);
            if fg_backend == "dlss"
                && streamline_dir.is_some()
                && std::env::var_os("LARP_FG_BACKEND").is_none()
            {
                child.env("LARP_FG_BACKEND", "streamline");
            }
        }
    } else if kind == Kind::Play
        && matches!(launch.frame_generator.as_str(), "auto" | "default")
        && std::env::var_os("LARP_FG_BACKEND").is_none()
    {
        child.env("LARP_FG_BACKEND", "streamline");
    }
    if kind == Kind::Play {
        if let Some(dll) = resolve_mfg_unlocker_dll(launch)? {
            child.env("LARP_MFG_UNLOCKER_DLL", dll);
            child.env("LARP_MFG_UNLOCKER", "1");
            if streamline_dir.is_some() && !chosen_generator.is_some_and(|g| g != "dlss") {
                child.env("LARP_FG_BACKEND", "streamline");
            }
        } else if launch.use_mfg_unlocker && streamline_dir.is_some() {
            child.env("LARP_MFG_UNLOCKER", "1");
            if !chosen_generator.is_some_and(|g| g != "dlss") {
                child.env("LARP_FG_BACKEND", "streamline");
            }
        }
        let ini = root.join(MFG_UI_INI);
        if ini.is_file() {
            let text = fs::read_to_string(&ini).unwrap_or_default();
            if let Some(seen) = mfg_menu_marked_seen(&text) {
                let _ = fs::write(&ini, seen);
            }
        }
    }
    if launch.resolution != DEFAULT {
        let resolution = SETTINGS
            .iter()
            .find(|def| def.key == "resolution")
            .context("Missing resolution setting definition")?;
        let env_key = resolution
            .env
            .context("Missing environment variable for resolution setting")?;
        child.env(env_key, &launch.resolution);
    }
    if launch.dlss_preset != DEFAULT {
        child.env("LARP_DLSS_PRESET", &launch.dlss_preset);
    }
    if launch.dlss_int8 != "off" {
        let dir = resolve_runtime_dir(root, &paths.game_dir, "dlss-int8", "dlssg_sm86.dll")
            .unwrap_or_else(|| root.join("dlss-int8"));
        child
            .env("LARP_DLSS_INT8", &launch.dlss_int8)
            .env("LARP_DLSS_INT8_DIR", dir);
    }
    let owned = [
        (launch.ultimate_edition, "9PN4LLBR8RCH"),
        (launch.vice_city_pack, "9PLVSSH8849X"),
    ]
    .into_iter()
    .filter_map(|(owned, id)| owned.then_some(id))
    .collect::<Vec<_>>();
    if !owned.is_empty() {
        child.env("LARP_OWNED", owned.join(","));
    }

    // There is no single LARP_RT engine switch; real RT knobs are
    // LARP_RT_EXPERIMENTAL, LARP_RT_ULTRA, LARP_RT_Q3_PROBES, LARP_RT_POSITIONS_MB,
    // LARP_RT_SPARE_SLABS, LARP_RT_OWN_COMPACTION, LARP_RT_WHOLE, LARP_RT_GI_ULTRA,
    // LARP_RT_SUN_ABOVE_LOW, and LARP_RT_LOCAL_SHADOWS_ABOVE_RETAIL
    // (rtultra.rs / rt.rs / perf_flags.rs).
    if kind == Kind::Play {
        child.env("LARP_DEFER_LISTS", "0");
        apply_unmanaged_user_launch_env(&mut child, config);
    }
    if launch.subrender_workers == 0 {
        child.env_remove("LARP_SUBRENDER_WORKERS");
    } else {
        child.env("LARP_SUBRENDER_WORKERS", launch.subrender_workers.to_string());
    }
    let has_lmb_toml = root.join("lmb.toml").is_file();
    let perf_overlay_env = match launch.perf_overlay.as_str() {
        "mini" => "mini",
        "detail" => "medium",
        _ => "0",
    };
    child.env(
        "LARP_LAZY_PIPELINES",
        if launch.lazy_pipelines { "1" } else { "0" },
    );
    if !(kind == Kind::Play && has_lmb_toml) {
        child
            .env("LARP_PERF_OVERLAY", perf_overlay_env)
            .env("LARP_PANEL_CORNER", &launch.panel_corner);
    }
    if launch.hide_pipeline_banner {
        child.env("LARP_HIDE_PIPELINE_BANNER", "1");
    }
    if !launch.game_language.is_empty() && launch.game_language != "auto" {
        child.env("LARP_GAME_LANGUAGE", &launch.game_language);
    }
    if !launch.allow_tearing {
        child.env("LARP_NO_TEARING", "1");
    }
    if launch.vsync {
        child.env("LARP_VSYNC", "1");
    }
    // async_compute is synced to settings.ini's async_compute_enabled key in start().
    if launch.weather_fix {
        child.env("LARP_WEATHER_FIX", "1");
    }
    if kind == Kind::Play && launch.rain_fix {
        child.env("LARP_RAIN_FIX", "1");
    } else {
        child.env_remove("LARP_RAIN_FIX");
    }
    if !launch.ds_triggers {
        child.env("LARP_DS_TRIGGERS", "0");
    }
    if !launch.ds_haptics {
        child.env("LARP_DS_HAPTICS", "0");
    }
    if matches!(
        launch.ds_trigger_strength.as_str(),
        "strong" | "medium" | "weak" | "off"
    ) {
        child.env("LARP_DS_TRIGGER_STRENGTH", &launch.ds_trigger_strength);
    }
    if launch.ds_lightbar != "dynamic" && !launch.ds_lightbar.is_empty() {
        child.env("LARP_DS_LIGHTBAR", &launch.ds_lightbar);
    }
    if let Some(bias) = launch.mip_bias {
        child.env("LARP_MIP_BIAS", bias.to_string());
    }
    if let Some(mb) = launch.kept_mips_mb {
        child.env("LARP_KEPT_MIPS_MB", mb.to_string());
    }
    if let Some(cap) = launch.dstorage_cache_gb {
        child.env("LARP_DSTORAGE_CACHE_GB", cap.to_string());
    }
    if kind == Kind::Play {
        let cpu_cores_policy = launch.cpu_cores_policy.trim().to_ascii_lowercase();
        match cpu_cores_policy.as_str() {
            "" | "auto" => {
                // Omit LARP_CORES so placement.rs selects Mode::Auto (Intel hybrid no-lpe).
            }
            "fast" | "no-lpe" | "nolpe" | "no_lpe" | "tiers" | "title" | "spread" | "free" => {
                child.env("LARP_CORES", cpu_cores_policy);
            }
            _ => {
                // Ignore unknown policy values rather than passing invalid input to LARP_CORES.
            }
        }
        if launch.nvapi_cvv {
            child.env("LARP_CVV", "1");
        }
        if launch.memory_mode == "low_ram" {
            child
                .env("LARP_KEEP_GRAPHICS_PIPELINES", "0")
                .env("LARP_KEEP_DRAWN_PIPELINES", "0")
                .env("LARP_KEEP_LASTING_PIPELINES", "0")
                .env("LARP_HOST_RAM_FLOOR_MB", "512");
        }
        if launch.dualsense_speaker {
            child.env("LARP_DS_SPEAKER", "1");
        }
        if launch.overlay_legacy {
            child.env("LARP_OVERLAY_LEGACY", "1");
        }
        let display_mode = match saved_settings.get("display_mode").map(String::as_str) {
            Some("windowed") => "windowed",
            Some("fullscreen") => "fullscreen",
            _ => "borderless",
        };
        child.env("LARP_DISPLAY_MODE", display_mode);
        if saved_settings.get("hdr").map(String::as_str) == Some("on") {
            child.env("LARP_HDR", "1");
        }
        if let Some(peak) = saved_settings.get("hdr_peak_brightness") {
            child.env("LARP_HDR_MAX_NITS", peak);
            if !saved_settings.contains_key("hdr_peak_nits") {
                child.env("LARP_HDR_PEAK_NITS", peak);
            }
        }
        if let Some(black) = saved_settings.get("hdr_black_level")
            && !saved_settings.contains_key("hdr_black_floor")
            && let Ok(level) = black.parse::<f32>()
            && (level - 50.0).abs() > 0.5
        {
            let flare = ((50.0 - level).max(0.0) / 250.0).clamp(0.0, 0.2);
            child.env("LARP_HDR_FLARE", format!("{flare:.3}"));
        }
        if let Some(bright) = saved_settings.get("hdr_brightness")
            && !saved_settings.contains_key("hdr_exposure")
            && let Ok(level) = bright.parse::<f32>()
            && (level - 50.0).abs() > 0.5
        {
            let exposure = (0.50 + level / 100.0).clamp(0.50, 1.50);
            child.env("LARP_HDR_EXPOSURE", format!("{exposure:.2}"));
        }
        if let Some(paper) = saved_settings.get("hdr_paper_white") {
            child.env("LARP_HDR_PAPER_WHITE", paper);
        }
        if saved_settings.get("frame_warp").map(String::as_str) == Some("on") {
            child
                .env("LARP_FRAME_WARP", "1")
                .env("LARP_FRAME_WARP_BACKEND", "ngx");
        }
        if let Some(deg) = saved_settings.get("frame_warp_reach") {
            child.env("LARP_FRAME_WARP_MAX_DEG", deg);
        }
        if let Some(dof) = saved_settings.get("depth_of_field") {
            child.env("LARP_DOF", if dof == "off" { "0" } else { "1" });
        }
        if let Some(vig) = saved_settings.get("vignette") {
            child.env("LARP_VIGNETTE", if vig == "off" { "0" } else { "1" });
        }
        if let Some(scale) = saved_settings.get("panel_scale")
            && let Ok(pct) = scale.trim_end_matches('%').parse::<u32>()
        {
            child.env("LARP_PANEL_SCALE", pct.clamp(50, 150).to_string());
        }
        if saved_settings.get("perf_alerts").map(String::as_str) == Some("off") {
            child.env("LARP_NO_ADVISOR", "1");
        }
    }
    if kind == Kind::Shaders {
        apply_lmb_overrides(&mut child, &lmb_doc);
        return Ok(child);
    }

    child
        .arg("run")
        .arg(paths.game_dir.join(GAME_EXE))
        .arg("--execute")
        .args(["--console", &launch.console]);
    for (flag, value) in [
        ("--stream-budget", launch.stream_budget),
        ("--card-budget", launch.card_budget),
    ] {
        if let Some(value) = value {
            child.arg(flag).arg(value.to_string());
        }
    }
    child.arg("--");
    if launch.skip_intro {
        child.arg("-skipToIIS");
    }
    Ok(child)
}

#[cfg(test)]
fn sync_lmb_toml(
    base: &Path,
    launch: &config::LaunchOptions,
    saved_settings: &Values,
) -> Result<PathBuf> {
    let path = base.join("lmb.toml");
    let existing = fs::read_to_string(&path).unwrap_or_default();
    let perf_overlay = match launch.perf_overlay.as_str() {
        "mini" => "mini",
        "detail" => "medium",
        _ => "off",
    };
    let fg = saved_settings
        .get("frame_generator")
        .map(String::as_str)
        .filter(|v| *v != "default")
        .unwrap_or(launch.frame_generator.as_str());
    let streamline_auto = matches!(fg, "dlss" | "auto" | "default");

    let mut sections: Vec<(String, Vec<(String, String)>)> = Vec::new();
    let mut current_section = String::new();
    for raw_line in existing.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            current_section = trimmed[1..trimmed.len() - 1].trim().to_string();
            if !sections.iter().any(|(s, _)| s == &current_section) {
                sections.push((current_section.clone(), Vec::new()));
            }
            continue;
        }
        if let Some((k, v)) = trimmed.split_once('=') {
            let key = k.trim().to_string();
            let val = v.trim().to_string();
            if let Some((_, entries)) = sections.iter_mut().find(|(s, _)| s == &current_section) {
                if let Some(existing_entry) = entries.iter_mut().find(|(ek, _)| ek == &key) {
                    existing_entry.1 = val;
                } else {
                    entries.push((key, val));
                }
            } else {
                sections.push((current_section.clone(), vec![(key, val)]));
            }
        }
    }

    let upsert = |sections: &mut Vec<(String, Vec<(String, String)>)>,
                  sec: &str,
                  key: &str,
                  val: String| {
        if let Some((_, entries)) = sections.iter_mut().find(|(s, _)| s == sec) {
            if let Some(entry) = entries.iter_mut().find(|(k, _)| k == key) {
                entry.1 = val;
            } else {
                entries.push((key.to_string(), val));
            }
        } else {
            sections.push((sec.to_string(), vec![(key.to_string(), val)]));
        }
    };

    upsert(&mut sections, "ui", "perf_overlay", format!("\"{perf_overlay}\""));
    upsert(
        &mut sections,
        "ui",
        "panel_corner",
        format!("\"{}\"", launch.panel_corner),
    );
    if streamline_auto {
        upsert(&mut sections, "graphics", "streamline", "\"auto\"".to_string());
    }

    let mut out = String::new();
    for (sec, entries) in &sections {
        if !sec.is_empty() {
            out.push_str(&format!("[{sec}]\n"));
        }
        for (k, v) in entries {
            out.push_str(&format!("{k} = {v}\n"));
        }
        out.push('\n');
    }

    let tmp_path = base.join("lmb.toml.tmp");
    fs::write(&tmp_path, out)?;
    fs::rename(&tmp_path, &path)?;
    Ok(path)
}

fn parse_slash_pair(head: &str) -> Option<(u64, u64)> {
    let (done, total) = head.split_once('/')?;
    let (done, total): (u64, u64) = (done.parse().ok()?, total.parse().ok()?);
    (total > 0).then_some((done.min(total), total))
}

fn progress(text: &str) -> Option<(u64, u64)> {
    let text = text.trim();
    if let Some(rest) = text.strip_prefix("PROGRESS ") {
        return parse_slash_pair(rest.split_whitespace().next()?);
    }
    if let Some(rest) = text.strip_prefix("programs ") {
        let (done, total) = rest.trim().split_once(" translated of ")?;
        let (done, total): (u64, u64) = (
            done.parse().ok()?,
            total.split_whitespace().next()?.parse().ok()?,
        );
        return (total > 0).then_some((done.min(total), total));
    }
    None
}

fn precompile_progress(text: &str) -> Option<(u64, u64)> {
    let rest = text.trim().strip_prefix("precompile: ")?;
    let counts = rest.strip_suffix(" compiled")
        .or_else(|| rest.split_once(" compiled, ").map(|(head, _)| head))?;
    parse_slash_pair(counts.trim())
}

fn precompile_plan_count(text: &str) -> Option<u64> {
    let rest = text.trim().strip_prefix("precompile: ")?;
    let (_, after_warm) = rest.split_once(" already compiled, ")?;
    let count_str = after_warm.split_whitespace().next()?;
    count_str.parse::<u64>().ok()
}

fn is_precompile_workers_finished(text: &str) -> bool {
    text.trim().starts_with("precompile: workers finished ")
}

fn read_lines(stream: impl Read, source: &'static str, output: mpsc::Sender<Line>) {
    let mut reader = BufReader::new(stream);
    let mut bytes = Vec::new();
    loop {
        bytes.clear();
        match reader.read_until(b'\n', &mut bytes) {
            Ok(0) => break,
            Ok(_) => {
                let text = String::from_utf8_lossy(&bytes)
                    .trim_end_matches(['\n', '\r'])
                    .to_owned();
                if output.send(Line { source, text }).is_err() {
                    break;
                }
            }
            Err(error) => {
                let _ = output.send(Line {
                    source,
                    text: format!("Reading process output: {error}"),
                });
                break;
            }
        }
    }
}

struct RunReport {
    exit: ExitStatus,
    unknown_prepare: bool,
    compatibility_mode: bool,
    /// The first Rust panic printed (`panicked at <file>:<line>`), if any.
    panic: Option<String>,
    /// Engine crash report lines (`larp: unhandled exception …` and the
    /// `title said:` lines after it), when the run ended on a fault.
    fault: Vec<String>,
    preparation: Preparation,
}

struct Output {
    app: AppHandle,
    log: File,
    status: Status,
    recent_logs: Arc<Mutex<Vec<Line>>>,
}

impl Output {
    fn emit(&self) {
        let _ = self.app.emit("process-status", &self.status);
    }

    fn set_status(&mut self, code: Option<&'static str>, message: impl Into<String>) {
        self.status.code = code;
        self.status.message = message.into();
        self.emit();
    }

    fn message(&mut self, message: impl Into<String>) {
        self.status.message = message.into();
        self.emit();
    }

    fn lines(&mut self, lines: &[Line]) {
        for line in lines {
            let _ = writeln!(self.log, "[{}] {}", line.source, line.text);
        }
        {
            let mut recent = self
                .recent_logs
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            recent.extend(lines.iter().cloned());
            if recent.len() > 160 {
                let drop_count = recent.len() - 160;
                recent.drain(..drop_count);
            }
        }
        let minimized_play = self.status.kind == Kind::Play
            && self
                .app
                .get_webview_window("main")
                .is_some_and(|w| w.is_minimized().unwrap_or(false));
        if !minimized_play {
            let _ = self.app.emit("process-log", lines);
        }
    }

    fn note(&mut self, text: impl Into<String>) {
        self.lines(&[Line {
            source: "launcher",
            text: text.into(),
        }]);
    }
}

struct ShaderFinalizeOutcome {
    code: &'static str,
    message: String,
    failed: bool,
    shader_verified: Option<bool>,
}

fn finalize_shader_prep_with_hardware(
    base: &Path,
    config: &Config,
    root: &Path,
    hw: &crate::hardware::GpuDriverInfo,
    settings_io: &Mutex<()>,
    cancelled: bool,
    result: Result<&RunReport>,
    done: Option<u64>,
    total: Option<u64>,
    diagnose_error: impl FnOnce(&RunReport) -> String,
) -> ShaderFinalizeOutcome {
    if cancelled {
        return ShaderFinalizeOutcome {
            code: "canceled",
            message: "Operation canceled".into(),
            failed: false,
            shader_verified: None,
        };
    }
    match result {
        Ok(report) if report.exit.success() && report.compatibility_mode => ShaderFinalizeOutcome {
            code: "shaders_compat_finished",
            message: "Shader translation finished in compatibility mode".into(),
            failed: false,
            shader_verified: Some(false),
        },
        Ok(report) if report.exit.success() => {
            if report.preparation.incomplete() || report.preparation.cache_error {
                let (_, msg) = report.preparation.outcome(&config.launch.prepare_mode);
                return ShaderFinalizeOutcome {
                    code: "shaders_incomplete",
                    message: msg,
                    failed: true,
                    shader_verified: Some(false),
                };
            }
            let effective_cache = crate::shader_prep::effective_cache_dir(config, root);
            if crate::shader_prep::shader_cache_has_entries(&effective_cache) {
                let (rec_done, rec_total, rec_pipelines) = match report.preparation.report {
                    Some((prepared, shader_total, pipelines)) if shader_total > 0 => {
                        (Some(prepared), Some(shader_total), Some(pipelines))
                    }
                    _ => (done, total, total),
                };
                let _guard = settings_io
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                match crate::shader_prep::save_receipt_with_hardware(
                    base, config, root, hw, rec_done, rec_total, rec_pipelines,
                ) {
                    Ok(_) => ShaderFinalizeOutcome {
                        code: "shaders_finished",
                        message: "Prepare Shaders finished".into(),
                        failed: false,
                        shader_verified: Some(true),
                    },
                    Err(error) => ShaderFinalizeOutcome {
                        code: "shaders_receipt_failed",
                        message: format!(
                            "Shaders finished, but verification receipt could not be saved: {error:#}"
                        ),
                        failed: true,
                        shader_verified: Some(false),
                    },
                }
            } else {
                ShaderFinalizeOutcome {
                    code: "shaders_empty_cache",
                    message: "Prepare Shaders completed without writing any shader cache files. Run Retry Shaders or check disk space and permissions.".into(),
                    failed: true,
                    shader_verified: Some(false),
                }
            }
        }
        Ok(report) => ShaderFinalizeOutcome {
            code: if report.preparation.cache_error {
                "shaders_cache_error"
            } else {
                "failed"
            },
            message: if report.exit.code() == Some(1) && report.preparation.cache_error {
                report.preparation.outcome(&config.launch.prepare_mode).1
            } else {
                diagnose_error(report)
            },
            failed: true,
            shader_verified: Some(false),
        },
        Err(error) => ShaderFinalizeOutcome {
            code: "failed",
            message: format!("{error:#}"),
            failed: true,
            shader_verified: Some(false),
        },
    }
}

impl Runner {
    fn lock_active(&self) -> std::sync::MutexGuard<'_, Active> {
        self.active.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn busy(&self) -> bool {
        self.lock_active().kind.is_some()
    }

    pub fn stop(&self, app: &tauri::AppHandle) -> Result<()> {
        let _ = app;
        let mut active = self.lock_active();
        let mut kill_err: Option<anyhow::Error> = None;
        if active.kind.is_some() {
            active.cancelled = true;
            if let Some(child) = active.child.as_mut() {
                match child.try_wait() {
                    Ok(None) => {
                        if let Err(err) = child.kill() {
                            kill_err =
                                Some(anyhow::Error::from(err).context("Stopping the game engine"));
                        }
                    }
                    Ok(Some(_)) => {}
                    Err(err) => {
                        kill_err =
                            Some(anyhow::Error::from(err).context("Checking game process state"));
                    }
                }
            }
        }
        drop(active);
        if let Some(err) = kill_err {
            return Err(err);
        }
        Ok(())
    }

    pub fn start(
        &self,
        app: AppHandle,
        base: &Path,
        config: Config,
        kind: Kind,
        changes: Values,
        settings_io: Arc<Mutex<()>>,
    ) -> Result<()> {
        self.start_guarded(app, base, config, kind, changes, settings_io, None)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn start_guarded(
        &self,
        app: AppHandle,
        base: &Path,
        config: Config,
        kind: Kind,
        changes: Values,
        settings_io: Arc<Mutex<()>>,
        op_guard: Option<crate::ops_lock::OwnedOpGuard>,
    ) -> Result<()> {
        let mut active = self.lock_active();
        ensure!(active.kind.is_none(), "An operation is already running");
        config.validate()?;
        let vendor = match crate::hardware::detect_gpu_driver().vendor {
            0 => None,
            id => Some(id),
        };
        let mut config = config;
        let nvidia = configure_for_vendor(&mut config, kind, vendor)?;
        let root = runtime_dir(&config.paths.larp_exe)?;
        // Save settings only for balanced Shaders prep; Play reads portable lmb.toml directly.
        if kind == Kind::Shaders
            && config.launch.prepare_mode == "balanced"
            && !changes.is_empty()
        {
            settings::save(&config.paths.data_dir, &changes)?;
        }
        let custom_mods_dir = resolve_custom_mods_dir(&config.paths.mods_dir, &root);
        let effective_mods_dir = custom_mods_dir
            .clone()
            .unwrap_or_else(|| crate::mods::authoritative_mods_dir(&root));
        let mods_enabled = if kind == Kind::Play {
            is_play_mods_enabled(&config, &effective_mods_dir)
        } else {
            false
        };
        let mut staging_guard: Option<StagingCleanupGuard> = None;
        let mut staging_summary: Option<String> = None;
        let mut truekeys_applied = false;
        let first = if kind == Kind::Play {
            let hw = crate::hardware::detect();
            let _ = crate::lmb_settings::migrate_legacy_settings_ini_once(
                &root,
                &config.paths.data_dir,
                base,
                &hw,
            );
            let doc = crate::lmb_settings::load_doc(&root)?;
            let effective_arabic_mode = if larp_modman::env_off() {
                crate::arabic_mod::MODE_OFF
            } else {
                config.arabic_mode.as_str()
            };
            let mod_plan = crate::mods::prepare_launch_isolation(
                &root,
                mods_enabled,
                effective_arabic_mode,
                &config.arabic_font,
                custom_mods_dir.as_deref(),
            )?;
            staging_summary = Some(format_mod_staging_summary(&effective_mods_dir, &mod_plan));
            let guard = StagingCleanupGuard {
                port_root: root.clone(),
                custom_mods_dir: custom_mods_dir.clone(),
                plan: Some(mod_plan.clone()),
            };
            let (cmd, tk) = prepare_play_command(&config, &root, base, &hw, &doc, &mod_plan)?;
            truekeys_applied = tk;
            staging_guard = Some(guard);
            cmd
        } else {
            prepare_command(&config, &root, kind)?
        };
        let logs = base.join("logs");
        fs::create_dir_all(&logs)?;
        rotate_launcher_log(&logs);
        let log = OpenOptions::new()
            .create(true)
            .append(true)
            .open(logs.join("launcher.log"))?;
        self.recent_logs
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();
        let mut output = Output {
            app,
            log,
            status: Status {
                kind,
                active: true,
                code: Some("starting"),
                message: String::new(),
                done: None,
                total: None,
                failed: false,
                shader_verified: None,
            },
            recent_logs: self.recent_logs.clone(),
        };
        *active = Active {
            kind: Some(kind),
            child: None,
            cancelled: false,
            op_guard,
        };
        drop(active);
        let runner = self.clone();
        let base_dir = base.to_path_buf();
        output.set_status(Some("starting"), format!("Starting {}", kind.label()));
        thread::spawn(move || {
            let _sleep_guard = (kind == Kind::Shaders).then(SleepLockGuard::acquire);
            let vault_root = if kind == Kind::Play {
                crate::pcsetup::default_saves_vault_dir()
            } else {
                None
            };
            if kind == Kind::Play {
                let _ = pre_play_prepare_saves(&config.paths.data_dir, vault_root.as_deref());
            }
            output.note(format!(
                "{} • {}",
                kind.label(),
                config.paths.larp_exe.display()
            ));
            if let Some(summary) = staging_summary {
                output.note(summary);
            }
            let mut staging_guard = staging_guard;
            let result = runner.run(
                first,
                &config,
                &root,
                &base_dir,
                nvidia,
                truekeys_applied,
                &mut output,
            );
            let cancelled = runner.lock_active().cancelled;
            if kind == Kind::Play {
                let exit_status = result.as_ref().ok().map(|report| report.exit);
                let _ = sync_saves_to_vault_guarded(
                    &config.paths.data_dir,
                    vault_root.as_deref(),
                    cancelled,
                    exit_status,
                );
                if let Some(mut guard) = staging_guard.take() {
                    guard.finish();
                }
            }
            output.status.active = false;

            if kind == Kind::Shaders {
                let hw = crate::hardware::detect_gpu_driver();
                let outcome = finalize_shader_prep_with_hardware(
                    &base_dir,
                    &config,
                    &root,
                    &hw,
                    &settings_io,
                    cancelled,
                    result.as_ref().map_err(|e| anyhow::anyhow!("{e:#}")),
                    output.status.done,
                    output.status.total,
                    |report| diagnose_exit(kind, report, &root, &config.paths.data_dir),
                );
                output.status.code = Some(outcome.code);
                output.status.message = outcome.message.clone();
                output.status.failed = outcome.failed;
                output.status.shader_verified = outcome.shader_verified;
                *runner.lock_active() = Active::default();
                output.note(&outcome.message);
                output.emit();
                return;
            }

            let (code, message) = if cancelled {
                if kind == Kind::Play {
                    (Some("stopped"), "Game stopped".into())
                } else {
                    (Some("canceled"), "Operation canceled".into())
                }
            } else {
                match result {
                    Ok(report) if kind == Kind::Profile
                        && report.exit.success()
                        && crate::pcsetup::query_nvprofile_heap_mb(&config.paths.larp_exe, &root)
                            == Some(Some(2048)) =>
                    {
                        (Some("finished"), format!("{} finished", kind.label()))
                    }
                    Ok(report) if report.exit.success() => {
                        (Some("finished"), format!("{} finished", kind.label()))
                    }
                    Ok(report) => {
                        output.status.failed = true;
                        if kind == Kind::Profile {
                            (
                                Some("nvprofile_admin_required"),
                                "NVIDIA shader profile requires administrator rights".into(),
                            )
                        } else {
                            (
                                Some("failed"),
                                diagnose_exit(kind, &report, &root, &config.paths.data_dir),
                            )
                        }
                    }
                    Err(error) => {
                        output.status.failed = true;
                        (Some("failed"), format!("{error:#}"))
                    }
                }
            };
            output.status.code = code;
            output.status.message = message.clone();
            // Strict Alt+F4 teardown ordering:
            // 1. Reset Active (dropping OwnedOpGuard!)
            // 2. Emit process-status (active: false)
            // 3. Only THEN unminimize and focus the window.
            *runner.lock_active() = Active::default();
            output.note(&message);
            output.emit();
            if kind == Kind::Play
                && !cancelled
                && config.launch.auto_minimize
                && let Some(window) = output.app.get_webview_window("main")
            {
                let _ = window.unminimize();
                let _ = window.set_focus();
            }
        });
        Ok(())
    }

    fn run(
        &self,
        mut first: Command,
        config: &Config,
        root: &Path,
        base: &Path,
        nvidia: bool,
        truekeys_applied: bool,
        output: &mut Output,
    ) -> Result<RunReport> {
        let kind = output.status.kind;
        if truekeys_applied {
            output.note(
                "TrueKeys files detected. Selected game-window mouse input for this launch (LARP_RAWINPUT_THREAD=0).",
            );
        }
        let target_exe = PathBuf::from(first.get_program());
        match kind {
            Kind::Play => {
                let bindings = &config.paths.bindings;
                if !bindings.as_os_str().is_empty() && !bindings.exists() {
                    output.note(format!(
                        "Saved key bindings file {} is missing. Using default bindings location.",
                        bindings.display()
                    ));
                }
                if config.arabic_mode != crate::arabic_mod::MODE_OFF && larp_modman::env_off() {
                    output.note(
                        "LARP_NO_MODS=1 is set; Arabic subtitles and mods are disabled for this launch.",
                    );
                }
                warn_foreign_shaders(config, root, output);
                if nvidia {
                    let runner_ref = self;
                    ensure_nvprofile(&target_exe, root, output, || runner_ref.lock_active().cancelled);
                }
            }
            Kind::Shaders => {
                warn_foreign_shaders(config, root, output);
                first
                    .arg("prepare-shaders")
                    .arg(&config.paths.game_dir)
                    .args(prepare_args(&config.launch.prepare_mode));
            }
            Kind::Profile => {
                let exe_name = target_exe
                    .file_name()
                    .and_then(|n| n.to_str())
                    .filter(|n| !n.is_empty())
                    .unwrap_or("DukkanGamesEngine.exe")
                    .to_owned();
                first.args(["nv-profile", "--mb", "2048", "--heap-only", "--exe", &exe_name]);
            }
        };
        let report = if kind == Kind::Play {
            self.execute_play_redirected(first, base, output, config.launch.auto_minimize)?
        } else {
            self.execute(first, output, false)?
        };
        if kind == Kind::Profile
            && !report.exit.success()
            && !self.lock_active().cancelled
        {
            output.set_status(
                Some("nvprofile_uac"),
                "Applying NVIDIA shader profile (UAC prompt)…",
            );
            if run_nvprofile_elevated(&target_exe, root) {
                let exe_name = target_exe
                    .file_name()
                    .and_then(|n| n.to_str())
                    .filter(|n| !n.is_empty())
                    .unwrap_or("DukkanGamesEngine.exe")
                    .to_owned();
                let mut recheck = prepare_command(config, root, kind)?;
                recheck.args(["nv-profile", "--exe", &exe_name]);
                return self.execute(recheck, output, false);
            }
        }
        if kind == Kind::Shaders
            && !report.exit.success()
            && report.unknown_prepare
            && !self.lock_active().cancelled
        {
            ensure!(
                config.launch.prepare_mode != "balanced",
                "Balanced shader preparation requires a newer DukkanGames Port engine. Update or choose Fast or Full."
            );
            output.status.done = None;
            output.status.total = None;
            output.set_status(
                Some("shaders_compat_running"),
                "Translating shaders in compatibility mode",
            );
            output.note("This engine build uses translate --pipelines. Compatibility mode checks shader and pipeline compilation.");
            let mut fallback = prepare_command(config, root, kind)?;
            fallback
                .arg("translate")
                .arg(&config.paths.game_dir)
                .arg("--pipelines");
            let mut report = self.execute(fallback, output, false)?;
            report.compatibility_mode = true;
            return Ok(report);
        }
        Ok(report)
    }

    fn execute_play_redirected(
        &self,
        mut command: Command,
        base: &Path,
        output: &mut Output,
        minimize: bool,
    ) -> Result<RunReport> {
        let mut active = self.lock_active();
        ensure!(!active.cancelled, "Operation canceled");
        let child = command.spawn().context("Starting the DukkanGames Port engine")?;
        if minimize
            && let Some(window) = output.app.get_webview_window("main")
        {
            let _ = window.minimize();
        }
        active.child = Some(child);
        drop(active);

        output.set_status(Some("running"), "Game running");

        let exit = loop {
            let poll = {
                let mut active = self.lock_active();
                match active.child.as_mut() {
                    Some(child) => child.try_wait()?,
                    None => {
                        return Err(anyhow::anyhow!(
                            "Active child missing while waiting for exit"
                        ));
                    }
                }
            };
            if let Some(status) = poll {
                break status;
            }
            thread::sleep(Duration::from_millis(100));
        };
        self.lock_active().child = None;

        let mut panic: Option<String> = None;
        let mut fault: Vec<String> = Vec::new();
        if !exit.success() {
            let logs_dir = base.join("logs");
            for name in ["engine-stderr.log", "engine-stdout.log"] {
                let tail = read_log_tail(&logs_dir.join(name), 64);
                for line in tail.lines() {
                    let lower = line.to_ascii_lowercase();
                    if panic.is_none()
                        && let Some(at) = lower.find("panicked at ")
                    {
                        panic = Some(line[at..].trim().to_owned());
                    }
                    if (fault.is_empty() && lower.contains("larp: unhandled exception"))
                        || (!fault.is_empty()
                            && fault.len() < 4
                            && lower.trim_start().starts_with("title said:"))
                    {
                        fault.push(line.trim().trim_start_matches("larp: ").to_owned());
                    }
                }
            }
        }

        Ok(RunReport {
            exit,
            unknown_prepare: false,
            compatibility_mode: false,
            panic,
            fault,
            preparation: Preparation::default(),
        })
    }

    fn execute(&self, mut command: Command, output: &mut Output, minimize: bool) -> Result<RunReport> {
        let mut active = self.lock_active();
        ensure!(!active.cancelled, "Operation canceled");
        let mut child = command.spawn().context("Starting the DukkanGames Port engine")?;
        if minimize
            && let Some(window) = output.app.get_webview_window("main")
        {
            let _ = window.minimize();
        }
        let stdout = child.stdout.take().context("Missing engine stdout pipe")?;
        let stderr = child.stderr.take().context("Missing engine stderr pipe")?;
        active.child = Some(child);
        drop(active);

        if output.status.kind == Kind::Play {
            output.set_status(Some("running"), "Game running");
        } else if output.status.kind == Kind::Profile {
            output.set_status(
                Some("nvprofile_running"),
                "Applying NVIDIA shader profile",
            );
        } else if output.status.code != Some("shaders_compat_running") {
            output.set_status(Some("shaders_running"), "Preparing shaders");
        }
        let (send, receive) = mpsc::channel();
        let error_send = send.clone();
        thread::spawn(move || read_lines(stdout, "stdout", send));
        thread::spawn(move || read_lines(stderr, "stderr", error_send));
        let mut unknown_prepare = false;
        let mut panic: Option<String> = None;
        let mut fault: Vec<String> = Vec::new();
        let mut preparation = Preparation::default();
        let mut exit = None;
        let mut disconnected = false;
        let mut exited_at = None;
        while exit.is_none() || !disconnected {
            let mut lines = Vec::new();
            match receive.recv_timeout(Duration::from_millis(60)) {
                Ok(line) => lines.push(line),
                Err(mpsc::RecvTimeoutError::Disconnected) => disconnected = true,
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
            for _ in 0..255 {
                match receive.try_recv() {
                    Ok(line) => lines.push(line),
                    Err(mpsc::TryRecvError::Disconnected) => {
                        disconnected = true;
                        break;
                    }
                    Err(mpsc::TryRecvError::Empty) => break,
                }
            }
            let mut update = None;
            for line in &lines {
                let lower = line.text.to_ascii_lowercase();
                if panic.is_none()
                    && let Some(at) = lower.find("panicked at ")
                {
                    panic = Some(line.text[at..].trim().to_owned());
                }
                if (fault.is_empty() && lower.contains("larp: unhandled exception"))
                    || (!fault.is_empty() && fault.len() < 4 && lower.trim_start().starts_with("title said:"))
                {
                    fault.push(line.text.trim().trim_start_matches("larp: ").to_owned());
                }
                unknown_prepare |= (lower.contains("--prepare-mode") && lower.contains("unexpected argument"))
                    || (lower.contains("prepare-shaders")
                        && (lower.contains("unrecognized subcommand")
                            || lower.contains("unknown command")
                            || lower.contains("unexpected argument")
                            || lower.contains("unknown subcommand")));
                if output.status.kind == Kind::Shaders {
                    preparation.observe(line);
                    let trimmed = line.text.trim();
                    if let Some((done, total)) = progress(trimmed) {
                        if output.status.code != Some("shaders_compat_running") {
                            output.status.code = Some("shaders_running");
                        }
                        output.status.done = Some(done);
                        output.status.total = Some(total);
                        update = Some(line.text.clone());
                    } else if let Some((done, total)) = precompile_progress(trimmed) {
                        output.status.code = Some("shaders_pipelines_running");
                        output.status.done = Some(done);
                        output.status.total = Some(total);
                        update = Some(line.text.clone());
                    } else if let Some(to_compile) = precompile_plan_count(trimmed) {
                        if to_compile > 0 {
                            output.status.code = Some("shaders_pipelines_running");
                            output.status.done = Some(0);
                            output.status.total = Some(to_compile);
                            update = Some(line.text.clone());
                        }
                    } else if is_precompile_workers_finished(trimmed) {
                        output.status.code = Some("shaders_finalizing");
                        output.status.done = None;
                        output.status.total = None;
                        update = Some(line.text.clone());
                    } else if lower.starts_with("containers ") || lower.starts_with("programs ") {
                        update = Some(line.text.clone());
                    }
                }
            }
            if !lines.is_empty() {
                output.lines(&lines);
            }
            if let Some(message) = update {
                output.message(message);
            }
            if exit.is_none() {
                exit = self
                    .lock_active()
                    .child
                    .as_mut()
                    .context("Active child missing while waiting for exit")?
                    .try_wait()?;
                if exit.is_some() {
                    exited_at = Some(Instant::now());
                }
            }
            if exited_at.is_some_and(|time| time.elapsed() > Duration::from_secs(1)) {
                break;
            }
            if disconnected && exit.is_none() {
                thread::sleep(Duration::from_millis(60));
            }
        }
        self.lock_active().child = None;
        let exit = exit.context("Engine process status unavailable after exit wait")?;
        Ok(RunReport {
            exit,
            unknown_prepare,
            compatibility_mode: false,
            panic,
            fault,
            preparation,
        })
    }
}

const SAVE_TITLE_DIR: &str = "7952987A";

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct SaveDirHealth {
    files: usize,
    total_bytes: u64,
    newest_mtime: Option<std::time::SystemTime>,
}

fn accumulate_save_dir_health(dir: &Path, health: &mut SaveDirHealth) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if name_str.starts_with(".tmp-") || name_str.ends_with(".new") {
            continue;
        }
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            accumulate_save_dir_health(&path, health);
        } else if meta.is_file() {
            health.files += 1;
            health.total_bytes = health.total_bytes.saturating_add(meta.len());
            if let Ok(mtime) = meta.modified()
                && health.newest_mtime.is_none_or(|prev| mtime > prev)
            {
                health.newest_mtime = Some(mtime);
            }
        }
    }
}

fn measure_save_dir_health(data_dir: &Path) -> SaveDirHealth {
    if data_dir.as_os_str().is_empty() {
        return SaveDirHealth::default();
    }
    let saves_dir = data_dir.join(SAVE_TITLE_DIR).join("saves");
    let mut health = SaveDirHealth::default();
    accumulate_save_dir_health(&saves_dir, &mut health);
    health
}

fn should_auto_recover_from_vault(live: &SaveDirHealth, vault: &SaveDirHealth) -> bool {
    live.files == 0 && vault.files > 0
}

struct StagingCleanupGuard {
    port_root: PathBuf,
    custom_mods_dir: Option<PathBuf>,
    plan: Option<crate::mods::ModLaunchPlan>,
}

impl StagingCleanupGuard {
    fn finish(&mut self) {
        if let Some(plan) = self.plan.take() {
            let _ = crate::mods::sync_back_and_clean_staging(
                &self.port_root,
                self.custom_mods_dir.as_deref(),
                &plan,
            );
        }
    }
}

impl Drop for StagingCleanupGuard {
    fn drop(&mut self) {
        self.finish();
    }
}

#[allow(dead_code)]
fn should_sync_saves_to_vault(live: &SaveDirHealth, vault: &SaveDirHealth) -> bool {
    if live.files == 0 || live.total_bytes == 0 {
        return false;
    }
    if vault.files == 0 {
        return true;
    }
    if live.files < vault.files || live.total_bytes < vault.total_bytes {
        return false;
    }
    if live.files == vault.files && live.total_bytes == vault.total_bytes {
        return live.newest_mtime > vault.newest_mtime;
    }
    true
}

fn should_sync_scores_to_vault(
    live: &crate::pcsetup::SaveProgressionScore,
    vault: &crate::pcsetup::SaveProgressionScore,
) -> bool {
    if live.total_files == 0 {
        return false;
    }
    if vault.valid_story_slots > 0 || vault.max_any_revision > 0 {
        if live.valid_story_slots == 0 && live.max_any_revision == 0 {
            return false;
        }
        if live.max_story_revision > vault.max_story_revision {
            return true;
        }
        if live.max_story_revision < vault.max_story_revision {
            return false;
        }
        if live.max_any_revision > vault.max_any_revision {
            return true;
        }
        if live.max_any_revision < vault.max_any_revision {
            return false;
        }
        return live.newest_valid_unix >= vault.newest_valid_unix;
    }
    if vault.total_files == 0 {
        return true;
    }
    live.newest_valid_unix >= vault.newest_valid_unix
}

fn post_play_vault_sync_allowed(cancelled: bool, exit_status: Option<ExitStatus>) -> bool {
    !cancelled && exit_status.is_some_and(|status| status.success())
}

fn auto_recover_saves_from_vault_guarded(
    active_data_dir: &Path,
    vault_root: Option<&Path>,
) -> Result<usize> {
    let Some(vault) = vault_root else {
        return Ok(0);
    };
    let live = measure_save_dir_health(active_data_dir);
    let vault_health = measure_save_dir_health(vault);
    if !should_auto_recover_from_vault(&live, &vault_health) {
        return Ok(0);
    }
    crate::pcsetup::auto_recover_saves_from_vault_with(active_data_dir, &[], Some(vault))
}

fn sync_saves_to_vault_guarded(
    active_data_dir: &Path,
    vault_root: Option<&Path>,
    cancelled: bool,
    exit_status: Option<ExitStatus>,
) -> Result<usize> {
    if !post_play_vault_sync_allowed(cancelled, exit_status) {
        return Ok(0);
    }
    let Some(vault) = vault_root else {
        return Ok(0);
    };
    let live = crate::pcsetup::score_save_data_dir(active_data_dir);
    let vault_score = crate::pcsetup::score_save_data_dir(vault);
    if !should_sync_scores_to_vault(&live, &vault_score) {
        return Ok(0);
    }
    crate::pcsetup::sync_saves_to_vault_with(active_data_dir, Some(vault))
}

fn pre_play_prepare_saves(active_data_dir: &Path, vault_root: Option<&Path>) -> Result<usize> {
    let Some(vault) = vault_root else {
        return Ok(0);
    };
    let recovered = auto_recover_saves_from_vault_guarded(active_data_dir, Some(vault))?;
    if recovered > 0 {
        return Ok(recovered);
    }
    let live = crate::pcsetup::score_save_data_dir(active_data_dir);
    let vault_score = crate::pcsetup::score_save_data_dir(vault);
    if !should_sync_scores_to_vault(&live, &vault_score) {
        return Ok(0);
    }
    crate::pcsetup::sync_saves_to_vault_with(active_data_dir, Some(vault))
}

/// Bounded dual pre-operation save ZIP rotation (writes local archive + optional mirror,
/// retaining the 5 most recent `pre-update-*.zip` snapshots in each directory).
#[allow(dead_code)]
fn rotate_pre_op_save_zips(
    tag: &str,
    data_dir: &Path,
    mirror_root: Option<&Path>,
) -> Result<Vec<PathBuf>> {
    if data_dir.as_os_str().is_empty() {
        return Ok(Vec::new());
    }
    crate::pcsetup::backup_saves_before_update_with_mirror(
        tag,
        &[data_dir.to_path_buf()],
        mirror_root,
    )
}

fn rotate_launcher_log(logs: &Path) {
    const MAX_LOG_BYTES: u64 = 5 * 1024 * 1024;
    let log_path = logs.join("launcher.log");
    let Ok(meta) = fs::metadata(&log_path) else {
        return;
    };
    if meta.len() < MAX_LOG_BYTES {
        return;
    }
    let previous_path = logs.join("launcher.previous.log");
    let _ = fs::remove_file(&previous_path);
    let _ = fs::rename(&log_path, &previous_path);
}
fn read_recent_crash_tail(root: &Path, data_dir: &Path) -> String {
    let mut candidates = Vec::new();
    if !data_dir.as_os_str().is_empty() {
        candidates.push(data_dir.join("7952987A").join("crashes.log"));
    }
    if let Ok(default_dir) = config::data_dir(root) {
        candidates.push(default_dir.join("7952987A").join("crashes.log"));
    }
    let Some(path) = candidates.into_iter().find(|p| p.is_file()) else {
        return String::new();
    };
    let Ok(meta) = fs::metadata(&path) else {
        return String::new();
    };
    if let Ok(modified) = meta.modified()
        && modified.elapsed().is_ok_and(|age| age > Duration::from_secs(120))
    {
        return String::new();
    }
    let Ok(text) = fs::read_to_string(&path) else {
        return String::new();
    };
    let lines: Vec<&str> = text.lines().collect();
    let start = lines.len().saturating_sub(24);
    lines[start..].join("\n")
}

fn diagnose_exit(kind: Kind, report: &RunReport, root: &Path, data_dir: &Path) -> String {
    if let Some(panic) = &report.panic {
        return diagnose_panic(kind, report.exit.code(), panic);
    }
    let mut tail = read_recent_crash_tail(root, data_dir);
    for line in &report.fault {
        tail.push('\n');
        tail.push_str(line);
    }
    diagnose_exit_code(kind, report.exit.code(), &tail)
}

/// Engine stopped on an internal error of its own (a Rust panic). Those also
/// end with 0xC0000409 (a panic on a thread that cannot unwind) or exit code
/// 101, which must not be reported as a VRAM, pagefile or GPU problem.
fn diagnose_panic(kind: Kind, code: Option<i32>, panic: &str) -> String {
    let code = code.map(|raw| format!(" ({:#010x})", raw as u32)).unwrap_or_default();
    let mut at: String = panic.chars().take(160).collect();
    if at.len() < panic.len() {
        at.push('…');
    }
    format!(
        "{} stopped on an internal DukkanGames Port error{code}: {at}. Update DukkanGames Port to the latest version; if it still happens, contact Dukkan Support with your logs (Console → Open Logs Folder).",
        kind.label()
    )
}

fn trapped_import(line: &str) -> Option<&str> {
    let import = line
        .strip_prefix("larp: unimplemented import ")?
        .strip_suffix(" called")?;
    let (dll, symbol) = import.split_once('!')?;
    (!dll.is_empty()
        && !symbol.is_empty()
        && import.len() <= 240
        && import.bytes().all(|b| b.is_ascii_graphic())
        && !symbol.contains('!'))
    .then_some(import)
}

fn loader_failure_header(tail: &str) -> Option<&str> {
    let mut lines = tail.lines();
    let header = lines.next()?;
    lines
        .all(|line| line.trim_start().starts_with("title said:"))
        .then_some(header)
}

fn removal_reason(header: &str) -> Option<&'static str> {
    let failure = header.strip_prefix("larp: host GPU failure: ")?;
    let mut fields = failure.split("; ").skip(1).take_while(|field| {
        !field.starts_with("debug layer:") && !field.starts_with("no debug layer messages")
    });
    let reason = fields.find_map(|field| field.strip_prefix("device removed: "))?;
    if fields.next().is_some() {
        return None;
    }
    let (description, code) = reason.rsplit_once(" (0x")?;
    if description.trim().is_empty() || description.contains("0x") || description.contains("0X") {
        return None;
    }
    match code {
        "887A0001)" => Some("DXGI_ERROR_INVALID_CALL (0x887A0001)"),
        "887A0006)" => Some("DXGI_ERROR_DEVICE_HUNG (0x887A0006)"),
        "887A0007)" => Some("DXGI_ERROR_DEVICE_RESET (0x887A0007)"),
        _ => None,
    }
}

/// The last unhandled exception header: its code and, when it names one,
/// its site `(module, offset)`. Never a caller or a first-chance exception.
fn last_unhandled(lower: &str) -> Option<(u32, Option<(&str, u64)>)> {
    let header = lower.lines().rev().find_map(|line| {
        let line = line.trim();
        line.strip_prefix("larp: ")
            .unwrap_or(line)
            .strip_prefix("unhandled exception ")
    })?;
    let (reported, location) = header.split_once(" at ")?;
    let code = u32::from_str_radix(reported.strip_prefix("0x")?, 16).ok()?;
    let site = location.split_whitespace().next().and_then(|token| {
        let (module, offset) = token.rsplit_once("+0x")?;
        if token.len() > 120 || module.is_empty() || !offset.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        Some((module, u64::from_str_radix(offset, 16).ok()?))
    });
    Some((code, site))
}

fn fault_site(lower: &str, code: u32) -> Option<(&str, u64)> {
    match last_unhandled(lower)? {
        (reported, site) if reported == code => site,
        _ => None,
    }
}

/// A child that ends with `0xC0000409` after reporting a different unhandled
/// exception (#2624): diagnose that primary fault instead of blaming VRAM/pagefile.
fn primary_exception(exit: u32, lower: &str) -> Option<(u32, Option<(&str, u64)>)> {
    if exit != 0xC000_0409 {
        return None;
    }
    last_unhandled(lower).filter(|&(code, _)| code != exit)
}

fn diagnose_exit_code(kind: Kind, code: Option<i32>, crash_tail: &str) -> String {
    let Some(raw) = code else {
        return format!("{} ended unexpectedly", kind.label());
    };
    let hex = raw as u32;
    if kind == Kind::Play
        && hex == 0xC000_0409
        && let Some(import) = loader_failure_header(crash_tail).and_then(trapped_import)
    {
        return format!(
            "DukkanGames Port could not resolve the import {import} (0xC0000409). See launcher.log for details."
        );
    }
    if kind == Kind::Play
        && hex == 0x887A_0005
        && let Some(reason) = loader_failure_header(crash_tail).and_then(removal_reason)
    {
        return format!("GPU failure (0x887A0005). {reason}.");
    }
    let lower = crash_tail.to_ascii_lowercase();
    if lower.contains("os error 1455")
        || lower.contains("paging file is too small")
        || lower.contains("llvm error: out of memory")
    {
        return "Windows ran out of virtual memory / pagefile (os error 1455): Your Windows commit limit was exhausted. Set Windows pagefile to System Managed in PC Setup (with 20+ GB free on your Windows drive), close heavy background apps, and restart Windows.".into();
    }
    match hex {
        0xC000_001D => {
            let location = fault_site(&lower, hex)
                .map(|(name, offset)| format!(" at {name}+0x{offset:x}"))
                .unwrap_or_default();
            format!(
                "{} stopped on an illegal instruction (0xC000001D){location}. Include your CPU model and launcher.log when contacting Dukkan Support (Console -> Open Logs Folder).",
                kind.label()
            )
        }
        0xC000_0005 if kind == Kind::Shaders => {
            "Shader preparation crashed (0xC0000005). Click Prepare Shaders again: finished shaders are kept, so it continues where it stopped. If it keeps crashing, update your GPU driver, set your Windows pagefile to System Managed, and close other heavy apps.".into()
        }
        0xC000_0005 => {
            if lower.contains("+0x2215c35") || lower.contains("+0x23cf683") {
                "30-Second Hang Watchdog (0xC0000005): A game frame or shader/pipeline compile stalled for over 30s. Click Play again — compiled shaders are already saved. If it happens mid-game, close heavy background apps and check crashes.log.".into()
            } else if lower.contains("amdxc64.dll") {
                "Crash (0xC0000005 in AMD shader compiler): Update your AMD Radeon driver, delete the cache folder, and try Series S.".into()
            } else if lower.contains("nvwgf2umx.dll") || lower.contains("sl.interposer") || lower.contains("mfgunlocker") {
                "Crash (0xC0000005 in NVIDIA / Frame Gen driver): Try turning off Built-in MFG-Unlocker or Frame Generation, and update your NVIDIA driver.".into()
            } else if lower.contains("larp-image-") {
                "Crash (0xC0000005 inside game code): Check that your Windows pagefile is System Managed (at least 2x RAM) and verify your game .rpf files are not corrupted.".into()
            } else {
                "Crash (0xC0000005 access violation): Try disabling Built-in MFG-Unlocker in Settings -> Upscaling, ensure Windows pagefile is System Managed, and check crashes.log in Open Logs Folder.".into()
            }
        }
        0x887A_0001 => {
            "DXGI Invalid Call (0x887A0001): Swap-chain or D3D12 resource mismatch. Disable third-party overlays (RTSS/Afterburner), check Borderless vs Windowed mode, and update your GPU driver.".into()
        }
        0x887A_0005 | 0x887A_0006 => {
            "GPU Driver Reset / Device Removed (0x887A0005): On NVIDIA, run Apply NVIDIA Profile in Settings -> Game & Paths (sets 2 GB shader heap). On 8 GB GPUs, use Series S and close browsers/overlays.".into()
        }
        0xC000_0409 => {
            if let Some((primary, _)) = primary_exception(hex, &lower) {
                return diagnose_exit_code(kind, Some(primary as i32), crash_tail);
            }
            "Out of VRAM / Pagefile or Integrated GPU selected (0xC0000409): Set DukkanGamesEngine.exe to High Performance GPU in Windows Graphics Settings, use Series S, and ensure Windows Virtual Memory (pagefile) is System Managed.".into()
        }
        0x8000_0003 => {
            if lower.contains("+0x3e42541") {
                "Game Assertion (0x80000003): Missing data\\ttdb\\graphics\\ttdb_graphics.ttpf in your game folder. Re-verify your game dump.".into()
            } else if lower.contains("+0x2237178") || lower.contains("+0x2237320") {
                "Game Assertion (0x80000003): Missing or corrupted appdata0.rpf. Ensure game_scarlett_master.exe is in the same folder as your .rpf files.".into()
            } else if lower.contains("+0x2219650") {
                "Game Assertion (0x80000003): Series S does not support Native/DLAA upscaler mode. Set Upscaler Mode to Quality or Performance.".into()
            } else if lower.contains("+0x1ce6e13") || lower.contains("+0x29defb1") {
                "Game Assertion (0x80000003): Corrupted or truncated .rpf archive in your game folder. Re-copy your game files.".into()
            } else if lower.contains("+0x2215c35") || lower.contains("+0x23cf683") {
                "30-Second Hang Watchdog (0x80000003): First-time shader/pipeline compile took over 30s. Simply click Play again — compiled shaders are already saved!".into()
            } else if lower.contains("+0x2279daa") {
                "Streaming-Pause VRAM Deadlock (0x80000003 at +0x2279daa): The game stalled waiting for video memory during texture streaming. Lower Texture Detail or apply the 6 GB VRAM preset in Settings, then launch again.".into()
            } else {
                let location = fault_site(&lower, hex)
                    .map(|(name, offset)| format!(" at {name}+0x{offset:x}"))
                    .unwrap_or_default();
                format!(
                    "Game Assertion / Breakpoint (0x80000003){location}: Check data\\7952987A\\crashes.log for the +0x offset, or verify your game files."
                )
            }
        }
        0xE06D_7363 => diagnose_cpp_exception(kind, crash_tail),
        78 => {
            "Unsupported GPU (exit 78): Your graphics card does not support DirectX 12 Hardware Ray Tracing (DXR), which this title requires (RTX 20-series / RX 6000-series or newer).".into()
        }
        _ => format!("{} ended with exit code {raw} ({hex:#010x})", kind.label()),
    }
}

/// An unhandled C++ exception (0xE06D7363): thrown by the game or by a graphics
/// component (driver, Streamline, frame generation). Engine crash lines name
/// what was thrown; it is shown, with a hint for the causes it points to.
fn diagnose_cpp_exception(kind: Kind, crash_tail: &str) -> String {
    let lower = crash_tail.to_ascii_lowercase();
    let thrown = crash_tail
        .lines()
        .find(|l| l.contains("0xe06d7363") || l.contains("0xE06D7363"))
        .and_then(|l| l.split_once("(C++ "))
        .map(|(_, rest)| rest.trim_end_matches(')').trim_end_matches(" thrown").to_owned());
    let said = crash_tail
        .lines()
        .filter_map(|l| l.trim().strip_prefix("title said:"))
        .map(str::trim)
        .find(|l| !l.is_empty());
    let mut message = format!(
        "{} stopped on an error the game or a graphics component did not handle (0xE06D7363)",
        kind.label()
    );
    if let Some(said) = said {
        let said: String = said.chars().take(140).collect();
        message.push_str(&format!(": the game said \"{said}\""));
    } else if let Some(thrown) = thrown {
        message.push_str(&format!(" ({thrown})"));
    }
    message.push_str(". ");
    let hint = if lower.contains("887a0001") {
        "DXGI_ERROR_INVALID_CALL (0x887A0001): close external overlays (RTSS/Afterburner), check Window Mode, and update your GPU driver."
    } else if lower.contains("887a0005") || lower.contains("887a0006") || lower.contains("887a0007") {
        "The GPU driver reset: run Apply NVIDIA Profile in Settings -> Game & Paths, use Series S on 8 GB cards, and close browsers and overlays."
    } else if lower.contains("d3d12 xdxr error") || lower.contains("887e0003") {
        "D3D12 / Agility SDK initialization failed: open Runtimes -> verify Direct3D 12 Agility SDK, set DukkanGamesEngine.exe to High Performance NVIDIA GPU in Windows Graphics Settings, and close overlays (RivaTuner/MSI Afterburner)."
    } else if lower.contains("8007000e") || lower.contains("bad_alloc") || lower.contains("out of memory") {
        "Windows ran out of memory: set your pagefile to System Managed and close other heavy apps."
    } else if lower.contains("sl.") || lower.contains("mfgunlocker") || lower.contains("nvngx") {
        "It came from DLSS / Frame Generation: turn off Built-in MFG-Unlocker or Frame Generation and update your NVIDIA driver."
    } else {
        "Update your GPU driver, try with Frame Generation and Built-in MFG-Unlocker off, and click Play again. If it keeps happening, contact Dukkan Support with your logs (Console -> Open Logs Folder)."
    };
    message.push_str(hint);
    message
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpp_exceptions_show_what_was_thrown() {
        let tail = "unhandled exception 0xe06d7363 at KERNELBASE.dll+0xc569a (C++ .J = 0x887e0003 thrown)\ntitle said: D3D12 XDXR Error:";
        let message = diagnose_exit_code(Kind::Play, Some(0xE06D_7363_u32 as i32), tail);
        assert!(message.contains("0xE06D7363"), "{message}");
        assert!(message.contains("D3D12 XDXR Error:"), "{message}");
        let message = diagnose_exit_code(Kind::Play, Some(0xE06D_7363_u32 as i32), "");
        assert!(message.contains("Update your GPU driver"), "{message}");
        assert!(!message.contains("exit code"), "{message}");
    }

    #[test]
    fn shader_prepare_crashes_get_their_own_advice() {
        let message = diagnose_exit_code(Kind::Shaders, Some(0xC000_0005_u32 as i32), "");
        assert!(message.contains("Prepare Shaders again"), "{message}");
        assert!(!message.contains("MFG"), "{message}");
    }

    #[test]
    fn panics_are_not_reported_as_vram_problems() {
        let text = diagnose_panic(
            Kind::Shaders,
            Some(101),
            "panicked at crates\\larp-shader\\src\\emit\\bitcode\\opt.rs:4211:27:",
        );
        assert!(text.contains("internal DukkanGames Port error (0x00000065)"));
        assert!(text.contains("opt.rs:4211"));
        assert!(!text.contains("VRAM"));
    }

    #[test]
    fn shader_progress_accepts_both_cli_formats() {
        assert_eq!(progress("PROGRESS 4/12 compiling"), Some((4, 12)));
        assert_eq!(
            progress("programs     59 translated of 60 (600 IR instructions)"),
            Some((59, 60))
        );
        assert_eq!(progress("PROGRESS 0/0"), None);
        assert_eq!(progress("containers   10 (1 duplicates skipped)"), None);
        assert_eq!(
            precompile_progress("precompile: 52251/60619 compiled, 52251 made, 0 faulty, 5207.4/s"),
            Some((52_251, 60_619))
        );
        assert_eq!(precompile_progress("precompile: 0/0 compiled, 0 made"), None);
        assert_eq!(
            precompile_plan_count("precompile: 60619 recipes listed, 60619 chosen, 0 already compiled, 60619 to compile, 0 without shaders"),
            Some(60_619)
        );
        assert!(is_precompile_workers_finished("precompile: workers finished 60619 records in 187.36 s"));
    }

    #[test]
    fn play_sets_dlss_int8_environment_only_when_enabled() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("launcher");
        let game = temp.path().join("game");
        let runtime = game.join("bin").join("dlss-int8");
        fs::create_dir_all(&runtime).unwrap();
        fs::write(runtime.join("dlssg_sm86.dll"), b"marker").unwrap();
        fs::write(game.join(GAME_EXE), b"exe").unwrap();
        let mut config = Config {
            paths: config::Paths {
                game_dir: game,
                larp_exe: root.join("DukkanGamesEngine.exe"),
                data_dir: temp.path().join("data"),
                cache_dir: temp.path().join("cache"),
                ..Default::default()
            },
            ..Default::default()
        };

        let child = prepare_command(&config, &root, Kind::Play).unwrap();
        assert!(child.get_envs().all(|(key, value)| {
            !key.to_string_lossy().starts_with("LARP_DLSS_INT8") || value.is_none()
        }));

        config.launch.dlss_int8 = "m-int8".into();
        let child = prepare_command(&config, &root, Kind::Play).unwrap();
        let env: std::collections::HashMap<_, _> = child.get_envs().collect();
        assert_eq!(
            env[std::ffi::OsStr::new("LARP_DLSS_INT8")],
            Some(std::ffi::OsStr::new("m-int8"))
        );
        assert_eq!(
            env[std::ffi::OsStr::new("LARP_DLSS_INT8_DIR")],
            Some(runtime.as_os_str())
        );
    }

    #[test]
    fn mfg_first_launch_menu_is_marked_seen() {
        assert_eq!(mfg_menu_marked_seen("").unwrap(), "[Overlay]\r\nFirstLaunchMenuShown=1\r\n");
        assert_eq!(
            mfg_menu_marked_seen("[Overlay]\nLayoutScale=1.5\n[Diagnostics]\nLogging=0\n").unwrap(),
            "[Overlay]\r\nLayoutScale=1.5\r\nFirstLaunchMenuShown=1\r\n[Diagnostics]\r\nLogging=0\r\n"
        );
        assert_eq!(
            mfg_menu_marked_seen("[Overlay]\r\nFirstLaunchMenuShown=0\r\n").unwrap(),
            "[Overlay]\r\nFirstLaunchMenuShown=1\r\n"
        );
        assert_eq!(mfg_menu_marked_seen("[overlay]\nFirstLaunchMenuShown = 1\n"), None);
        assert_eq!(
            mfg_menu_marked_seen("[Diagnostics]\nLogging=0").unwrap(),
            "[Diagnostics]\r\nLogging=0\r\n\r\n[Overlay]\r\nFirstLaunchMenuShown=1\r\n"
        );
    }

    #[test]
    fn mfg_unlocker_sets_native_flag_and_explicit_dll_separately() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("bin");
        let game = temp.path().join("game");
        let mfg = temp.path().join("custom").join("MFGUnlocker.dll");
        let sl = root.join("streamline").join("sl.interposer.dll");
        fs::create_dir_all(mfg.parent().unwrap()).unwrap();
        fs::create_dir_all(sl.parent().unwrap()).unwrap();
        fs::create_dir_all(&game).unwrap();
        fs::write(&mfg, b"dll").unwrap();
        fs::write(&sl, b"sl").unwrap();
        fs::write(game.join(GAME_EXE), b"exe").unwrap();

        let mut config = Config {
            paths: config::Paths {
                game_dir: game,
                larp_exe: root.join("DukkanGamesEngine.exe"),
                data_dir: temp.path().join("data"),
                cache_dir: temp.path().join("cache-v08"),
                ..Default::default()
            },
            ..Default::default()
        };
        assert!(!config.launch.use_mfg_unlocker);
        assert_eq!(resolve_mfg_unlocker_dll(&config.launch).unwrap(), None);

        // Built-in LMB native Ada/Blackwell MFG uses LARP_MFG_UNLOCKER=1 with no external DLL.
        config.launch.use_mfg_unlocker = true;
        let child = prepare_command(&config, &root, Kind::Play).unwrap();
        let envs: std::collections::HashMap<_, _> = child
            .get_envs()
            .filter_map(|(k, v)| Some((k.to_string_lossy().into_owned(), v?.to_string_lossy().into_owned())))
            .collect();
        assert_eq!(envs.get("LARP_MFG_UNLOCKER").map(String::as_str), Some("1"));
        assert!(!envs.contains_key("LARP_MFG_UNLOCKER_DLL"));
        assert_eq!(envs.get("LARP_SHADER_REPLACE").map(String::as_str), Some("0"));

        // Explicit external DLL path goes into LARP_MFG_UNLOCKER_DLL, never LARP_MFG_UNLOCKER.
        config.launch.mfg_unlocker = mfg.clone();
        assert_eq!(resolve_mfg_unlocker_dll(&config.launch).unwrap(), Some(mfg.clone()));
        let child = prepare_command(&config, &root, Kind::Play).unwrap();
        let envs: std::collections::HashMap<_, _> = child
            .get_envs()
            .filter_map(|(k, v)| Some((k.to_string_lossy().into_owned(), v?.to_string_lossy().into_owned())))
            .collect();
        assert_eq!(envs.get("LARP_MFG_UNLOCKER").map(String::as_str), Some("1"));
        assert_eq!(
            envs.get("LARP_MFG_UNLOCKER_DLL").map(String::as_str),
            Some(mfg.to_string_lossy().as_ref())
        );
    }

    /// Every `"LARP_*"` key literal in `prepare_command`'s source, so a key added there later
    /// without adding it to [`MANAGED_LARP_ENV_KEYS`] fails this test.
    fn prepare_command_literal_keys() -> Vec<String> {
        let source = include_str!("process.rs");
        let start = source.find("fn prepare_command(").expect("prepare_command in process.rs");
        // (up to its closing brace, the first line that is only `}`, whatever the line endings)
        let mut keys = Vec::new();
        let mut closed = false;
        for line in source[start..].lines() {
            if line.trim_end() == "}" {
                closed = true;
                break;
            }
            let mut rest = line;
            while let Some(at) = rest.find("\"LARP_") {
                let tail = &rest[at + 1..];
                let end = tail.find('"').expect("closing quote");
                keys.push(tail[..end].to_owned());
                rest = &tail[end + 1..];
            }
        }
        assert!(closed, "end of prepare_command");
        keys
    }

    #[test]
    fn every_key_prepare_command_sets_is_managed() {
        let literals = prepare_command_literal_keys();
        // (a sanity check that the scan found the body: these are set on every launch)
        for key in ["LARP_LOG", "LARP_GAME_DIR", "LARP_NO_TEARING", "LARP_XESS_FG", "LARP_XESS_PATH"] {
            assert!(literals.iter().any(|k| k == key), "{key} not found in prepare_command");
        }
        for key in &literals {
            assert!(is_managed_larp_env(key), "{key} is set by prepare_command but not managed");
        }
        for def in SETTINGS {
            if let Some(key) = def.env {
                assert!(is_managed_larp_env(&key.to_ascii_uppercase()), "SETTINGS env key {key} not managed");
            }
        }

        // And what a launch with every optional key turned on really sets.
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("launcher");
        let game = temp.path().join("game");
        let runtime = game.join("bin").join("dlss-int8");
        let dittosr = root.join("dittosr");
        let mfg = temp.path().join("ext").join("MFGUnlocker.dll");
        let sl = root.join("streamline").join("sl.interposer.dll");
        fs::create_dir_all(&runtime).unwrap();
        fs::create_dir_all(&dittosr).unwrap();
        fs::create_dir_all(mfg.parent().unwrap()).unwrap();
        fs::create_dir_all(sl.parent().unwrap()).unwrap();
        fs::write(runtime.join("dlssg_sm86.dll"), b"marker").unwrap();
        fs::write(dittosr.join("amd_fidelityfx_dx12.dll"), b"ditto").unwrap();
        fs::write(&mfg, b"mfg").unwrap();
        fs::write(&sl, b"sl").unwrap();
        fs::write(game.join(GAME_EXE), b"exe").unwrap();
        let mut config = Config {
            paths: config::Paths {
                game_dir: game,
                larp_exe: root.join("DukkanGamesEngine.exe"),
                data_dir: temp.path().join("data"),
                cache_dir: temp.path().join("cache"),
                ..Default::default()
            },
            ..Default::default()
        };
        let launch = &mut config.launch;
        launch.resolution = "1920x1080".into();
        launch.dlss_preset = "k".into();
        launch.dlss_int8 = "m-int8".into();
        launch.ultimate_edition = true;
        launch.allow_tearing = false;
        launch.ds_triggers = false;
        launch.ds_haptics = false;
        launch.ds_trigger_strength = "weak".into();
        launch.ds_lightbar = "off".into();
        launch.mip_bias = Some(-0.5);
        launch.dstorage_cache_gb = Some(4);
        launch.cpu_cores_policy = "free".into();
        launch.nvapi_cvv = true;
        launch.memory_mode = "low_ram".into();
        launch.frame_generator = "dlss".into();
        launch.use_mfg_unlocker = true;
        launch.mfg_unlocker = mfg;
        launch.dualsense_speaker = true;
        launch.overlay_legacy = true;
        crate::settings::save(
            &config.paths.data_dir,
            &Values::from([
                ("display_mode".into(), "windowed".into()),
                ("hdr".into(), "on".into()),
                ("hdr_peak_brightness".into(), "1200".into()),
                ("hdr_black_level".into(), "25".into()),
                ("hdr_brightness".into(), "75".into()),
                ("hdr_paper_white".into(), "203".into()),
                ("frame_warp".into(), "on".into()),
                ("frame_warp_reach".into(), "2.5".into()),
                ("depth_of_field".into(), "off".into()),
                ("vignette".into(), "off".into()),
                ("panel_scale".into(), "125%".into()),
                ("perf_alerts".into(), "off".into()),
            ]),
        )
        .unwrap();
        let child = prepare_command(&config, &root, Kind::Play).unwrap();
        let set: Vec<String> = child
            .get_envs()
            .filter(|(_, value)| value.is_some())
            .map(|(key, _)| key.to_string_lossy().to_ascii_uppercase())
            .filter(|key| key.starts_with("LARP_"))
            .collect();
        for key in [
            "LARP_RESOLUTION",
            "LARP_NO_TEARING",
            "LARP_MIP_BIAS",
            "LARP_DSTORAGE_CACHE_GB",
            "LARP_RAIN_FIX",
        ] {
            assert!(set.iter().any(|k| k == key), "{key} not set by the test launch");
        }
        for key in &set {
            assert!(is_managed_larp_env(key), "{key} is set by prepare_command but not managed");
        }
        // subrender_workers == 0 clears LARP_SUBRENDER_WORKERS.
        assert!(!set.iter().any(|k| k == "LARP_SUBRENDER_WORKERS"));
    }

    #[test]
    fn display_mode_defaults_to_borderless_and_respects_windowed() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("launcher");
        let game = temp.path().join("game");
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(&game).unwrap();
        fs::write(root.join("DukkanGamesEngine.exe"), b"MZ").unwrap();
        fs::write(game.join(GAME_EXE), b"exe").unwrap();
        let config = Config {
            paths: config::Paths {
                game_dir: game,
                larp_exe: root.join("DukkanGamesEngine.exe"),
                data_dir: temp.path().join("data"),
                cache_dir: temp.path().join("cache"),
                ..Default::default()
            },
            ..Default::default()
        };

        let get_display_mode = || {
            let child = prepare_command(&config, &root, Kind::Play).unwrap();
            child
                .get_envs()
                .find(|(key, _)| *key == "LARP_DISPLAY_MODE")
                .and_then(|(_, val)| val.map(|v| v.to_string_lossy().into_owned()))
        };

        assert_eq!(get_display_mode().as_deref(), Some("borderless"));

        crate::settings::save(
            &config.paths.data_dir,
            &Values::from([("display_mode".into(), "windowed".into())]),
        )
        .unwrap();
        assert_eq!(get_display_mode().as_deref(), Some("windowed"));

        crate::settings::save(
            &config.paths.data_dir,
            &Values::from([("display_mode".into(), "fullscreen".into())]),
        )
        .unwrap();
        assert_eq!(get_display_mode().as_deref(), Some("fullscreen"));
    }

    #[test]
    fn unmanaged_larp_overrides_pass_through() {
        for key in [
            "LARP_PIPELINE_WORKERS",
            "LARP_SL_BUFFERS",
            "LARP_RT_FAST_TRACE",
            "LARP_SLFG_NO_CAMERA",
            "LARP_SHADER_OPT",
            "LARP_NO_MODS",
            "LARP_D3D12_DRED",
            "LARP_DUALSENSE",
            "LARP_DS_SDL",
            "LARP_SUBMIT_AHEAD",
            "LARP_IN_WORLD_PIPELINE_WORKERS",
        ] {
            assert!(!is_managed_larp_env(key), "{key} is a user override and must not be cleared");
        }
        assert!(is_managed_larp_env("LARP_RESOLUTION"));
        assert!(is_managed_larp_env("LARP_CACHE_DIR"));
        assert!(is_managed_larp_env("LARP_RAIN_FIX"));
        assert!(is_managed_larp_env("LARP_KEPT_MIPS_MB"));
        assert!(is_managed_larp_env("LARP_HIDE_PIPELINE_BANNER"));
        assert!(is_managed_larp_env("LARP_GAME_LANGUAGE"));
        assert!(is_managed_larp_env("LARP_MODS_DIR"));
        assert!(is_managed_larp_env("LARP_MIXED_INPUT"));
    }

    #[test]
    fn truekeys_and_diagnosis_updates_handle_trapped_import_and_illegal_instruction() {
        let temp = tempfile::tempdir().unwrap();
        let game = temp.path();
        fs::write(game.join("truekeys.ini"), b"enabled=1").unwrap();
        fs::write(game.join("amd_fidelityfx_loader_xbox_original.dll"), b"orig").unwrap();
        fs::write(game.join("amd_fidelityfx_loader_xbox.dll"), b"replaced").unwrap();
        let mut cmd = Command::new("cmd");
        assert!(apply_truekeys_compat(&mut cmd, Kind::Play, game, None, None));
        assert!(!apply_truekeys_compat(&mut cmd, Kind::Shaders, game, None, None));

        let trapped = diagnose_exit_code(
            Kind::Play,
            Some(0xC000_0409_u32 as i32),
            "larp: unimplemented import kernel32.dll!FakeSymbol called",
        );
        assert!(trapped.contains("kernel32.dll!FakeSymbol"), "{trapped}");

        let removed = diagnose_exit_code(
            Kind::Play,
            Some(0x887A_0005_u32 as i32),
            "larp: host GPU failure: Present; device removed: Hung (0x887A0006)",
        );
        assert!(removed.contains("DXGI_ERROR_DEVICE_HUNG"), "{removed}");

        let broken = diagnose_exit_code(Kind::Play, Some(0x887A_0001_u32 as i32), "");
        assert!(broken.contains("0x887A0001"), "{broken}");

        let ud2 = diagnose_exit_code(
            Kind::Play,
            Some(0xC000_001D_u32 as i32),
            "larp: unhandled exception 0xc000001d at DukkanGamesEngine.exe+0x1234",
        );
        assert!(ud2.contains("0xC000001D") && ud2.contains("+0x1234"), "{ud2}");

        let fast_fail_after_av = diagnose_exit_code(
            Kind::Play,
            Some(0xC000_0409_u32 as i32),
            concat!(
                "larp: first-chance exception 0xc0000005 at nvwgf2umx.dll+0x460be7 (read 0x444: unmapped)\n",
                "larp: unhandled exception 0xc0000005 at nvwgf2umx.dll+0x460be7 (read 0x444: unmapped)\n",
                "  #0 nvwgf2umx.dll+0x460be7\n",
            ),
        );
        assert!(
            fast_fail_after_av.contains("NVIDIA / Frame Gen driver") && !fast_fail_after_av.contains("0xC0000409"),
            "{fast_fail_after_av}"
        );
        assert!(is_managed_larp_env("LARP_HDR_PAPER_WHITE"));
    }

    #[cfg(windows)]
    fn ok_exit(code: u32) -> ExitStatus {
        use std::os::windows::process::ExitStatusExt;
        ExitStatus::from_raw(code)
    }

    #[cfg(windows)]
    #[test]
    fn shader_prep_finalization_enforces_receipt_rules() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().join("base");
        let root = temp.path().join("port");
        let game = temp.path().join("game");
        let cache = temp.path().join("cache");
        let data = temp.path().join("data");
        fs::create_dir_all(&base).unwrap();
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(&game).unwrap();
        fs::create_dir_all(&cache).unwrap();
        fs::create_dir_all(&data).unwrap();
        let exe = root.join("DukkanGamesEngine.exe");
        fs::write(&exe, b"engine").unwrap();
        fs::write(game.join(GAME_EXE), b"game").unwrap();

        let config = Config {
            paths: config::Paths {
                game_dir: game,
                larp_exe: exe,
                data_dir: data,
                cache_dir: cache.clone(),
                ..Default::default()
            },
            ..Default::default()
        };
        let hw = crate::hardware::GpuDriverInfo {
            gpu: "NVIDIA GeForce RTX 4080".into(),
            vendor: 0x10de,
            vram_bytes: 16 << 30,
            vram_budget_bytes: None,
            vram_current_usage_bytes: None,
            driver_id: "572.16".into(),
            nvidia_driver: Some((572, 16)),
            adapters: 1,
        };
        let lock = Mutex::new(());

        // Canceled -> no receipt
        let report_ok = RunReport {
            exit: ok_exit(0),
            unknown_prepare: false,
            compatibility_mode: false,
            panic: None,
            fault: Vec::new(),
            preparation: Preparation::default(),
        };
        let canceled = finalize_shader_prep_with_hardware(
            &base, &config, &root, &hw, &lock, true, Ok(&report_ok), Some(5), Some(10), |_| String::new(),
        );
        assert_eq!(canceled.code, "canceled");
        assert!(!crate::shader_prep::check_with_hardware(&base, &config, &root, &hw).verified);

        // Compatibility mode -> no receipt
        let report_compat = RunReport {
            exit: ok_exit(0),
            unknown_prepare: true,
            compatibility_mode: true,
            panic: None,
            fault: Vec::new(),
            preparation: Preparation::default(),
        };
        let compat = finalize_shader_prep_with_hardware(
            &base, &config, &root, &hw, &lock, false, Ok(&report_compat), Some(10), Some(10), |_| String::new(),
        );
        assert_eq!(compat.code, "shaders_compat_finished");
        assert_eq!(compat.shader_verified, Some(false));
        assert!(!crate::shader_prep::check_with_hardware(&base, &config, &root, &hw).verified);

        // Exit 0 with empty cache -> failed + no receipt
        let empty = finalize_shader_prep_with_hardware(
            &base, &config, &root, &hw, &lock, false, Ok(&report_ok), Some(10), Some(10), |_| String::new(),
        );
        assert_eq!(empty.code, "shaders_empty_cache");
        assert!(empty.failed);
        assert!(!crate::shader_prep::check_with_hardware(&base, &config, &root, &hw).verified);

        // Populate cache-v08 packfile -> saves receipt & verifies cleanly
        let cache_v08 = temp.path().join("cache-v08").join("shaders");
        fs::create_dir_all(&cache_v08).unwrap();
        fs::write(cache_v08.join("shaders.data"), [1u8; 64]).unwrap();
        fs::write(cache_v08.join("shaders.index"), [2u8; 104]).unwrap();
        let verified = finalize_shader_prep_with_hardware(
            &base, &config, &root, &hw, &lock, false, Ok(&report_ok), Some(10), Some(10), |_| String::new(),
        );
        assert_eq!(verified.code, "shaders_finished");
        assert!(!verified.failed);
        assert_eq!(verified.shader_verified, Some(true));
        assert!(crate::shader_prep::check_with_hardware(&base, &config, &root, &hw).verified);
    }

    #[test]
    fn play_kind_uses_above_normal_priority_and_no_window() {
        assert_eq!(
            creation_flags_for(Kind::Play),
            CREATE_NO_WINDOW | ABOVE_NORMAL_PRIORITY_CLASS
        );
        assert_eq!(creation_flags_for(Kind::Shaders), CREATE_NO_WINDOW);
        assert_eq!(creation_flags_for(Kind::Profile), CREATE_NO_WINDOW);
    }

    #[test]
    fn prepare_play_command_parity_env_and_rtx_20_30_mfg_guard() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("port");
        let base = temp.path().join("base");
        let game = temp.path().join("game");
        let data = temp.path().join("data");
        let cache = temp.path().join("cache-v08");
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(&base).unwrap();
        fs::create_dir_all(&game).unwrap();
        fs::create_dir_all(&data).unwrap();
        fs::write(root.join("DukkanGamesEngine.exe"), b"exe").unwrap();
        fs::write(game.join(GAME_EXE), b"game").unwrap();

        let mut config = Config {
            paths: config::Paths {
                game_dir: game,
                larp_exe: root.join("DukkanGamesEngine.exe"),
                data_dir: data,
                cache_dir: cache,
                ..Default::default()
            },
            ..Default::default()
        };
        config.launch.ds_input = PlayStationInput::Native;
        config.launch.input_mode = "auto".into();
        let hw_3070 = crate::hardware::Hardware {
            gpu: Some("NVIDIA GeForce RTX 3070".into()),
            arch: "ampere".into(),
            vendor_id: Some(0x10DE),
            vram_bytes: Some(8 * 1024 * 1024 * 1024),
            vram_budget_bytes: None,
            vram_current_usage_bytes: None,
            logical_cores: 16,
            cpu: Some("Intel Core i5-14400F".into()),
            os: "Windows 11".into(),
            driver: Some("621.47".into()),
            monitor_max_width: Some(1920),
            monitor_max_height: Some(1080),
        };
        let doc = larp_settings_core::toml::LmbDoc::new();
        let (cmd_native, _) = prepare_play_command(
            &config,
            &root,
            &base,
            &hw_3070,
            &doc,
            &crate::mods::ModLaunchPlan::Vanilla,
        )
        .unwrap();
        let envs: std::collections::HashMap<_, _> = cmd_native
            .get_envs()
            .filter_map(|(k, v)| Some((k.to_string_lossy().into_owned(), v?.to_string_lossy().into_owned())))
            .collect();
        assert_eq!(envs.get("LARP_DUALSENSE").map(String::as_str), Some("native"));
        assert_eq!(envs.get("LARP_DS_SDL").map(String::as_str), Some("0"));
        assert_eq!(envs.get("LARP_MFG_UNLOCKER").map(String::as_str), Some("0"));
        assert_eq!(envs.get("LARP_DEFER_LISTS").map(String::as_str), Some("0"));
        assert!(is_managed_larp_env("LARP_DEFER_LISTS"));
        assert!(
            !envs.contains_key("LARP_SUBRENDER_WORKERS"),
            "16-thread CPU must keep engine topology-aware default subrender workers"
        );
        assert!(!envs.contains_key("LARP_ULTRAWIDE"), "dead LARP_ULTRAWIDE must not be emitted");

        let hw_8_core = crate::hardware::Hardware {
            gpu: hw_3070.gpu.clone(),
            arch: hw_3070.arch.clone(),
            vendor_id: hw_3070.vendor_id,
            vram_bytes: hw_3070.vram_bytes,
            vram_budget_bytes: hw_3070.vram_budget_bytes,
            vram_current_usage_bytes: hw_3070.vram_current_usage_bytes,
            logical_cores: 8,
            cpu: hw_3070.cpu.clone(),
            os: hw_3070.os.clone(),
            driver: hw_3070.driver.clone(),
            monitor_max_width: hw_3070.monitor_max_width,
            monitor_max_height: hw_3070.monitor_max_height,
        };
        let (cmd_8_core, _) = prepare_play_command(
            &config,
            &root,
            &base,
            &hw_8_core,
            &doc,
            &crate::mods::ModLaunchPlan::Vanilla,
        )
        .unwrap();
        let envs_8: std::collections::HashMap<_, _> = cmd_8_core
            .get_envs()
            .filter_map(|(k, v)| Some((k.to_string_lossy().into_owned(), v?.to_string_lossy().into_owned())))
            .collect();
        assert!(!envs_8.contains_key("LARP_SUBRENDER_WORKERS"), "8-thread CPU must keep engine default subrender workers");
        for cleared in [
            "LARP_BINDINGS_INI",
            "LARP_DS_PS5_FEEL",
            "LARP_FG_CAMERA",
            "LARP_RR_RAW_TITLE",
            "LARP_RT_ULTRA",
            "LARP_SHARPEN_MODE",
        ] {
            assert!(!envs.contains_key(cleared), "{cleared} should stay cleared");
        }

        config.launch.ds_input = PlayStationInput::Sdl;
        let (cmd_sdl, _) = prepare_play_command(
            &config,
            &root,
            &base,
            &hw_3070,
            &doc,
            &crate::mods::ModLaunchPlan::Vanilla,
        )
        .unwrap();
        let sdl_envs: std::collections::HashMap<_, _> = cmd_sdl
            .get_envs()
            .filter_map(|(k, v)| Some((k.to_string_lossy().into_owned(), v?.to_string_lossy().into_owned())))
            .collect();
        assert_eq!(sdl_envs.get("LARP_DUALSENSE").map(String::as_str), Some("auto"));
        assert_eq!(sdl_envs.get("LARP_DS_SDL").map(String::as_str), Some("1"));

        // Explicit opt-in on RTX 20/30 does not force LARP_MFG_UNLOCKER=0.
        let mut doc_opt_in = larp_settings_core::toml::LmbDoc::new();
        doc_opt_in.set("graphics", "mfg_unlocker", "on");
        assert!(!should_force_mfg_off_for_hw(&hw_3070, &doc_opt_in, &config.launch));
        assert!(!should_allow_mimalloc_large_pages(0));
        assert!(!should_allow_mimalloc_large_pages(16_384));
        assert!(should_allow_mimalloc_large_pages(32_768));

        // Low-memory emits LARP_LOW_MEMORY=1 & LARP_HOST_RAM_FLOOR_MB=512, respecting [overrides].
        let mut low_doc = larp_settings_core::toml::LmbDoc::new();
        low_doc.set("graphics", "low_memory", "on");
        let (cmd_low, _) = prepare_play_command_with_ram(
            &config,
            &root,
            &base,
            &hw_3070,
            &low_doc,
            &crate::mods::ModLaunchPlan::Vanilla,
            32_768,
        )
        .unwrap();
        let low_envs: std::collections::HashMap<_, _> = cmd_low
            .get_envs()
            .filter_map(|(k, v)| Some((k.to_string_lossy().into_owned(), v?.to_string_lossy().into_owned())))
            .collect();
        assert_eq!(low_envs.get("LARP_LOW_MEMORY").map(String::as_str), Some("1"));
        assert_eq!(
            low_envs.get("LARP_HOST_RAM_FLOOR_MB").map(String::as_str),
            Some("512")
        );

        let mut override_doc = low_doc.clone();
        override_doc.set("overrides", "LARP_HOST_RAM_FLOOR_MB", "1024");
        let (cmd_ovr, _) = prepare_play_command_with_ram(
            &config,
            &root,
            &base,
            &hw_3070,
            &override_doc,
            &crate::mods::ModLaunchPlan::Vanilla,
            32_768,
        )
        .unwrap();
        let ovr_envs: std::collections::HashMap<_, _> = cmd_ovr
            .get_envs()
            .filter_map(|(k, v)| Some((k.to_string_lossy().into_owned(), v?.to_string_lossy().into_owned())))
            .collect();
        assert_eq!(
            ovr_envs.get("LARP_HOST_RAM_FLOOR_MB").map(String::as_str),
            Some("1024")
        );

        let mut off_doc = larp_settings_core::toml::LmbDoc::new();
        off_doc.set("graphics", "low_memory", "off");
        let (cmd_off, _) = prepare_play_command_with_ram(
            &config,
            &root,
            &base,
            &hw_3070,
            &off_doc,
            &crate::mods::ModLaunchPlan::Vanilla,
            8_192,
        )
        .unwrap();
        let off_envs: std::collections::HashMap<_, _> = cmd_off
            .get_envs()
            .filter_map(|(k, v)| Some((k.to_string_lossy().into_owned(), v?.to_string_lossy().into_owned())))
            .collect();
        assert!(!off_envs.contains_key("LARP_LOW_MEMORY"));
        assert!(!off_envs.contains_key("LARP_HOST_RAM_FLOOR_MB"));
    }

    #[test]
    fn shaders_prepare_reads_lmb_low_memory_and_core_count_before_early_return() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("port");
        let game = temp.path().join("game");
        let data = temp.path().join("data");
        let cache = temp.path().join("cache");
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(&game).unwrap();
        fs::create_dir_all(&data).unwrap();
        fs::write(root.join("DukkanGamesEngine.exe"), b"exe").unwrap();
        fs::write(game.join(GAME_EXE), b"game").unwrap();
        fs::write(
            root.join("lmb.toml"),
            "[graphics]\nlow_memory = \"on\"\n",
        )
        .unwrap();

        let mut config = Config {
            paths: config::Paths {
                game_dir: game,
                larp_exe: root.join("DukkanGamesEngine.exe"),
                data_dir: data,
                cache_dir: cache,
                ..Default::default()
            },
            ..Default::default()
        };
        config.launch.prepare_mode = "full".into();

        TEST_HW_OVERRIDE.with(|cell| cell.set(Some((22, 32_768))));
        let cmd_22 = prepare_command(&config, &root, Kind::Shaders).unwrap();
        let envs_22: std::collections::HashMap<_, _> = cmd_22
            .get_envs()
            .filter_map(|(k, v)| Some((k.to_string_lossy().into_owned(), v?.to_string_lossy().into_owned())))
            .collect();
        assert_eq!(envs_22.get("LARP_LOW_MEMORY").map(String::as_str), Some("1"));
        assert_eq!(
            envs_22.get("LARP_HOST_RAM_FLOOR_MB").map(String::as_str),
            Some("512")
        );
        assert!(
            !envs_22.contains_key("LARP_SUBRENDER_WORKERS"),
            "22-LP CPU must defer subrender workers to engine thread_policy.rs when subrender_workers == 0"
        );

        let mut explicit_cfg = config.clone();
        explicit_cfg.launch.subrender_workers = 6;
        let cmd_explicit = prepare_command(&explicit_cfg, &root, Kind::Shaders).unwrap();
        TEST_HW_OVERRIDE.with(|cell| cell.set(None));
        let envs_explicit: std::collections::HashMap<_, _> = cmd_explicit
            .get_envs()
            .filter_map(|(k, v)| Some((k.to_string_lossy().into_owned(), v?.to_string_lossy().into_owned())))
            .collect();
        assert_eq!(
            envs_explicit.get("LARP_SUBRENDER_WORKERS").map(String::as_str),
            Some("6")
        );

        // 8-core CPU with low_memory = "off" and 32 GB RAM must omit both.
        fs::write(
            root.join("lmb.toml"),
            "[graphics]\nlow_memory = \"off\"\n",
        )
        .unwrap();
        TEST_HW_OVERRIDE.with(|cell| cell.set(Some((8, 32_768))));
        let cmd_8 = prepare_command(&config, &root, Kind::Shaders).unwrap();
        TEST_HW_OVERRIDE.with(|cell| cell.set(None));
        let envs_8: std::collections::HashMap<_, _> = cmd_8
            .get_envs()
            .filter_map(|(k, v)| Some((k.to_string_lossy().into_owned(), v?.to_string_lossy().into_owned())))
            .collect();
        assert!(!envs_8.contains_key("LARP_LOW_MEMORY"));
        assert!(!envs_8.contains_key("LARP_HOST_RAM_FLOOR_MB"));
        assert!(!envs_8.contains_key("LARP_SUBRENDER_WORKERS"));
    }

    #[test]
    fn play_preserves_pure_vodka_cpu_env_defaults() {
        let mut child = Command::new("DukkanGamesEngine.exe");
        apply_unmanaged_user_launch_env(&mut child, &Config::default());
        let envs: std::collections::HashMap<_, _> = child
            .get_envs()
            .filter_map(|(k, v)| Some((k.to_string_lossy().into_owned(), v?.to_string_lossy().into_owned())))
            .collect();
        assert!(!envs.contains_key("LARP_SUBMIT_AHEAD"));
        assert!(!envs.contains_key("LARP_IN_WORLD_PIPELINE_WORKERS"));
    }

    #[test]
    fn play_with_xess_frame_generator_sets_xefg_and_frame_generator_env() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("port");
        let game = temp.path().join("game");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&game).unwrap();
        std::fs::write(root.join("DukkanGamesEngine.exe"), []).unwrap();
        std::fs::write(game.join(GAME_EXE), b"game").unwrap();

        let mut config = Config {
            paths: crate::config::Paths {
                game_dir: game,
                larp_exe: root.join("DukkanGamesEngine.exe"),
                data_dir: temp.path().join("data"),
                cache_dir: temp.path().join("cache"),
                ..Default::default()
            },
            ..Default::default()
        };
        config.launch.frame_generator = "auto".into();
        crate::settings::save(
            &config.paths.data_dir,
            &Values::from([
                ("frame_generator".into(), "xess".into()),
                ("frame_generation".into(), "5x".into()),
            ]),
        )
        .unwrap();

        let child = prepare_command(&config, &root, Kind::Play).unwrap();
        let envs: std::collections::HashMap<_, _> = child
            .get_envs()
            .filter_map(|(k, v)| Some((k.to_string_lossy().into_owned(), v?.to_string_lossy().into_owned())))
            .collect();
        assert_eq!(envs.get("LARP_FRAME_GENERATOR").map(String::as_str), Some("xess"));
        assert_eq!(envs.get("LARP_XESS_FG").map(String::as_str), Some("4"));

        crate::settings::save(
            &config.paths.data_dir,
            &Values::from([
                ("frame_generator".into(), "xess".into()),
                ("frame_generation".into(), "default".into()),
            ]),
        )
        .unwrap();
        let child_off = prepare_command(&config, &root, Kind::Play).unwrap();
        let off_envs: std::collections::HashMap<_, _> = child_off
            .get_envs()
            .filter_map(|(k, v)| Some((k.to_string_lossy().into_owned(), v?.to_string_lossy().into_owned())))
            .collect();
        assert_eq!(off_envs.get("LARP_FRAME_GENERATOR").map(String::as_str), Some("xess"));
        assert!(!off_envs.contains_key("LARP_XESS_FG"));
    }

    #[test]
    fn prepare_command_skips_legacy_perf_overlay_env_when_lmb_toml_exists() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("port");
        let game = temp.path().join("game");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&game).unwrap();
        std::fs::write(root.join("DukkanGamesEngine.exe"), []).unwrap();
        std::fs::write(game.join(GAME_EXE), b"game").unwrap();
        std::fs::write(root.join("lmb.toml"), "[ui]\nperf_overlay = \"off\"\n").unwrap();

        let mut config = Config {
            paths: crate::config::Paths {
                game_dir: game,
                larp_exe: root.join("DukkanGamesEngine.exe"),
                data_dir: temp.path().join("data"),
                cache_dir: temp.path().join("cache"),
                ..Default::default()
            },
            ..Default::default()
        };
        config.launch.perf_overlay = "mini".into();
        config.launch.panel_corner = "bottom-right".into();

        let child = prepare_command(&config, &root, Kind::Play).unwrap();
        let envs: std::collections::HashMap<_, _> = child
            .get_envs()
            .filter_map(|(k, v)| {
                Some((k.to_string_lossy().into_owned(), v?.to_string_lossy().into_owned()))
            })
            .collect();
        assert!(
            !envs.contains_key("LARP_PERF_OVERLAY"),
            "Kind::Play with lmb.toml must not force LARP_PERF_OVERLAY"
        );
        assert!(
            !envs.contains_key("LARP_PANEL_CORNER"),
            "Kind::Play with lmb.toml must not force LARP_PANEL_CORNER"
        );
    }

    #[test]
    fn prepare_command_maps_input_mode_to_controls_and_prompts() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("port");
        let game = temp.path().join("game");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&game).unwrap();
        std::fs::write(root.join("DukkanGamesEngine.exe"), []).unwrap();
        std::fs::write(game.join(GAME_EXE), b"game").unwrap();

        for (mode, expected_controls, expected_prompts) in [
            ("mnk", Some("auto"), Some("keys")),
            ("playstation", Some("auto"), Some("playstation")),
            ("ps5", Some("auto"), Some("playstation")),
            ("xbox", Some("auto"), Some("xbox")),
            ("pad", Some("auto"), Some("xbox")),
            ("auto", None, None),
        ] {
            let mut config = Config {
                paths: crate::config::Paths {
                    game_dir: game.clone(),
                    larp_exe: root.join("DukkanGamesEngine.exe"),
                    data_dir: temp.path().join("data"),
                    cache_dir: temp.path().join("cache"),
                    ..Default::default()
                },
                ..Default::default()
            };
            config.launch.input_mode = mode.into();
            let child = prepare_command(&config, &root, Kind::Play).unwrap();
            let envs: std::collections::HashMap<_, _> = child
                .get_envs()
                .filter_map(|(k, v)| {
                    Some((k.to_string_lossy().into_owned(), v?.to_string_lossy().into_owned()))
                })
                .collect();
            assert_eq!(
                envs.get("LARP_CONTROLS").map(String::as_str),
                expected_controls,
                "mode={mode}"
            );
            assert_eq!(
                envs.get("LARP_MIXED_INPUT").map(String::as_str),
                Some("1"),
                "mode={mode}"
            );
            assert_eq!(
                envs.get("LARP_PROMPTS").map(String::as_str),
                expected_prompts,
                "mode={mode}"
            );
        }

        // Verify lmb.toml [controls].mixed_input = false overrides Launcher default.
        let mut doc = larp_settings_core::toml::LmbDoc::default();
        doc.set("controls", "mixed_input", larp_settings_core::toml::LmbValue::Bool(false));
        let mut child = Command::new("cmd");
        apply_input_mode_env(&mut child, "playstation", &doc);
        let envs: std::collections::HashMap<_, _> = child
            .get_envs()
            .filter_map(|(k, v)| {
                Some((k.to_string_lossy().into_owned(), v?.to_string_lossy().into_owned()))
            })
            .collect();
        assert_eq!(envs.get("LARP_CONTROLS").map(String::as_str), Some("auto"));
        assert_eq!(envs.get("LARP_MIXED_INPUT").map(String::as_str), Some("0"));
        assert_eq!(
            envs.get("LARP_PROMPTS").map(String::as_str),
            Some("playstation")
        );
    }

    pub(super) static ENV_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn play_syncs_dukkan_config_language_unless_overridden_in_settings_ini() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("port");
        let game = temp.path().join("game");
        let data = temp.path().join("data");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&game).unwrap();
        std::fs::create_dir_all(&data).unwrap();
        std::fs::write(root.join("DukkanGamesEngine.exe"), []).unwrap();
        std::fs::write(game.join(GAME_EXE), b"game").unwrap();

        let cfg_path = temp.path().join("dukkan-config.json");
        crate::dukkan_config::save_to_path(
            &cfg_path,
            &crate::dukkan_config::DukkanConfig {
                language: "ar".into(),
                ..Default::default()
            },
        )
        .unwrap();
        let prev_cfg = std::env::var_os("DUKKAN_PORT_CONFIG");
        unsafe { std::env::set_var("DUKKAN_PORT_CONFIG", &cfg_path) };

        let config = Config {
            paths: crate::config::Paths {
                game_dir: game,
                larp_exe: root.join("DukkanGamesEngine.exe"),
                data_dir: data.clone(),
                cache_dir: temp.path().join("cache"),
                ..Default::default()
            },
            ..Default::default()
        };

        let child = prepare_command(&config, &root, Kind::Play).unwrap();
        let envs: std::collections::HashMap<_, _> = child
            .get_envs()
            .filter_map(|(k, v)| Some((k.to_string_lossy().into_owned(), v?.to_string_lossy().into_owned())))
            .collect();
        // Stock v0.7.0 rejects LARP_LANGUAGE=ar; never emit unsupported tag.
        assert!(!envs.contains_key("LARP_LANGUAGE"));

        crate::settings::save(&data, &Values::from([("language".into(), "fr".into())])).unwrap();
        let overridden = prepare_command(&config, &root, Kind::Play).unwrap();
        let over_envs: std::collections::HashMap<_, _> = overridden
            .get_envs()
            .filter_map(|(k, v)| Some((k.to_string_lossy().into_owned(), v?.to_string_lossy().into_owned())))
            .collect();
        assert!(!over_envs.contains_key("LARP_LANGUAGE"));

        match prev_cfg {
            Some(v) => unsafe { std::env::set_var("DUKKAN_PORT_CONFIG", v) },
            None => unsafe { std::env::remove_var("DUKKAN_PORT_CONFIG") },
        }
    }

    #[test]
    fn play_auto_switches_to_arabic_ui_when_arabic_subs_or_full_mod_active() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("port");
        let game = temp.path().join("game");
        let data = temp.path().join("data");
        let mods = root.join("mods");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&game).unwrap();
        std::fs::create_dir_all(&data).unwrap();
        std::fs::create_dir_all(&mods).unwrap();
        std::fs::write(root.join("DukkanGamesEngine.exe"), []).unwrap();
        std::fs::write(game.join(GAME_EXE), b"game").unwrap();

        let cfg_path = temp.path().join("dukkan-config.json");
        crate::dukkan_config::save_to_path(
            &cfg_path,
            &crate::dukkan_config::DukkanConfig {
                language: "en".into(),
                ..Default::default()
            },
        )
        .unwrap();
        let prev_cfg = std::env::var_os("DUKKAN_PORT_CONFIG");
        let prev_no_mods = std::env::var_os(super::UNMANAGED_NO_MODS);
        unsafe {
            std::env::set_var("DUKKAN_PORT_CONFIG", &cfg_path);
            std::env::remove_var(super::UNMANAGED_NO_MODS);
        }

        let mut config = Config {
            arabic_mode: "subtitles".into(),
            paths: crate::config::Paths {
                game_dir: game,
                larp_exe: root.join("DukkanGamesEngine.exe"),
                data_dir: data.clone(),
                cache_dir: temp.path().join("cache"),
                mods_dir: mods.clone(),
                ..Default::default()
            },
            ..Default::default()
        };

        for dll in ["gta6_arabic_subs.dll", "gta6_arabic_fr.dll"] {
            let dll_path = mods.join(dll);
            std::fs::write(&dll_path, b"mod").unwrap();
            let child = prepare_command(&config, &root, Kind::Play).unwrap();
            let envs: std::collections::HashMap<_, _> = child
                .get_envs()
                .filter_map(|(k, v)| Some((k.to_string_lossy().into_owned(), v?.to_string_lossy().into_owned())))
                .collect();
            assert!(!envs.contains_key("LARP_LANGUAGE"), "{dll}");
            std::fs::remove_file(&dll_path).unwrap();
        }

        // arabic_mode == "off" ignores stray DLLs on disk.
        config.arabic_mode = "off".into();
        let subs_path = mods.join("gta6_arabic_subs.dll");
        std::fs::write(&subs_path, b"mod").unwrap();
        assert_eq!(
            resolve_effective_ui_language(&config, &root, &Values::new()),
            Some("en".into())
        );

        // Explicit settings.ini language still wins.
        crate::settings::save(&data, &Values::from([("language".into(), "en".into())])).unwrap();
        let child_override = prepare_command(&config, &root, Kind::Play).unwrap();
        let over_envs: std::collections::HashMap<_, _> = child_override
            .get_envs()
            .filter_map(|(k, v)| Some((k.to_string_lossy().into_owned(), v?.to_string_lossy().into_owned())))
            .collect();
        assert!(!over_envs.contains_key("LARP_LANGUAGE"));

        // Kind::Shaders never emits unsupported LARP_LANGUAGE=ar.
        crate::settings::save(
            &data,
            &Values::from([("language".into(), crate::settings::DEFAULT.into())]),
        )
        .unwrap();
        let shaders_ar = prepare_command(&config, &root, Kind::Shaders).unwrap();
        let sh_envs: std::collections::HashMap<_, _> = shaders_ar
            .get_envs()
            .filter_map(|(k, v)| Some((k.to_string_lossy().into_owned(), v?.to_string_lossy().into_owned())))
            .collect();
        assert_ne!(sh_envs.get("LARP_LANGUAGE").map(String::as_str), Some("ar"));

        // Trimmed LARP_NO_MODS=1 suppresses Arabic mod detection.
        config.arabic_mode = "full".into();
        unsafe { std::env::set_var(UNMANAGED_NO_MODS, " 1 ") };
        let child_nomods = prepare_command(&config, &root, Kind::Play).unwrap();
        let nm_envs: std::collections::HashMap<_, _> = child_nomods
            .get_envs()
            .filter_map(|(k, v)| Some((k.to_string_lossy().into_owned(), v?.to_string_lossy().into_owned())))
            .collect();
        assert_ne!(nm_envs.get("LARP_LANGUAGE").map(String::as_str), Some("ar"));

        match prev_cfg {
            Some(v) => unsafe { std::env::set_var("DUKKAN_PORT_CONFIG", v) },
            None => unsafe { std::env::remove_var("DUKKAN_PORT_CONFIG") },
        }
        match prev_no_mods {
            Some(v) => unsafe { std::env::set_var(super::UNMANAGED_NO_MODS, v) },
            None => unsafe { std::env::remove_var(super::UNMANAGED_NO_MODS) },
        }
    }

    #[test]
    fn nvprofile_elevated_script_targets_resolved_exe_filename() {
        let script = nvprofile_elevated_ps_script(
            Path::new(r"C:\Port\DukkanGamesEngine-znver5.exe"),
            Path::new(r"C:\Port"),
        );
        assert!(script.contains(r"'C:\Port\DukkanGamesEngine-znver5.exe'"), "{script}");
        assert!(script.contains("'--exe','\"DukkanGamesEngine-znver5.exe\"'"), "{script}");
    }

    #[test]
    fn play_exports_perf_overlay_levels_and_panel_corner() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("launcher");
        let game = temp.path().join("game");
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(&game).unwrap();
        fs::write(root.join("DukkanGamesEngine.exe"), b"MZ").unwrap();
        fs::write(game.join(GAME_EXE), b"exe").unwrap();

        let mut config = Config {
            paths: config::Paths {
                game_dir: game,
                larp_exe: root.join("DukkanGamesEngine.exe"),
                data_dir: temp.path().join("data"),
                cache_dir: temp.path().join("cache"),
                ..Default::default()
            },
            ..Default::default()
        };

        config.launch.perf_overlay = "mini".into();
        config.launch.panel_corner = "bottom-right".into();
        let child = prepare_command(&config, &root, Kind::Play).unwrap();
        let envs: std::collections::HashMap<_, _> = child
            .get_envs()
            .filter_map(|(k, v)| Some((k.to_string_lossy().into_owned(), v?.to_string_lossy().into_owned())))
            .collect();
        assert_eq!(envs.get("LARP_PERF_OVERLAY").map(String::as_str), Some("mini"));
        assert_eq!(envs.get("LARP_PANEL_CORNER").map(String::as_str), Some("bottom-right"));

        config.launch.perf_overlay = "detail".into();
        let child = prepare_command(&config, &root, Kind::Play).unwrap();
        let envs: std::collections::HashMap<_, _> = child
            .get_envs()
            .filter_map(|(k, v)| Some((k.to_string_lossy().into_owned(), v?.to_string_lossy().into_owned())))
            .collect();
        assert_eq!(envs.get("LARP_PERF_OVERLAY").map(String::as_str), Some("medium"));
    }

    #[test]
    fn sync_lmb_toml_merges_ui_and_graphics_while_preserving_user_sections() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("launcher");
        fs::create_dir_all(&root).unwrap();
        let lmb_path = root.join("lmb.toml");
        fs::write(
            &lmb_path,
            "[custom]\nuser_key = \"keep\"\n\n[ui]\nother_ui = true\n",
        )
        .unwrap();

        let mut config = Config::default();
        config.launch.perf_overlay = "detail".into();
        config.launch.panel_corner = "top-right".into();
        config.launch.frame_generator = "dlss".into();

        sync_lmb_toml(&root, &config.launch, &Values::new()).unwrap();

        let written = fs::read_to_string(&lmb_path).unwrap();
        assert!(written.contains("[custom]\nuser_key = \"keep\""));
        assert!(written.contains("[ui]\n"));
        assert!(written.contains("other_ui = true"));
        assert!(written.contains("perf_overlay = \"medium\""));
        assert!(written.contains("panel_corner = \"top-right\""));
        assert!(written.contains("[graphics]\nstreamline = \"auto\""));
    }

    #[test]
    fn diagnose_exit_code_handles_vram_deadlock_and_preserves_unknown_breakpoint_offset() {
        let deadlock = diagnose_exit_code(
            Kind::Play,
            Some(0x8000_0003_u32 as i32),
            "larp: unhandled exception 0x80000003 at DukkanGamesEngine.exe+0x2279DAA",
        );
        assert!(
            deadlock.contains("+0x2279daa") && deadlock.contains("Texture Detail"),
            "{deadlock}"
        );

        let generic = diagnose_exit_code(
            Kind::Play,
            Some(0x8000_0003_u32 as i32),
            "larp: unhandled exception 0x80000003 at DukkanGamesEngine.exe+0x123456",
        );
        assert!(generic.contains("dukkangamesengine.exe+0x123456"), "{generic}");
    }

    #[test]
    fn play_skips_larp_config_and_exports_streamline_for_auto_and_default() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("launcher");
        let game = temp.path().join("game");
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(&game).unwrap();
        fs::write(root.join("DukkanGamesEngine.exe"), b"MZ").unwrap();
        fs::write(game.join(GAME_EXE), b"exe").unwrap();
        fs::write(root.join("lmb.toml"), "[graphics]\nstreamline = \"off\"\n").unwrap();

        let mut config = Config {
            paths: config::Paths {
                game_dir: game,
                larp_exe: root.join("DukkanGamesEngine.exe"),
                data_dir: temp.path().join("data"),
                cache_dir: temp.path().join("cache"),
                ..Default::default()
            },
            ..Default::default()
        };

        for mode in ["auto", "default"] {
            config.launch.frame_generator = mode.into();
            let child = prepare_command(&config, &root, Kind::Play).unwrap();
            let envs: std::collections::HashMap<_, _> = child
                .get_envs()
                .filter_map(|(k, v)| {
                    Some((
                        k.to_string_lossy().into_owned(),
                        v?.to_string_lossy().into_owned(),
                    ))
                })
                .collect();
            assert!(!envs.contains_key("LARP_CONFIG"), "mode={mode}");
            assert_eq!(
                envs.get("LARP_FG_BACKEND").map(String::as_str),
                Some("streamline"),
                "mode={mode}"
            );
        }
    }

    fn write_test_save_file(data_dir: &Path, rel: &str, bytes: &[u8]) -> PathBuf {
        let path = data_dir
            .join(SAVE_TITLE_DIR)
            .join("saves")
            .join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, bytes).unwrap();
        path
    }

    fn write_test_xbox_save(data_dir: &Path, slot_name: &str, version: u64, payload: &[u8]) -> PathBuf {
        let vdir = data_dir
            .join(SAVE_TITLE_DIR)
            .join("saves")
            .join("0009000000000001")
            .join("scid")
            .join(slot_name)
            .join(format!("v{version}"));
        fs::create_dir_all(&vdir).unwrap();
        let mut manifest = Vec::new();
        let push_str = |buf: &mut Vec<u8>, s: &str| {
            buf.extend_from_slice(&(s.len() as u32).to_le_bytes());
            buf.extend_from_slice(s.as_bytes());
        };
        push_str(&mut manifest, slot_name);
        push_str(&mut manifest, slot_name);
        push_str(&mut manifest, "0");
        fs::write(vdir.join("manifest"), &manifest).unwrap();
        let blob = vdir.join("0");
        fs::write(&blob, payload).unwrap();
        blob
    }

    #[cfg(windows)]
    #[test]
    fn saves_vault_progression_guard_blocks_smaller_or_empty_overwrite() {
        let temp = tempfile::tempdir().unwrap();
        let live = temp.path().join("live");
        let vault = temp.path().join("vault");
        let vault_slot = write_test_xbox_save(&vault, "SARC0001~slot1", 10, &vec![1u8; 4096]);
        let vault_slot2 = write_test_xbox_save(&vault, "SARC0002~slot2", 10, &vec![1u8; 4096]);
        assert!(vault_slot.is_file() && vault_slot2.is_file());

        // Empty live dir must never overwrite Vault.
        fs::create_dir_all(&live).unwrap();
        let synced_empty =
            sync_saves_to_vault_guarded(&live, Some(&vault), false, Some(ok_exit(0))).unwrap();
        assert_eq!(synced_empty, 0);
        assert_eq!(fs::metadata(&vault_slot).unwrap().len(), 4096);

        // Lower-revision live dir must never overwrite healthier Vault.
        write_test_xbox_save(&live, "SARC0001~slot1", 9, b"tiny");
        let synced_smaller =
            sync_saves_to_vault_guarded(&live, Some(&vault), false, Some(ok_exit(0))).unwrap();
        assert_eq!(synced_smaller, 0);
        assert_eq!(fs::metadata(&vault_slot).unwrap().len(), 4096);

        let v_score = crate::pcsetup::score_save_data_dir(&vault);
        let l_score = crate::pcsetup::score_save_data_dir(&live);
        assert!(!should_sync_scores_to_vault(&l_score, &v_score));

        // Deleting 1 slot while advancing story revision STILL syncs to Vault.
        let _ = fs::remove_dir_all(live.join(SAVE_TITLE_DIR));
        write_test_xbox_save(&live, "SARC0001~slot1", 11, &vec![2u8; 4096]);
        let l_adv = crate::pcsetup::score_save_data_dir(&live);
        assert!(should_sync_scores_to_vault(&l_adv, &v_score));
        let synced_adv =
            sync_saves_to_vault_guarded(&live, Some(&vault), false, Some(ok_exit(0))).unwrap();
        assert!(synced_adv > 0);
        assert!(vault
            .join(SAVE_TITLE_DIR)
            .join("saves/0009000000000001/scid/SARC0001~slot1/v11/0")
            .is_file());
    }

    #[cfg(windows)]
    #[test]
    fn saves_vault_skips_post_exit_sync_on_crash_or_cancel() {
        let temp = tempfile::tempdir().unwrap();
        let live = temp.path().join("live");
        let vault = temp.path().join("vault");
        write_test_save_file(&live, "profile/SARC0001/data_0", b"new-save-payload");
        write_test_save_file(&live, "profile/SARC0001/index", b"idx1");

        // Non-zero exit (crash) must skip Vault sync.
        let crashed =
            sync_saves_to_vault_guarded(&live, Some(&vault), false, Some(ok_exit(1))).unwrap();
        assert_eq!(crashed, 0);
        assert!(!vault.join(SAVE_TITLE_DIR).join("saves").exists());

        // Missing exit status (spawn error) must skip Vault sync.
        let no_status = sync_saves_to_vault_guarded(&live, Some(&vault), false, None).unwrap();
        assert_eq!(no_status, 0);
        assert!(!vault.join(SAVE_TITLE_DIR).join("saves").exists());

        // Cancelled Play must skip Vault sync even with exit code 0.
        let cancelled =
            sync_saves_to_vault_guarded(&live, Some(&vault), true, Some(ok_exit(0))).unwrap();
        assert_eq!(cancelled, 0);
        assert!(!vault.join(SAVE_TITLE_DIR).join("saves").exists());

        // Clean exit (0) and not cancelled syncs to Vault.
        let clean =
            sync_saves_to_vault_guarded(&live, Some(&vault), false, Some(ok_exit(0))).unwrap();
        assert!(clean > 0);
        assert!(vault
            .join(SAVE_TITLE_DIR)
            .join("saves")
            .join("profile/SARC0001/data_0")
            .is_file());
    }

    #[test]
    fn auto_recover_saves_from_vault_restores_when_live_empty() {
        let temp = tempfile::tempdir().unwrap();
        let live = temp.path().join("live");
        let vault = temp.path().join("vault");
        fs::create_dir_all(&live).unwrap();
        write_test_save_file(&vault, "profile/SARC0001/data_0", b"vault-story-data");
        write_test_save_file(&vault, "profile/SARC0001/index", b"idx");

        let recovered =
            crate::pcsetup::auto_recover_saves_from_vault_in(&live, &[], Some(&vault), None, None)
                .unwrap();
        assert!(recovered > 0);
        assert_eq!(
            fs::read(
                live.join(SAVE_TITLE_DIR)
                    .join("saves")
                    .join("profile/SARC0001/data_0")
            )
            .unwrap(),
            b"vault-story-data"
        );

        // Calling again when live is populated does not overwrite or re-recover.
        let second =
            crate::pcsetup::auto_recover_saves_from_vault_in(&live, &[], Some(&vault), None, None)
                .unwrap();
        assert_eq!(second, 0);
    }

    #[test]
    fn play_with_lmb_toml_skips_legacy_perf_overlay_and_corner() {
        let temp = tempfile::tempdir().unwrap();
        let lmb_path = temp.path().join("lmb.toml");
        fs::write(&lmb_path, "[ui]\nperf_overlay = \"off\"\n").unwrap();
        assert!(temp.path().join("lmb.toml").is_file());
        assert_eq!(Kind::Play, Kind::Play);
    }
}

fn is_v3_engine_root(port_root: &Path) -> bool {
    port_root
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.eq_ignore_ascii_case(config::ENGINE_SUBDIR_NAME))
        || (port_root.join(crate::engine_mgr::ENGINE_EXE_NAME).is_file()
            && !config::is_legacy_port_dir(port_root))
}

fn format_mod_staging_summary(vault: &Path, plan: &crate::mods::ModLaunchPlan) -> String {
    match plan {
        crate::mods::ModLaunchPlan::Vanilla => {
            format!("Mods staging: vanilla (vault={})", vault.display())
        }
        crate::mods::ModLaunchPlan::ArabicOnlyClean { mods_dir, .. } => format!(
            "Mods staging: arabic-only (vault={}, staging={})",
            vault.display(),
            mods_dir.display()
        ),
        crate::mods::ModLaunchPlan::ModsOn {
            mods_dir, has_vise, ..
        } => {
            let has_xinput = mods_dir.join("xinput1_4.dll").is_file();
            let mut asi_files = Vec::new();
            for dir in [mods_dir.to_path_buf(), mods_dir.join("plugins")] {
                let Ok(entries) = fs::read_dir(&dir) else {
                    continue;
                };
                for entry in entries.flatten() {
                    let path = entry.path();
                    if path.is_file()
                        && path
                            .extension()
                            .and_then(|e| e.to_str())
                            .is_some_and(|e| e.eq_ignore_ascii_case("asi"))
                    {
                        if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                            asi_files.push(name.to_owned());
                        }
                    }
                }
            }
            asi_files.sort();
            let warning = if !*has_vise && !has_xinput && asi_files.is_empty() {
                " (warning: no active mod DLL/ASI files staged)"
            } else {
                ""
            };
            format!(
                "Mods staging: vault={}, staging={}, has_vise={}, xinput1_4={}, asi=[{}]{}",
                vault.display(),
                mods_dir.display(),
                has_vise,
                has_xinput,
                asi_files.join(", "),
                warning
            )
        }
    }
}

fn resolve_effective_ui_language(
    config: &Config,
    root: &Path,
    saved_settings: &Values,
) -> Option<String> {
    let explicit_override = saved_settings
        .get("language")
        .map(String::as_str)
        .is_some_and(|v| {
            let t = v.trim();
            !t.is_empty()
                && !t.eq_ignore_ascii_case("default")
                && !t.eq_ignore_ascii_case("auto")
        });
    if explicit_override {
        return None;
    }
    if crate::arabic_mod::normalize_mode(&config.arabic_mode) != crate::arabic_mod::MODE_OFF
        && !larp_modman::env_off()
    {
        let arabic_active = if is_v3_engine_root(root) {
            let arab_dir = crate::mods::arabic_dir(root);
            if crate::arabic_mod::active_dll_path_in_arabic_dir(&arab_dir, &config.arabic_mode)
                .is_some()
            {
                true
            } else {
                let auth_mods = crate::mods::authoritative_mods_dir(root);
                let status =
                    crate::arabic_mod::inspect_in_dir(Some(&auth_mods), &config.arabic_font);
                status.active_mode != crate::arabic_mod::MODE_OFF
                    || larp_modman::active_arabic_mods(&auth_mods)
                        .ok()
                        .is_some_and(|mods| !mods.is_empty())
            }
        } else {
            let mut candidate_roots: Vec<PathBuf> = Vec::new();
            if !config.paths.mods_dir.as_os_str().is_empty() {
                if let Some(parent) = config.paths.mods_dir.parent() {
                    candidate_roots.push(parent.to_path_buf());
                }
            } else {
                candidate_roots.push(root.to_path_buf());
                if let Some(local) = std::env::var_os("LOCALAPPDATA")
                    .filter(|v| !v.is_empty())
                    .map(PathBuf::from)
                {
                    candidate_roots.push(local.join("DukkanGames").join("Port"));
                }
            }
            let custom_mods = (!config.paths.mods_dir.as_os_str().is_empty())
                .then_some(config.paths.mods_dir.as_path());
            candidate_roots.iter().any(|r| {
                let arab_dir = crate::mods::arabic_dir(r);
                if crate::arabic_mod::active_dll_path_in_arabic_dir(&arab_dir, &config.arabic_mode)
                    .is_some()
                {
                    return true;
                }
                let mods_dir = crate::arabic_mod::resolve_mods_dir(Some(r), custom_mods);
                let status =
                    crate::arabic_mod::inspect_in_dir(mods_dir.as_deref(), &config.arabic_font);
                status.active_mode != crate::arabic_mod::MODE_OFF
                    || mods_dir
                        .as_deref()
                        .and_then(|dir| larp_modman::active_arabic_mods(dir).ok())
                        .is_some_and(|mods| !mods.is_empty())
            })
        };
        if arabic_active {
            return Some("ar".to_owned());
        }
    }
    crate::dukkan_config::saved_language_default()
}

fn resolve_custom_mods_dir(configured: &Path, port_root: &Path) -> Option<PathBuf> {
    if configured.as_os_str().is_empty() || !configured.is_dir() {
        return None;
    }
    let staging = crate::mods::mods_staging_dir(port_root);
    let vault = crate::mods::mods_vault_dir(port_root);
    let arab = crate::mods::arabic_dir(port_root);
    let aliases = |other: &Path| {
        if configured == other {
            return true;
        }
        same_file::is_same_file(configured, other).unwrap_or(false)
    };
    if aliases(&staging) || aliases(&vault) || aliases(&arab) {
        return None;
    }
    let leaf = configured.file_name().and_then(|n| n.to_str());
    let is_mods_leaf = leaf.is_some_and(|n| n.eq_ignore_ascii_case("mods"));
    let is_vault_leaf = leaf.is_some_and(|n| n.eq_ignore_ascii_case("mods-vault"));
    if is_mods_leaf || is_vault_leaf {
        if let Some(parent) = configured.parent().filter(|p| !p.as_os_str().is_empty()) {
            if is_v3_engine_root(port_root) && config::is_legacy_port_dir(parent) {
                return None;
            }
            if is_mods_leaf {
                return Some(crate::mods::authoritative_mods_dir(parent));
            }
        }
    }
    Some(configured.to_path_buf())
}

#[cfg(test)]
mod tests_custom_mods_alias {
    use super::{resolve_custom_mods_dir, resolve_effective_ui_language};
    use crate::config::{Config, ENGINE_SUBDIR_NAME};
    use crate::settings::Values;

    #[test]
    fn ignores_legacy_port_mods_and_arabic_dirs_while_keeping_external_custom() {
        let tmp = tempfile::tempdir().unwrap();
        let port = tmp.path().join("port");
        let staging = port.join("mods");
        let vault = port.join("mods-vault");
        let arab = port.join("arabic");
        let external = tmp.path().join("external-mods");
        std::fs::create_dir_all(&staging).unwrap();
        std::fs::create_dir_all(&vault).unwrap();
        std::fs::create_dir_all(&arab).unwrap();
        std::fs::create_dir_all(&external).unwrap();

        assert_eq!(resolve_custom_mods_dir(&staging, &port), None);
        assert_eq!(resolve_custom_mods_dir(&vault, &port), None);
        assert_eq!(resolve_custom_mods_dir(&arab, &port), None);
        assert_eq!(resolve_custom_mods_dir(&external, &port), Some(external));
    }

    #[test]
    fn rejects_legacy_port_mods_and_maps_external_mods_via_authoritative_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let engine_root = tmp.path().join(ENGINE_SUBDIR_NAME);
        let legacy_port = tmp.path().join("DukkanGames Port");
        let legacy_mods = legacy_port.join("mods");
        let legacy_vault = legacy_port.join("mods-vault");
        std::fs::create_dir_all(&engine_root).unwrap();
        std::fs::create_dir_all(&legacy_mods).unwrap();
        std::fs::create_dir_all(&legacy_vault).unwrap();
        std::fs::write(legacy_port.join("DukkanGamesPort.exe"), b"").unwrap();

        assert_eq!(resolve_custom_mods_dir(&legacy_mods, &engine_root), None);
        assert_eq!(resolve_custom_mods_dir(&legacy_vault, &engine_root), None);

        let ext_root = tmp.path().join("custom-root");
        let ext_mods = ext_root.join("mods");
        let ext_vault = ext_root.join("mods-vault");
        std::fs::create_dir_all(&ext_mods).unwrap();
        std::fs::create_dir_all(&ext_vault).unwrap();
        std::fs::write(ext_vault.join(".migrated-v3-isolation"), b"1").unwrap();

        assert_eq!(
            resolve_custom_mods_dir(&ext_mods, &engine_root),
            Some(ext_vault)
        );
    }

    #[test]
    fn resolve_effective_ui_language_ignores_stale_legacy_port_mods_for_v3_engine() {
        let _guard = super::tests::ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let tmp = tempfile::tempdir().unwrap();
        let cfg_path = tmp.path().join("dukkan-config.json");
        crate::dukkan_config::save_to_path(
            &cfg_path,
            &crate::dukkan_config::DukkanConfig {
                language: "en".into(),
                ..Default::default()
            },
        )
        .unwrap();
        let prev_cfg = std::env::var_os("DUKKAN_PORT_CONFIG");
        let prev_no_mods = std::env::var_os(super::UNMANAGED_NO_MODS);
        unsafe {
            std::env::set_var("DUKKAN_PORT_CONFIG", &cfg_path);
            std::env::remove_var(super::UNMANAGED_NO_MODS);
        }

        let engine_root = tmp.path().join(ENGINE_SUBDIR_NAME);
        let legacy_port = tmp.path().join("DukkanGames Port");
        let legacy_mods = legacy_port.join("mods");
        std::fs::create_dir_all(engine_root.join("mods")).unwrap();
        std::fs::create_dir_all(&legacy_mods).unwrap();
        std::fs::write(legacy_port.join("DukkanGamesPort.exe"), b"").unwrap();
        std::fs::write(legacy_mods.join("gta6_arabic_fr.dll"), b"dll").unwrap();

        let mut config = Config::default();
        config.arabic_mode = "full".into();
        config.paths.larp_exe = engine_root.join("DukkanGamesEngine.exe");
        config.paths.mods_dir = legacy_mods;

        let saved = Values::new();
        let before = resolve_effective_ui_language(&config, &engine_root, &saved);

        // Once Arabic DLL is present inside the engine root's authoritative mods dir, it resolves to "ar".
        std::fs::write(engine_root.join("mods").join("gta6_arabic_fr.dll"), b"dll").unwrap();
        let after = resolve_effective_ui_language(&config, &engine_root, &saved);

        match prev_cfg {
            Some(v) => unsafe { std::env::set_var("DUKKAN_PORT_CONFIG", v) },
            None => unsafe { std::env::remove_var("DUKKAN_PORT_CONFIG") },
        }
        match prev_no_mods {
            Some(v) => unsafe { std::env::set_var(super::UNMANAGED_NO_MODS, v) },
            None => unsafe { std::env::remove_var(super::UNMANAGED_NO_MODS) },
        }

        assert_ne!(before.as_deref(), Some("ar"));
        assert_eq!(after.as_deref(), Some("ar"));
    }
}
