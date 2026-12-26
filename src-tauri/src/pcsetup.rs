//! PC Setup: checks of the PC that the usual crashes and slowdowns come from
//! (pagefile, NVIDIA shader heap profile, GPU choice, hardware scheduling,
//! driver, game files, remappers and overlays, RAM and disk), each with its
//! fix where one can be applied from here, and the import of saves from a
//! LarpCity install.
//!
//! The graphics preset by VRAM is decided here ([`recommended_preset`]) but
//! applied by the frontend, which owns the launcher config and settings.ini.

use std::{
    fs,
    path::{Path, PathBuf},
    time::SystemTime,
};

use anyhow::{Context, Result, bail};
use serde::Serialize;

use crate::{
    config::Config,
    process::{command, encode_ps_utf16le_base64},
};

include!(concat!(env!("OUT_DIR"), "/shipped_shaders.rs"));

pub(crate) const SHADOW_OD: &str = "nvidia-od/191ecaed66eea3b1.compute.dxil";

fn unlinked_metadata(path: &Path) -> Option<fs::Metadata> {
    let meta = fs::symlink_metadata(path).ok()?;
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            return None;
        }
    }
    (!meta.is_symlink()).then_some(meta)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Status {
    Ok,
    Warn,
    Bad,
    Info,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Check {
    pub id: &'static str,
    pub title: &'static str,
    pub status: Status,
    pub detail: String,
    /// Label of the button that fixes it, when it can be fixed from here.
    pub fix: Option<&'static str>,
    /// The fix asks for administrator rights (one UAC prompt).
    pub admin: bool,
    /// The fix takes effect after a restart of Windows.
    pub reboot: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_console: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_texture: Option<String>,
}

impl Check {
    fn new(id: &'static str, title: &'static str, status: Status, detail: impl Into<String>) -> Self {
        Self {
            id,
            title,
            status,
            detail: detail.into(),
            fix: None,
            admin: false,
            reboot: false,
            target_console: None,
            target_texture: None,
        }
    }
    fn fix(mut self, label: &'static str, admin: bool, reboot: bool) -> Self {
        if self.status != Status::Ok {
            self.fix = Some(label);
            self.admin = admin;
            self.reboot = reboot;
        }
        self
    }
    fn target_preset(mut self, console: &str, texture: &str) -> Self {
        self.target_console = Some(console.to_owned());
        self.target_texture = Some(texture.to_owned());
        self
    }
}

/// Hardware tier for automatic optimization across NVIDIA RTX generations.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum GpuTier {
    Rtx50,
    Rtx40,
    Rtx2030,
    Fallback,
}

/// Minimum DXGI VRAM (GiB) before recommending Series X (~11.7–11.9 GiB reports cleanly for 12 GB cards).
pub const SERIES_X_MIN_VRAM_GB: f64 = 11.5;

/// VRAM ceiling (GiB) identifying 6 GB-class GPUs that benefit from 2 levels down textures.
pub const LOW_VRAM_GB: f64 = 7.5;

/// VRAM threshold (GiB) above which the 12GB+ tier is recommended (excludes 12 GB cards reporting ~11.7–12.0 GiB).
pub const HIGH_VRAM_GB: f64 = 12.5;

/// Detects the recommended conservative 6-tier LMB v0.8.1 hardware preset ID.
/// Defaults 8–12 GB GPUs to `8-12gb-weak-cpu` unless the CPU is clearly high-end
/// (`>= 20` logical threads or Ryzen X3D), matching [`classify_cpu_tier`].
pub fn detect_recommended_tier(
    vram_gb: f64,
    logical_cores: usize,
    cpu_brand: &str,
) -> &'static str {
    if vram_gb > 0.0 && vram_gb < LOW_VRAM_GB {
        "6gb-weak-cpu"
    } else if vram_gb > HIGH_VRAM_GB {
        "12gb-plus"
    } else if classify_cpu_tier(logical_cores, cpu_brand) == CpuTier::High {
        "8-12gb-power-cpu"
    } else {
        "8-12gb-weak-cpu"
    }
}

/// CPU performance bracket for Dukkan Special CPU draw/simulation scaling.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum CpuTier {
    Low,
    Mid,
    High,
}

/// Classifies the host CPU into Low (`<= 8` threads), Mid (`9..=19` threads), or High (`>= 20` threads / Ryzen X3D).
pub fn classify_cpu_tier(logical_cores: usize, cpu_brand: &str) -> CpuTier {
    let lower = cpu_brand.to_ascii_lowercase();
    if logical_cores >= 20 || lower.contains("x3d") {
        CpuTier::High
    } else if logical_cores > 0 && logical_cores <= 8 {
        CpuTier::Low
    } else {
        CpuTier::Mid
    }
}

/// Complete recommended launch + graphics profile for detected hardware.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HardwareProfile {
    pub tier: GpuTier,
    pub cpu_tier: CpuTier,
    pub tier_id: &'static str,
    pub recommended_tier_id: &'static str,
    pub is_rtx: bool,
    pub supports_mfg_selector: bool,
    pub console: &'static str,
    pub resolution: &'static str,
    pub ultrawide: Option<bool>,
    pub texture: &'static str,
    pub upscaler: &'static str,
    pub upscaler_mode: &'static str,
    pub dlss_preset: &'static str,
    pub dlss_int8: &'static str,
    pub frame_generation: &'static str,
    pub frame_generator: &'static str,
    pub use_mfg_unlocker: bool,
    pub reflex: &'static str,
    pub draw_scale: &'static str,
    pub crowd_density: &'static str,
    pub traffic_density: &'static str,
    pub small_cull_threshold: &'static str,
    pub frame_rate: &'static str,
    pub motion_blur: &'static str,
    pub subrender_workers: u8,
    pub async_compute: bool,
    pub allow_tearing: bool,
    pub vsync: bool,
    pub rain_fix: bool,
    pub upscaler_sharpening: &'static str,
    pub hdr: &'static str,
    pub game_settings: std::collections::BTreeMap<&'static str, &'static str>,
}

/// Classifies GPU model names across consumer & workstation NVIDIA RTX families.
pub fn classify_gpu_tier(gpu: &str) -> GpuTier {
    let lower = gpu.to_ascii_lowercase();
    let is_50 = [
        "rtx 50",
        "rtx50",
        "blackwell",
        "rtx pro 6000",
        "rtx pro 5000",
        "rtx pro 4500",
        "rtx pro 4000",
        "rtx pro 2000",
    ]
    .iter()
    .any(|needle| lower.contains(needle));
    if is_50 {
        return GpuTier::Rtx50;
    }
    let is_40 = [
        "rtx 40",
        "rtx40",
        " ada",
        "l40",
        "rtx 6000 ada",
        "rtx 5000 ada",
        "rtx 4000 ada",
        "rtx 3500 ada",
        "rtx 2000 ada",
    ]
    .iter()
    .any(|needle| lower.contains(needle));
    if is_40 {
        return GpuTier::Rtx40;
    }
    if lower.contains("rtx") {
        return GpuTier::Rtx2030;
    }
    GpuTier::Fallback
}

/// Normalizes canonical and legacy `auto_tune_mode` preset identifiers
/// into the 6-tier LMB v0.8.1 matrix (or `"profile"`).
pub fn normalize_tune_mode(mode: &str) -> &'static str {
    match mode.trim().to_ascii_lowercase().as_str() {
        "6gb-weak-cpu" | "low-pc" | "low" | "low_pc" | "low-end" | "6gb" | "6gb-vram"
        | "6gb_vram" => "6gb-weak-cpu",
        "8-12gb-weak-cpu" => "8-12gb-weak-cpu",
        "8-12gb-power-cpu" | "series-s" | "xss" | "xbox-s" | "dukkan-enhanced" | "smooth"
        | "dukkan-special" | "dukkan_special" | "balanced" | "auto" | "optimized" => {
            "8-12gb-power-cpu"
        }
        "12gb-plus" | "series-x" | "xsx" | "xbox-x" => "12gb-plus",
        "ps5-pro" | "ps5pro" | "ps5_pro" | "highest-quality" | "quality" => "ps5-pro",
        "cinematics" | "cinematic" | "high-end" | "high_end" => "cinematics",
        "profile" => "profile",
        _ => "8-12gb-power-cpu",
    }
}

/// Builds DukkanGames Port defaults across the 6-tier LMB v0.8.1 matrix:
/// `6gb-weak-cpu`, `8-12gb-weak-cpu`, `8-12gb-power-cpu` (Xbox Series S),
/// `12gb-plus` (Xbox Series X), `ps5-pro` (Ultra High Quality), and
/// `cinematics` (Highest Quality, manual pick only).
pub fn recommend_hardware_profile(
    gpu: &str,
    vram_gb: f64,
    logical_cores: usize,
    cpu_brand: &str,
    mode: &str,
) -> HardwareProfile {
    use std::collections::BTreeMap;

    let tier = classify_gpu_tier(gpu);
    let cpu_tier = classify_cpu_tier(logical_cores, cpu_brand);
    let recommended_tier_id = detect_recommended_tier(vram_gb, logical_cores, cpu_brand);
    let is_rtx = matches!(tier, GpuTier::Rtx50 | GpuTier::Rtx40 | GpuTier::Rtx2030);
    let lower_gpu = gpu.to_ascii_lowercase();
    let is_amd = lower_gpu.contains("radeon") || lower_gpu.contains("amd");
    let is_intel = lower_gpu.contains("arc") || lower_gpu.contains("intel");
    let supports_mfg_selector = matches!(tier, GpuTier::Rtx40 | GpuTier::Rtx50) || is_intel;

    let upscaler = if is_rtx {
        "dlss"
    } else if is_intel {
        "xess"
    } else {
        "fsr"
    };
    let frame_generator = match tier {
        GpuTier::Rtx50 | GpuTier::Rtx40 => "dlss",
        GpuTier::Rtx2030 => "xess",
        GpuTier::Fallback if is_amd => "fsr",
        GpuTier::Fallback => "xess",
    };

    let raw_mode = mode.trim().to_ascii_lowercase();
    let tier_id = if raw_mode.is_empty() || raw_mode == "auto" || raw_mode == "dukkan-enhanced" {
        recommended_tier_id
    } else {
        let normalized = normalize_tune_mode(&raw_mode);
        if normalized == "profile" {
            recommended_tier_id
        } else {
            normalized
        }
    };

    let reflex = if is_rtx { "on" } else { "off" };
    let mut game_settings: BTreeMap<&'static str, &'static str> = BTreeMap::new();

    let (console, upscaler_mode, texture, frame_generation, small_cull_threshold) = match tier_id {
        "6gb-weak-cpu" => {
            game_settings.insert("upscaler", upscaler);
            game_settings.insert("upscaler_mode", "performance");
            game_settings.insert("frame_generator", frame_generator);
            game_settings.insert("frame_generation", "2x");
            game_settings.insert("texture_detail", "2 levels down");
            game_settings.insert("lod_scale", "0.5");
            game_settings.insert("grass_lod", "0.5");
            game_settings.insert("small_cull_threshold", "4");
            game_settings.insert("vehicle_hd_count", "1");
            game_settings.insert("bvh_quality", "low");
            game_settings.insert("async_compute_enabled", "off");
            ("series-s", "performance", "2 levels down", "2x", "4")
        }
        "8-12gb-weak-cpu" => {
            let tex = if vram_gb > 0.0 && vram_gb < SERIES_X_MIN_VRAM_GB {
                "1 level down"
            } else {
                "full"
            };
            let fg = if tier == GpuTier::Rtx50 { "3x" } else { "2x" };
            game_settings.insert("upscaler", upscaler);
            game_settings.insert("upscaler_mode", "balanced");
            game_settings.insert("frame_generator", frame_generator);
            game_settings.insert("frame_generation", fg);
            game_settings.insert("texture_detail", tex);
            game_settings.insert("lod_scale", "0.75");
            game_settings.insert("grass_lod", "0.75");
            game_settings.insert("small_cull_threshold", "4");
            game_settings.insert("vehicle_hd_count", "2");
            ("series-s", "balanced", tex, fg, "4")
        }
        "12gb-plus" => {
            let fg = if tier == GpuTier::Rtx50 { "3x" } else { "2x" };
            game_settings.insert("upscaler", upscaler);
            game_settings.insert("upscaler_mode", "quality");
            game_settings.insert("frame_generator", frame_generator);
            game_settings.insert("frame_generation", fg);
            game_settings.insert("texture_detail", "full");
            game_settings.insert("small_cull_threshold", "2");
            ("series-x", "quality", "full", fg, "2")
        }
        "ps5-pro" => {
            let fg = if matches!(tier, GpuTier::Rtx40 | GpuTier::Rtx50) {
                "3x"
            } else {
                "2x"
            };
            let tier_upscaler = if is_rtx { "dlss-rr" } else { upscaler };
            game_settings.insert("upscaler", tier_upscaler);
            game_settings.insert("upscaler_mode", "quality");
            game_settings.insert("frame_generator", frame_generator);
            game_settings.insert("frame_generation", fg);
            game_settings.insert("texture_detail", "full");
            if is_rtx {
                game_settings.insert("rr_raw", "on");
                game_settings.insert("rt_ultra", "crisp");
            }
            ("series-x", "quality", "full", fg, "default")
        }
        "cinematics" => {
            let fg = if matches!(tier, GpuTier::Rtx40 | GpuTier::Rtx50) {
                "4x"
            } else {
                "2x"
            };
            let tier_upscaler = if is_rtx { "dlss-rr" } else { upscaler };
            game_settings.insert("upscaler", tier_upscaler);
            game_settings.insert("upscaler_mode", "native");
            game_settings.insert("frame_generator", frame_generator);
            game_settings.insert("frame_generation", fg);
            game_settings.insert("texture_detail", "full");
            if is_rtx {
                game_settings.insert("rr_raw", "on");
                game_settings.insert("rt_ultra", "crisp");
            }
            ("series-x", "native", "full", fg, "default")
        }
        _ => {
            // "8-12gb-power-cpu"
            let tex = if vram_gb > 0.0 && vram_gb < SERIES_X_MIN_VRAM_GB {
                "1 level down"
            } else {
                "full"
            };
            let fg = if tier == GpuTier::Rtx50 { "3x" } else { "2x" };
            game_settings.insert("upscaler", upscaler);
            game_settings.insert("upscaler_mode", "balanced");
            game_settings.insert("frame_generator", frame_generator);
            game_settings.insert("frame_generation", fg);
            game_settings.insert("texture_detail", tex);
            game_settings.insert("small_cull_threshold", "4");
            ("series-s", "balanced", tex, fg, "4")
        }
    };

    let frame_rate = if tier_id == "6gb-weak-cpu" {
        if logical_cores >= 8 { "40" } else { "30" }
    } else {
        "0"
    };
    let async_compute = tier_id != "6gb-weak-cpu";

    HardwareProfile {
        tier,
        cpu_tier,
        tier_id,
        recommended_tier_id,
        is_rtx,
        supports_mfg_selector,
        console,
        resolution: "1920x1080",
        ultrawide: None,
        texture,
        upscaler,
        upscaler_mode,
        dlss_preset: "default",
        dlss_int8: "off",
        frame_generation,
        frame_generator,
        use_mfg_unlocker: false,
        reflex,
        draw_scale: "default",
        crowd_density: "default",
        traffic_density: "default",
        small_cull_threshold,
        frame_rate,
        motion_blur: "default",
        subrender_workers: 0,
        async_compute,
        allow_tearing: true,
        vsync: false,
        rain_fix: true,
        upscaler_sharpening: "default",
        hdr: "off",
        game_settings,
    }
}

/// Recommended console profile and texture detail for a card with
/// `vram_gb` GiB: Series S with `2 levels down` below `LOW_VRAM_GB`, Series S
/// with `default` below 11.5 GiB, and Series X from 11.5 GiB upward.
pub fn recommended_preset(vram_gb: f64) -> Option<(&'static str, &'static str)> {
    if vram_gb <= 0.0 {
        None
    } else if vram_gb < LOW_VRAM_GB {
        Some(("series-s", "2 levels down"))
    } else if vram_gb < SERIES_X_MIN_VRAM_GB {
        Some(("series-s", "default"))
    } else {
        Some(("series-x", "default"))
    }
}

// ---------------------------------------------------------------------------
// Small Windows readers, through the tools every Windows has (reg, tasklist).
// ---------------------------------------------------------------------------

fn run(program: &str, args: &[&str]) -> Option<String> {
    let out = command(program).args(args).output().ok()?;
    Some(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// The data of value `name` under `key` as `reg query` prints it.
fn reg_value(key: &str, name: &str) -> Option<String> {
    let text = run("reg.exe", &["query", key, "/v", name])?;
    parse_reg_value(&text, name)
}

fn parse_reg_value(text: &str, name: &str) -> Option<String> {
    text.lines().find_map(|line| {
        let line = line.trim();
        let rest = if line.len() >= name.len()
            && line.is_char_boundary(name.len())
            && line[..name.len()].eq_ignore_ascii_case(name)
        {
            &line[name.len()..]
        } else {
            return None;
        };
        if !rest.chars().next().is_some_and(char::is_whitespace) {
            return None;
        }
        let rest = rest.trim_start();
        let (_kind, data) = rest.split_once(char::is_whitespace)?;
        Some(data.trim().to_owned())
    })
}

fn dword(data: &str) -> Option<u32> {
    let trimmed = data.trim();
    let hex = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
        .unwrap_or(trimmed);
    u32::from_str_radix(hex, 16).ok()
}

/// Lower-case image names of the running processes.
fn processes() -> Vec<String> {
    run("tasklist.exe", &["/FO", "CSV", "/NH"])
        .unwrap_or_default()
        .lines()
        .filter_map(|l| l.trim().strip_prefix('"')?.split('"').next().map(str::to_ascii_lowercase))
        .collect()
}

fn ps_single_quote(text: &str) -> String {
    format!(
        "'{}'",
        text.replace('\'', "''")
            .replace(['\u{2018}', '\u{2019}', '\u{201A}', '\u{201B}'], "''")
    )
}

pub(crate) fn elevated_wrapper_ps_script(encoded_inner: &str) -> String {
    format!(
        "$ErrorActionPreference = 'Stop'; try {{ $p = Start-Process -FilePath \"$env:SystemRoot\\System32\\WindowsPowerShell\\v1.0\\powershell.exe\" -Verb RunAs -WindowStyle Hidden -Wait -PassThru -ArgumentList @('-NoProfile','-NonInteractive','-EncodedCommand','{encoded_inner}'); if ($null -eq $p) {{ exit 1 }}; exit $p.ExitCode }} catch {{ exit 1 }}"
    )
}

/// Runs `script` in an elevated PowerShell (one UAC prompt) and waits for it.
fn elevated_powershell(script: &str) -> Result<()> {
    let inner = format!("$ErrorActionPreference = 'Stop'; {script}");
    let encoded_inner = encode_ps_utf16le_base64(&inner);
    let outer = elevated_wrapper_ps_script(&encoded_inner);
    let encoded_outer = encode_ps_utf16le_base64(&outer);
    let status = command("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-WindowStyle", "Hidden", "-EncodedCommand", &encoded_outer])
        .status()
        .context("Starting PowerShell")?;
    if !status.success() {
        bail!("The change was not made (administrator approval canceled or failed).");
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Hardware facts
// ---------------------------------------------------------------------------

#[derive(Debug, Default)]
struct Facts {
    gpu: String,
    vendor: u32,
    vram_gb: f64,
    /// NVIDIA's driver version (e.g. 572.16), from the user-mode driver version.
    nvidia_driver: Option<(u32, u32)>,
    /// Hardware (non-software) adapters.
    adapters: usize,
    ram_gb: f64,
    #[allow(dead_code)]
    cpu_tier: CpuTier,
}

#[cfg(windows)]
fn facts() -> Facts {
    use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let gpu_info = crate::hardware::detect_gpu_driver();
    let logical_cores = std::thread::available_parallelism().map_or(1, usize::from);
    let cpu_brand = crate::hardware::detect_cpu_brand().unwrap_or_default();
    let mut facts = Facts {
        gpu: gpu_info.gpu,
        vendor: gpu_info.vendor,
        vram_gb: gpu_info.vram_bytes as f64 / (1u64 << 30) as f64,
        nvidia_driver: gpu_info.nvidia_driver,
        adapters: gpu_info.adapters,
        ram_gb: 0.0,
        cpu_tier: classify_cpu_tier(logical_cores, &cpu_brand),
    };
    unsafe {
        let mut memory = MEMORYSTATUSEX {
            dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
            ..Default::default()
        };
        if GlobalMemoryStatusEx(&mut memory).is_ok() {
            facts.ram_gb = memory.ullTotalPhys as f64 / (1u64 << 30) as f64;
        }
    }
    facts
}

#[cfg(not(windows))]
fn facts() -> Facts {
    let logical_cores = std::thread::available_parallelism().map_or(1, usize::from);
    let cpu_brand = crate::hardware::detect_cpu_brand().unwrap_or_default();
    Facts {
        cpu_tier: classify_cpu_tier(logical_cores, &cpu_brand),
        ..Default::default()
    }
}

/// NVIDIA's version from the user-mode driver version `a.b.c.d` (e.g.
/// 32.0.15.7216 → 572.16): the last digit of `c` and the four of `d`.
#[cfg(test)]
fn nvidia_version(umd: u64) -> (u32, u32) {
    crate::hardware::nvidia_version(umd)
}

/// The oldest NVIDIA driver the Setup tab is happy with.
const MIN_NVIDIA_DRIVER: (u32, u32) = (572, 16);

// ---------------------------------------------------------------------------
// Checks
// ---------------------------------------------------------------------------

const MEMORY_KEY: &str = r"HKLM\SYSTEM\CurrentControlSet\Control\Session Manager\Memory Management";
const GRAPHICS_KEY: &str = r"HKLM\SYSTEM\CurrentControlSet\Control\GraphicsDrivers";
const GPU_PREFS_KEY: &str = r"HKCU\Software\Microsoft\DirectX\UserGpuPreferences";

/// How the pagefile is set, from the `PagingFiles` value.
#[derive(Debug, PartialEq)]
enum Pagefile {
    None,
    /// System managed (on some drive, or on all of them).
    Managed,
    /// Fixed sizes: the largest maximum in MB.
    Custom(u64),
}

fn parse_pagefile(data: &str) -> Pagefile {
    let entries: Vec<&str> = data.split("\\0").map(str::trim).filter(|e| !e.is_empty()).collect();
    if entries.is_empty() {
        return Pagefile::None;
    }
    let mut largest = 0;
    for entry in entries {
        let parts: Vec<&str> = entry.split_whitespace().collect();
        let sizes: Vec<u64> = parts.iter().skip(1).filter_map(|p| p.parse().ok()).collect();
        if entry.starts_with('?') || sizes.is_empty() || sizes.iter().all(|&s| s == 0) {
            return Pagefile::Managed;
        }
        largest = largest.max(*sizes.last().unwrap_or(&0));
    }
    Pagefile::Custom(largest)
}

fn extract_drive(entry: &str) -> Option<String> {
    let trimmed = entry.trim().trim_start_matches(r"\??\");
    let bytes = trimmed.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        Some(format!("{}:", (bytes[0] as char).to_ascii_uppercase()))
    } else {
        None
    }
}

/// Drives that have a system-managed pagefile according to `PagingFiles` (and
/// `ExistingPageFiles` when `PagingFiles` uses `?:\pagefile.sys`), falling back
/// to `sys_drive` when no explicit drive letter is present (#236).
fn managed_pagefile_drives(paging_files: &str, existing: Option<&str>, sys_drive: &str) -> Vec<String> {
    let mut drives = Vec::new();
    let mut saw_auto = false;
    for entry in paging_files.split("\\0").map(str::trim).filter(|e| !e.is_empty()) {
        let parts: Vec<&str> = entry.split_whitespace().collect();
        let sizes: Vec<u64> = parts.iter().skip(1).filter_map(|p| p.parse().ok()).collect();
        let is_managed = entry.starts_with('?') || sizes.is_empty() || sizes.iter().all(|&s| s == 0);
        if !is_managed {
            continue;
        }
        if entry.starts_with('?') {
            saw_auto = true;
        } else if let Some(d) = extract_drive(entry)
            && !drives.contains(&d)
        {
            drives.push(d);
        }
    }
    if saw_auto
        && let Some(existing) = existing
    {
        for entry in existing.split("\\0").map(str::trim).filter(|e| !e.is_empty()) {
            if let Some(d) = extract_drive(entry)
                && !drives.contains(&d)
            {
                drives.push(d);
            }
        }
    }
    if drives.is_empty() {
        drives.push(extract_drive(sys_drive).unwrap_or_else(|| "C:".to_owned()));
    }
    drives
}

fn check_pagefile(facts: &Facts) -> Check {
    let title = "Windows pagefile";
    let raw = reg_value(MEMORY_KEY, "PagingFiles");
    let state = raw.as_deref().map(parse_pagefile);
    let ram_mb = (facts.ram_gb.max(0.0) * 1024.0) as u64;
    let min_commit_mb: u64 = 36 * 1024;
    let wanted_mb = min_commit_mb.saturating_sub(ram_mb).max(16 * 1024);
    let sys_drive = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into());
    match state {
        Some(Pagefile::Managed) => {
            let existing = reg_value(MEMORY_KEY, "ExistingPageFiles");
            let drives = managed_pagefile_drives(raw.as_deref().unwrap_or(""), existing.as_deref(), &sys_drive);
            let best = drives
                .iter()
                .filter_map(|d| free_gb(Path::new(&format!("{d}\\"))).map(|free| (d.as_str(), free)))
                .max_by(|a, b| a.1.total_cmp(&b.1));
            if let Some((drive, free)) = best
                && free < 20.0
            {
                Check::new(
                    "pagefile",
                    title,
                    Status::Warn,
                    format!(
                        "System managed, but only {free:.1} GB free on {drive} — Windows needs ~20 GB free to grow the pagefile or the game can crash with os error 1455."
                    ),
                )
            } else {
                Check::new("pagefile", title, Status::Ok, "System managed: Windows grows it when the game needs more memory.")
            }
        }
        Some(Pagefile::Custom(mb)) if mb >= wanted_mb => {
            Check::new("pagefile", title, Status::Ok, format!("Custom, up to {} GB.", mb / 1024))
        }
        Some(Pagefile::Custom(mb)) => Check::new(
            "pagefile",
            title,
            Status::Bad,
            format!(
                "Custom and small (up to {} GB; commit limit ~{} GB). The game and shader compiler can crash with os error 1455 / 0xC0000409 when commit runs out.",
                mb / 1024,
                (ram_mb + mb) / 1024
            ),
        )
        .fix("Set to System Managed", true, true),
        Some(Pagefile::None) => Check::new("pagefile", title, Status::Bad, "Turned off. The game needs one: crashes with os error 1455 are likely.")
            .fix("Set to System Managed", true, true),
        None => Check::new("pagefile", title, Status::Info, "Could not be read."),
    }
}

fn check_gpu(facts: &Facts) -> Check {
    let title = "Graphics card";
    if facts.gpu.is_empty() {
        return Check::new("gpu", title, Status::Info, "Could not be read.");
    }
    let vram = format!("{} · {:.0} GB VRAM", facts.gpu, facts.vram_gb);
    match facts.vendor {
        0x10de => Check::new("gpu", title, Status::Ok, vram),
        0x1002 => Check::new(
            "gpu",
            title,
            Status::Info,
            format!("{vram} · AMD Radeon (Experimental)"),
        ),
        _ => Check::new("gpu", title, Status::Warn, vram),
    }
}

fn check_driver(facts: &Facts) -> Option<Check> {
    let (major, minor) = facts.nvidia_driver?;
    let title = "NVIDIA driver";
    let detail = format!("Version {major}.{minor:02}.");
    Some(if (major, minor) < MIN_NVIDIA_DRIVER {
        Check::new(
            "driver",
            title,
            Status::Warn,
            format!(
                "{detail} Older than {}.{:02}: update for DLSS 4 / Frame Generation and fewer driver resets.",
                MIN_NVIDIA_DRIVER.0, MIN_NVIDIA_DRIVER.1
            ),
        )
        .fix("Get the latest driver", false, false)
    } else if classify_gpu_tier(&facts.gpu) == GpuTier::Rtx2030 && major < 580 {
        Check::new(
            "driver",
            title,
            Status::Info,
            format!(
                "{detail} NVIDIA R580+ (580.00 or newer) is recommended for smoother INT8 DLSS on RTX 20/30."
            ),
        )
    } else {
        Check::new("driver", title, Status::Ok, detail)
    })
}

impl Default for CpuTier {
    fn default() -> Self {
        Self::Mid
    }
}

fn check_preset(facts: &Facts, console: &str, texture: &str, auto_tune_mode: &str) -> Option<Check> {
    if facts.vram_gb <= 0.0 {
        return None;
    }
    if auto_tune_mode.eq_ignore_ascii_case("custom") {
        return Some(Check::new(
            "preset",
            "Settings for your VRAM",
            Status::Ok,
            "Using custom settings.",
        ));
    }
    let is_low_vram = facts.vram_gb < LOW_VRAM_GB;
    let raw_mode = auto_tune_mode.trim().to_ascii_lowercase();
    let (want_console, want_texture) = match raw_mode.as_str() {
        "ultra_low_6gb" => ("series-s", "1 level down"),
        "low_spec_8gb" | "series_s" => {
            if is_low_vram {
                ("series-s", "2 levels down")
            } else {
                ("series-s", "default")
            }
        }
        "series_x" | "ps5_pro" | "high_end_pc" if !is_low_vram => {
            return Some(Check::new(
                "preset",
                "Settings for your VRAM",
                Status::Ok,
                format!("Using selected preset {raw_mode} on {:.0} GB VRAM.", facts.vram_gb),
            ));
        }
        _ => match normalize_tune_mode(auto_tune_mode) {
            "6gb-weak-cpu" => ("series-s", "2 levels down"),
            "8-12gb-weak-cpu" | "8-12gb-power-cpu" => {
                if is_low_vram {
                    ("series-s", "2 levels down")
                } else {
                    ("series-s", "default")
                }
            }
            "12gb-plus" | "highest-quality" if !is_low_vram => {
                return Some(Check::new(
                    "preset",
                    "Settings for your VRAM",
                    Status::Ok,
                    format!(
                        "Using selected preset {} on {:.0} GB VRAM.",
                        normalize_tune_mode(auto_tune_mode),
                        facts.vram_gb
                    ),
                ));
            }
            _ => recommended_preset(facts.vram_gb)?,
        },
    };
    let title = "Settings for your VRAM";
    let ok = console == want_console
        && (want_texture == "default"
            || texture == want_texture
            || (want_texture == "1 level down" && matches!(texture, "1 level down" | "2 levels down")));
    let console_label = if want_console == "series-x" {
        "Series X"
    } else {
        "Series S"
    };
    let wanted = match want_texture {
        "default" => console_label.to_owned(),
        "1 level down" => format!("{console_label} and Texture Detail −1 level"),
        "2 levels down" => format!("{console_label} and Texture Detail −2 levels"),
        other => format!("{console_label} and Texture Detail ({other})"),
    };
    Some(if ok {
        Check::new("preset", title, Status::Ok, format!("Matches the recommendation for {:.0} GB: {wanted}.", facts.vram_gb))
            .target_preset(want_console, want_texture)
    } else {
        Check::new("preset", title, Status::Warn, format!("Recommended for {:.0} GB: {wanted}.", facts.vram_gb))
            .fix("Apply recommended", false, false)
            .target_preset(want_console, want_texture)
    })
}

/// Parses `DukkanGamesEngine.exe nv-profile --exe DukkanGamesEngine.exe` output.
/// Returns `Some(Some(mb))` if configured, `Some(None)` if not set, or `None` if unreadable.
pub(crate) fn parse_nvprofile_heap_mb(stdout: &str) -> Option<Option<u32>> {
    let mut min_mb: Option<u32> = None;
    let mut saw_unset = false;
    for line in stdout.lines() {
        let lower = line.to_ascii_lowercase();
        if lower.contains("shader heap not set") {
            saw_unset = true;
            continue;
        }
        if let Some(idx) = lower.find("shader heap ") {
            let after = &lower[idx + "shader heap ".len()..];
            if let Some(mb_text) = after.split_whitespace().next()
                && let Ok(mb) = mb_text.parse::<u32>()
            {
                min_mb = Some(min_mb.map_or(mb, |prev| prev.min(mb)));
            }
        }
    }
    if saw_unset {
        Some(None)
    } else {
        min_mb.map(Some)
    }
}

pub(crate) fn query_nvprofile_heap_mb(exe: &Path, root: &Path) -> Option<Option<u32>> {
    let exe_name = exe
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|n| !n.is_empty())
        .unwrap_or("DukkanGamesEngine.exe");
    let out = command(exe)
        .current_dir(root)
        .args(["nv-profile", "--exe", exe_name])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    parse_nvprofile_heap_mb(&stdout)
}

fn check_nvprofile(facts: &Facts, exe: &Path, root: &Path) -> Option<Check> {
    if facts.vendor != 0x10de || !exe.is_file() {
        return None;
    }
    let title = "NVIDIA shader cache profile";
    Some(match query_nvprofile_heap_mb(exe, root) {
        Some(Some(mb)) if mb >= 2048 => Check::new(
            "nvprofile",
            title,
            Status::Ok,
            format!("The driver's shader heap is raised ({mb} MB) for DukkanGamesEngine.exe (fewer 0x887A0005 device resets)."),
        ),
        Some(Some(_)) | Some(None) => Check::new(
            "nvprofile",
            title,
            Status::Warn,
            "The driver's shader heap is below 2048 MB (default 512 MB): 8 GB cards can hit 0x887A0005 device resets.",
        )
        .fix("Apply NVIDIA profile", true, false),
        None => Check::new("nvprofile", title, Status::Info, "Could not be checked."),
    })
}

fn gpu_pref_value(exe: &Path) -> Option<String> {
    reg_value(GPU_PREFS_KEY, &exe.to_string_lossy())
}

fn check_gpu_preference(facts: &Facts, exe: &Path) -> Option<Check> {
    if facts.adapters < 2 || !exe.is_file() {
        return None;
    }
    let title = "GPU used by DukkanGamesEngine.exe";
    Some(if gpu_pref_value(exe).is_some_and(|v| v.contains("GpuPreference=2")) {
        Check::new("gpupref", title, Status::Ok, "Set to High performance.")
    } else {
        Check::new(
            "gpupref",
            title,
            Status::Warn,
            "This PC has more than one GPU. Windows may run the game on the integrated one (very slow, or 0xC0000409 crashes).",
        )
        .fix("Use High performance GPU", false, false)
    })
}

fn check_hags(facts: &Facts) -> Option<Check> {
    if facts.vendor != 0x10de {
        return None;
    }
    let title = "Hardware-accelerated GPU scheduling";
    let mode = reg_value(GRAPHICS_KEY, "HwSchMode").and_then(|d| dword(&d));
    Some(match mode {
        Some(2) => Check::new("hags", title, Status::Ok, "On (needed for DLSS Frame Generation)."),
        _ => Check::new("hags", title, Status::Warn, "Off: DLSS Frame Generation cannot run without it.").fix("Turn on", true, true),
    })
}

/// Files of the game dump whose absence the title asserts on.
const GAME_FILES: &[(&str, &str)] = &[
    ("appdata0.rpf", "appdata0.rpf next to game_scarlett_master.exe"),
    (r"data\ttdb\graphics\ttdb_graphics.ttpf", r"data\ttdb\graphics\ttdb_graphics.ttpf"),
];

fn check_game_files(game_dir: &Path) -> Check {
    let title = "Game files";
    if game_dir.as_os_str().is_empty() {
        return Check::new("gamefiles", title, Status::Info, "Choose the game folder in Settings → Game & Paths first.");
    }
    let missing: Vec<&str> = GAME_FILES.iter().filter(|(p, _)| !game_dir.join(p).is_file()).map(|(_, l)| *l).collect();
    if missing.is_empty() {
        Check::new("gamefiles", title, Status::Ok, "The files the game checks at start are there.")
    } else {
        Check::new("gamefiles", title, Status::Bad, format!("Missing: {}. Re-copy your game dump.", missing.join(", ")))
    }
}

/// Summary of files inside `shader-replace/` compared against DukkanGames Port's layout.
#[derive(Debug, Default)]
pub struct ShaderPackAudit {
    pub shipped_files: usize,
    pub dxil_files: usize,
    pub missing: std::collections::BTreeSet<&'static str>,
    pub foreign_files: Vec<PathBuf>,
    pub foreign_dxil: usize,
    pub has_victory_marker: bool,
    pub is_source_tree: bool,
}

/// Resolves the active `shader-replace` directory the same way `process.rs` does.
pub fn resolve_shader_replace_dir(config: &Config, root: &Path) -> Option<PathBuf> {
    if !config.paths.shader_replace.as_os_str().is_empty() {
        return config.paths.shader_replace.is_dir().then(|| config.paths.shader_replace.clone());
    }
    [
        Some(root.join("shader-replace")),
        config.paths.larp_exe.parent().map(|dir| dir.join("shader-replace")),
    ]
    .into_iter()
    .flatten()
    .find(|p| p.is_dir())
}

pub(crate) fn shader_extension(name: &str) -> Option<&str> {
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

pub(crate) fn release_shader_name(name: &str) -> bool {
    matches!(
        shader_extension(name),
        Some("dxil" | "views" | "interface" | "cbvs" | "srvs" | "tsrvs" | "tuavs")
    )
}

fn collect_shader_files_for_audit(base: &Path, dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(meta) = unlinked_metadata(&path) else {
            continue;
        };
        if meta.is_dir() {
            let folder = entry.file_name();
            let folder_str = folder.to_string_lossy();
            let allowed_subdir = matches!(
                folder_str.as_ref(),
                "nvidia-od" | "6_10" | "heap-2097152"
            );
            if depth < 2 && (allowed_subdir || path == base) {
                collect_shader_files_for_audit(base, &path, depth + 1, out);
            }
            continue;
        }
        if meta.is_file() {
            out.push(path);
        }
    }
}

/// Audits `dir` for `.dxil` shader pack files and foreign pack markers (e.g. `.shader-pack-version`).
pub fn audit_shader_replace(dir: &Path) -> ShaderPackAudit {
    let mut audit = ShaderPackAudit::default();
    let mut files = Vec::new();
    collect_shader_files_for_audit(dir, dir, 0, &mut files);
    if files.is_empty() && fs::read_dir(dir).is_err() {
        return audit;
    }
    // Dev checkouts pointing directly at `shaders/replace` contain `.hlsl` sources.
    if files.iter().any(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("hlsl"))) {
        audit.is_source_tree = true;
        audit.shipped_files = files.len();
        return audit;
    }
    audit.missing.extend(RELEASE_SHADERS.iter().copied());
    for path in files {
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let lower = name.to_ascii_lowercase();
        if lower == ".shader-pack-version" {
            audit.has_victory_marker = true;
            audit.foreign_files.push(path);
            continue;
        }
        if !SHIPPED_SHADERS.is_empty() {
            if SHIPPED_SHADERS.binary_search(&lower.as_str()).is_ok() {
                audit.shipped_files += 1;
                if lower.ends_with(".dxil") {
                    audit.dxil_files += 1;
                }
                audit.missing.remove(name);
            } else if release_shader_name(&lower) {
                if lower.ends_with(".dxil") {
                    audit.foreign_dxil += 1;
                }
                audit.foreign_files.push(path);
            }
        } else if release_shader_name(&lower) || lower.ends_with(".dxil") {
            audit.shipped_files += 1;
            if lower.ends_with(".dxil") {
                audit.dxil_files += 1;
            }
        }
    }
    audit.foreign_files.sort();
    audit
}

pub(crate) fn check_shader_replace(config: &Config, root: &Path) -> Check {
    let title = "Shader replacements";
    if config.launch.shader_replace_mode == "native" {
        return Check::new(
            "shaders",
            title,
            Status::Ok,
            "Native Dukkan Engine shaders active (LARP_SHADER_REPLACE=0; no shader replacement pack required).",
        );
    }
    let pack_required = config.launch.shader_replace_mode == "pack";
    let Some(dir) = resolve_shader_replace_dir(config, root) else {
        if pack_required {
            return Check::new(
                "shaders",
                title,
                Status::Bad,
                "Shader pack mode is selected, but no shader-replace folder was found next to DukkanGamesEngine.exe. Switch Shader Replacement Mode to Auto/Native or add a .dxil pack.",
            );
        }
        return Check::new(
            "shaders",
            title,
            Status::Ok,
            "Native Dukkan Engine shaders active (LARP_SHADER_REPLACE=0; no shader-replace pack present).",
        );
    };
    let audit = audit_shader_replace(&dir);
    if !audit.foreign_files.is_empty() {
        let n = audit.foreign_files.len();
        let detail = if audit.has_victory_marker {
            format!(
                "Found {n} foreign file(s) in shader-replace (Victory / ReVictory shader pack detected via .shader-pack-version). Foreign shader packs use a different layout and cause missing pipelines / a black 3D world."
            )
        } else if audit.foreign_dxil > 0 {
            format!(
                "Found {n} unrecognized file(s) in shader-replace ({} foreign .dxil). Mixing shader packs from other forks (Victory, LarpCity, etc.) causes missing pipelines and a black 3D world.",
                audit.foreign_dxil
            )
        } else {
            format!(
                "Found {n} unrecognized extra file(s) in shader-replace. Clean them so only valid DukkanGames Port shader files remain."
            )
        };
        let status = if audit.has_victory_marker || audit.foreign_dxil > 0 {
            Status::Bad
        } else {
            Status::Warn
        };
        return Check::new("shaders", title, status, detail).fix("Remove foreign shaders", false, false);
    }
    if audit.dxil_files > 0 || audit.is_source_tree {
        return Check::new(
            "shaders",
            title,
            Status::Ok,
            format!("Clean ({} DukkanGames Port shader file(s), no foreign shader packs).", audit.shipped_files),
        );
    }
    if pack_required {
        return Check::new(
            "shaders",
            title,
            Status::Bad,
            "Shader pack mode is selected, but shader-replace contains no .dxil files. Add compiled .dxil shaders or switch Shader Replacement Mode to Auto/Native.",
        );
    }
    Check::new(
        "shaders",
        title,
        Status::Ok,
        "Native Dukkan Engine shaders active (LARP_SHADER_REPLACE=0; shader-replace has no .dxil overrides).",
    )
}

/// Programs that remap controllers (and can swap or double buttons) and
/// overlays that hook the game's presentation.
const REMAPPERS: &[(&str, &str)] = &[
    ("ds4windows.exe", "DS4Windows"),
    ("dsx.exe", "DSX"),
    ("rewasd.exe", "reWASD"),
    ("rewasdengine.exe", "reWASD"),
    ("x360ce.exe", "x360ce"),
    ("joytokey.exe", "JoyToKey"),
    ("antimicrox.exe", "AntiMicroX"),
];
const OVERLAYS: &[(&str, &str)] = &[("rtss.exe", "RivaTuner Statistics Server"), ("msiafterburner.exe", "MSI Afterburner")];

fn running(list: &[(&str, &'static str)], procs: &[String]) -> Vec<&'static str> {
    let mut found: Vec<&'static str> = list.iter().filter(|(exe, _)| procs.iter().any(|p| p == exe)).map(|(_, n)| *n).collect();
    found.dedup();
    found
}

fn check_controllers(procs: &[String]) -> Check {
    let title = "Controller remappers";
    let found = running(REMAPPERS, procs);
    if found.is_empty() {
        Check::new(
            "remappers",
            title,
            Status::Ok,
            "None running. If buttons still feel swapped, turn off Steam Input for DukkanGames Port (when added to Steam) and the controller's own remap app (e.g. SCUF).",
        )
    } else {
        Check::new(
            "remappers",
            title,
            Status::Warn,
            format!(
                "{} running: it can swap triggers and bumpers or send each button twice. Close it while playing (DukkanGames Port reads Xbox, PlayStation and most pads directly).",
                found.join(", ")
            ),
        )
    }
}

fn check_overlays(procs: &[String]) -> Option<Check> {
    let found = running(OVERLAYS, procs);
    (!found.is_empty()).then(|| {
        Check::new(
            "overlays",
            "Overlays",
            Status::Warn,
            format!("{} running: its overlay can crash Frame Generation or cost frames. Close it if you have problems.", found.join(", ")),
        )
    })
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DriveSpaceRequirement {
    pub drive: String,
    pub required_bytes: u64,
    pub free_bytes: u64,
    pub shortage_bytes: u64,
    pub ok: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SpacePreflight {
    pub ok: bool,
    pub drives: Vec<DriveSpaceRequirement>,
}

#[cfg(windows)]
pub fn free_bytes(path: &Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetDiskFreeSpaceExW(
            lp_directory_name: *const u16,
            lp_free_bytes_available_to_caller: *mut u64,
            lp_total_number_of_bytes: *mut u64,
            lp_total_number_of_free_bytes: *mut u64,
        ) -> i32;
    }

    let probe = path
        .ancestors()
        .find(|p| p.exists())
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(path);
    if probe.as_os_str().is_empty() {
        return None;
    }
    let wide: Vec<u16> = probe.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut free_avail: u64 = 0;
    let ok = unsafe {
        GetDiskFreeSpaceExW(
            wide.as_ptr(),
            &mut free_avail,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    (ok != 0).then_some(free_avail)
}

#[cfg(not(windows))]
pub fn free_bytes(_path: &Path) -> Option<u64> {
    None
}

fn free_gb(path: &Path) -> Option<f64> {
    free_bytes(path).map(|b| b as f64 / (1u64 << 30) as f64)
}

pub fn drive_label(path: &Path) -> String {
    let resolved = if path.is_relative() {
        std::env::current_dir()
            .map(|cwd| cwd.join(path))
            .unwrap_or_else(|_| path.to_path_buf())
    } else {
        path.to_path_buf()
    };
    let canonical = fs::canonicalize(&resolved).unwrap_or(resolved);
    let raw = canonical.to_string_lossy();
    let trimmed = raw.strip_prefix(r"\\?\").unwrap_or(&raw);
    if let Some(rest) = trimmed.strip_prefix(r"UNC\") {
        let mut parts = rest.split('\\');
        if let (Some(server), Some(share)) = (parts.next(), parts.next()) {
            return format!(r"\\{server}\{share}").to_ascii_lowercase();
        }
    }
    if trimmed.len() >= 2 && trimmed.as_bytes()[1] == b':' {
        return format!("{}:", trimmed[..1].to_ascii_uppercase());
    }
    "/".to_owned()
}

pub fn dir_size_bytes_capped(dir: &Path, cap: u64) -> u64 {
    if !dir.is_dir() {
        return 0;
    }
    let mut total = 0u64;
    let mut stack = vec![dir.to_path_buf()];
    let mut seen_entries = 0usize;
    while let Some(cur) = stack.pop() {
        let Ok(rd) = fs::read_dir(&cur) else {
            continue;
        };
        for entry in rd.flatten() {
            seen_entries += 1;
            if seen_entries > 80_000 || total >= cap {
                return total.min(cap);
            }
            let path = entry.path();
            let Some(meta) = unlinked_metadata(&path) else {
                continue;
            };
            if meta.is_dir() {
                stack.push(path);
            } else if meta.is_file() {
                let name = entry.file_name();
                if !name.to_string_lossy().starts_with(".tmp-") {
                    total = total.saturating_add(meta.len());
                }
            }
        }
    }
    total.min(cap)
}

pub fn assess_space_requirements(entries: &[(&Path, u64)]) -> SpacePreflight {
    use std::collections::BTreeMap;

    let mut grouped: BTreeMap<String, (PathBuf, u64)> = BTreeMap::new();
    for (raw_path, bytes) in entries {
        if raw_path.as_os_str().is_empty() || *bytes == 0 {
            continue;
        }
        let label = drive_label(raw_path);
        grouped
            .entry(label)
            .and_modify(|(_, sum)| *sum = sum.saturating_add(*bytes))
            .or_insert_with(|| ((*raw_path).to_path_buf(), *bytes));
    }

    let mut drives = Vec::with_capacity(grouped.len());
    let mut all_ok = true;
    for (drive, (probe, required_bytes)) in grouped {
        let Some(free_bytes) = free_bytes(&probe) else {
            continue;
        };
        let ok = free_bytes >= required_bytes;
        if !ok {
            all_ok = false;
        }
        drives.push(DriveSpaceRequirement {
            drive,
            required_bytes,
            free_bytes,
            shortage_bytes: required_bytes.saturating_sub(free_bytes),
            ok,
        });
    }

    SpacePreflight {
        ok: all_ok,
        drives,
    }
}

fn check_memory(facts: &Facts, cache_dir: &Path) -> Check {
    let title = "Memory and disk";
    let mut notes = Vec::new();
    let mut status = Status::Ok;
    if facts.ram_gb > 0.0 {
        if facts.ram_gb < 15.0 {
            status = Status::Warn;
            notes.push(format!("{:.0} GB RAM: 16 GB or more is needed; keep the pagefile System Managed and close other apps.", facts.ram_gb));
        } else {
            notes.push(format!("{:.0} GB RAM.", facts.ram_gb));
        }
    }
    if let Some(free) = (!cache_dir.as_os_str().is_empty()).then(|| free_gb(cache_dir)).flatten() {
        if free < 20.0 {
            status = Status::Warn;
            notes.push(format!("Only {free:.0} GB free on the shader cache drive: keep at least 20 GB free."));
        } else {
            notes.push(format!("{free:.0} GB free on the shader cache drive."));
        }
    }
    Check::new("memory", title, status, notes.join(" "))
}

fn check_lmb_memory_budget_with_hw(
    config: &Config,
    root: &Path,
    hw: &crate::hardware::Hardware,
    ram_mib: u64,
) -> Option<Check> {
    if !crate::lmb_settings::has_8gb_plus_vram(hw) || ram_mib <= 16_384 {
        return None;
    }
    let path = crate::lmb_settings::lmb_toml_path(root);
    if !path.is_file() {
        return None;
    }
    let mut doc = crate::lmb_settings::load_doc(root).ok()?;
    if !crate::lmb_settings::repair_stale_8gb_memory_in_doc_for_ram(
        &mut doc,
        hw,
        ram_mib,
        &config.hardware_tier,
        config.active_profile.as_deref(),
        &config.auto_tune_mode,
    ) {
        return None;
    }
    Some(
        Check::new(
            "lmb_memory",
            "Texture streaming & memory mode",
            Status::Warn,
            "lmb.toml is pinned to 6 GB memory limits (stream_budget = 2880, low_memory = on) on an 8 GB+ GPU with >16 GB RAM, which causes texture churn and stutters.",
        )
        .fix("Repair 8 GB memory settings", false, false),
    )
}

/// Every check, for the launcher's config and the settings it read.
pub fn run_checks(config: &Config, root: &Path, console: &str, texture: &str) -> Vec<Check> {
    let facts = facts();
    let procs = processes();
    let exe = &config.paths.larp_exe;
    let mut checks = vec![check_gpu(&facts)];
    checks.extend(check_driver(&facts));
    checks.extend(check_preset(&facts, console, texture, &config.auto_tune_mode));
    let hw = crate::hardware::detect();
    let ram_mib = crate::lmb_settings::total_ram_mib();
    checks.extend(check_lmb_memory_budget_with_hw(config, root, &hw, ram_mib));
    checks.push(check_pagefile(&facts));
    if let Some(reason) = crate::cpu::incompatibility(exe) {
        checks.push(Check::new("cpu", "CPU", Status::Bad, reason));
    } else {
        checks.extend(check_nvprofile(&facts, exe, root));
    }
    checks.extend(check_gpu_preference(&facts, exe));
    checks.extend(check_hags(&facts));
    checks.push(check_game_files(&config.paths.game_dir));
    checks.push(check_shader_replace(config, root));
    checks.push(check_controllers(&procs));
    checks.extend(check_overlays(&procs));
    checks.push(check_memory(
        &facts,
        &crate::config::resolve_v06_cache_dir(&config.paths.cache_dir),
    ));
    checks
}

fn validated_system_drive() -> Result<String> {
    let raw_drive = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into());
    let drive = raw_drive.trim();
    anyhow::ensure!(
        drive.len() == 2
            && drive.as_bytes()[0].is_ascii_alphabetic()
            && drive.as_bytes()[1] == b':',
        "Unexpected SystemDrive value"
    );
    Ok(drive.to_owned())
}

fn pagefile_ps_snippet(drive: &str) -> String {
    format!(
        "Set-ItemProperty -Path 'HKLM:\\SYSTEM\\CurrentControlSet\\Control\\Session Manager\\Memory Management' -Name PagingFiles -Type MultiString -Value @('{drive}\\pagefile.sys 0 0')"
    )
}

fn hags_ps_snippet() -> &'static str {
    // Use reg.exe add (never New-Item -Force on an existing registry key, which deletes and
    // recreates the entire GraphicsDrivers subtree and fails on protected/open subkeys).
    "& \"$env:SystemRoot\\System32\\reg.exe\" add \"HKLM\\SYSTEM\\CurrentControlSet\\Control\\GraphicsDrivers\" /v HwSchMode /t REG_DWORD /d 2 /f | Out-Null; if ($LASTEXITCODE -ne 0) { throw \"Failed to write HwSchMode (exit $LASTEXITCODE)\" }"
}

fn verify_hags_applied() -> Result<()> {
    if reg_value(GRAPHICS_KEY, "HwSchMode").and_then(|d| dword(&d)) == Some(2) {
        Ok(())
    } else {
        bail!("Hardware-accelerated GPU scheduling did not update.")
    }
}

fn verify_pagefile_applied() -> Result<()> {
    if reg_value(MEMORY_KEY, "PagingFiles")
        .as_deref()
        .map(parse_pagefile)
        == Some(Pagefile::Managed)
    {
        Ok(())
    } else {
        bail!("Windows pagefile setting did not update.")
    }
}

fn nvprofile_ps_snippet(exe: &Path, root: &Path) -> String {
    let exe_name = exe
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|n| !n.is_empty())
        .unwrap_or("DukkanGamesEngine.exe");
    format!(
        "$nv = Start-Process -FilePath {} -ArgumentList @('nv-profile','--heap-only','--mb','2048','--exe',{}) -WorkingDirectory {} -WindowStyle Hidden -Wait -PassThru; if ($null -eq $nv -or $nv.ExitCode -ne 0) {{ throw 'nv-profile failed' }}",
        ps_single_quote(&exe.to_string_lossy()),
        ps_single_quote(exe_name),
        ps_single_quote(&root.to_string_lossy()),
    )
}

fn verify_nvprofile_applied(exe: &Path, root: &Path) -> Result<()> {
    match query_nvprofile_heap_mb(exe, root) {
        Some(Some(mb)) if mb >= 2048 => Ok(()),
        Some(Some(mb)) => bail!("NVIDIA shader cache profile reported {mb} MB instead of 2048 MB. Approve the Administrator (UAC) prompt and retry."),
        Some(None) => bail!("NVIDIA shader cache profile could not be saved. Approve the Administrator (UAC) prompt and retry."),
        None => bail!("NVIDIA shader cache profile did not persist. Check that your NVIDIA driver is active and retry."),
    }
}

#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BatchFixFailure {
    pub id: String,
    pub error: String,
}

#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BatchFixReport {
    pub applied: Vec<String>,
    pub messages: std::collections::BTreeMap<String, String>,
    pub failed: Vec<BatchFixFailure>,
    pub reboot_needed: bool,
}

/// Applies multiple PC Setup fixes together, collapsing all requested administrator actions
/// (`pagefile`, `hags`, `nvprofile`) into a single UAC elevation prompt and verifying each result.
pub fn apply_batch(ids: &[String], config: &Config, root: &Path) -> BatchFixReport {
    let mut report = BatchFixReport::default();
    let mut seen = std::collections::BTreeSet::new();
    let unique: Vec<String> = ids
        .iter()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty() && seen.insert(s.clone()))
        .collect();

    let mut admin_steps: Vec<(String, String)> = Vec::new();
    for id in unique {
        match id.as_str() {
            "gpupref" | "shaders" | "lmb_memory" => match apply(&id, config, root) {
                Ok(msg) => {
                    report.messages.insert(id.clone(), msg);
                    report.applied.push(id);
                }
                Err(err) => report.failed.push(BatchFixFailure {
                    id,
                    error: format!("{err:#}"),
                }),
            },
            "pagefile" => match validated_system_drive() {
                Ok(drive) => admin_steps.push((id, pagefile_ps_snippet(&drive))),
                Err(err) => report.failed.push(BatchFixFailure {
                    id,
                    error: format!("{err:#}"),
                }),
            },
            "hags" => admin_steps.push((id, hags_ps_snippet().to_owned())),
            "nvprofile" => {
                let exe = &config.paths.larp_exe;
                if let Some(reason) = crate::cpu::incompatibility(exe) {
                    report.failed.push(BatchFixFailure { id, error: reason });
                } else {
                    admin_steps.push((id, nvprofile_ps_snippet(exe, root)));
                }
            }
            _ => report.failed.push(BatchFixFailure {
                id: id.clone(),
                error: format!("Nothing to apply for {id}"),
            }),
        }
    }

    if !admin_steps.is_empty() {
        if admin_steps.len() == 1 {
            let (id, _) = admin_steps.into_iter().next().unwrap();
            match apply(&id, config, root) {
                Ok(msg) => {
                    if id == "pagefile" || id == "hags" {
                        report.reboot_needed = true;
                    }
                    report.messages.insert(id.clone(), msg);
                    report.applied.push(id);
                }
                Err(err) => report.failed.push(BatchFixFailure {
                    id,
                    error: format!("{err:#}"),
                }),
            }
        } else {
            let combined = admin_steps
                .iter()
                .map(|(_, snippet)| format!("try {{ {snippet} }} catch {{ $script:hadError = 1 }}"))
                .collect::<Vec<_>>()
                .join("; ");
            let combined_script = format!("$script:hadError = 0; {combined}; exit $script:hadError");
            let exec_err = elevated_powershell(&combined_script).err();
            let exe = &config.paths.larp_exe;
            let mut admin_outcomes: Vec<(String, Result<(&'static str, bool)>)> = Vec::with_capacity(admin_steps.len());
            for (id, _) in admin_steps {
                let outcome = match id.as_str() {
                    "pagefile" => verify_pagefile_applied()
                        .map(|()| ("Pagefile set to System Managed. Restart Windows to apply it.", true)),
                    "hags" => verify_hags_applied()
                        .map(|()| ("Hardware-accelerated GPU scheduling turned on. Restart Windows to apply it.", true)),
                    "nvprofile" => verify_nvprofile_applied(exe, root)
                        .map(|()| ("NVIDIA shader cache profile applied.", false)),
                    _ => continue,
                };
                admin_outcomes.push((id, outcome));
            }
            let any_admin_applied = admin_outcomes.iter().any(|(_, res)| res.is_ok());
            for (id, outcome) in admin_outcomes {
                match outcome {
                    Ok((msg, reboot)) => {
                        if reboot {
                            report.reboot_needed = true;
                        }
                        report.messages.insert(id.clone(), msg.into());
                        report.applied.push(id);
                    }
                    Err(err) => {
                        let error_msg = if !any_admin_applied {
                            exec_err
                                .as_ref()
                                .map(|e| format!("{e:#}"))
                                .unwrap_or_else(|| format!("{err:#}"))
                        } else {
                            format!("{err:#}")
                        };
                        report.failed.push(BatchFixFailure { id, error: error_msg });
                    }
                }
            }
        }
    }

    report
}

/// Applies the system fix of check `id` (the preset is the frontend's).
pub fn apply(id: &str, config: &Config, root: &Path) -> Result<String> {
    let exe = &config.paths.larp_exe;
    match id {
        "pagefile" => {
            let drive = validated_system_drive()?;
            elevated_powershell(&pagefile_ps_snippet(&drive))?;
            verify_pagefile_applied()?;
            Ok("Pagefile set to System Managed. Restart Windows to apply it.".into())
        }
        "hags" => {
            elevated_powershell(hags_ps_snippet())?;
            verify_hags_applied()?;
            Ok("Hardware-accelerated GPU scheduling turned on. Restart Windows to apply it.".into())
        }
        "nvprofile" => {
            if let Some(reason) = crate::cpu::incompatibility(exe) {
                bail!(reason);
            }
            if !crate::process::run_nvprofile_elevated(exe, root) {
                bail!("The NVIDIA profile was not applied (administrator approval canceled or failed).")
            }
            verify_nvprofile_applied(exe, root)?;
            Ok("NVIDIA shader cache profile applied.".into())
        }
        "gpupref" => {
            let status = command("reg.exe")
                .args(["add", GPU_PREFS_KEY, "/v", &exe.to_string_lossy(), "/t", "REG_SZ", "/d", "GpuPreference=2;", "/f"])
                .status()?;
            if !status.success() {
                bail!("Windows refused the GPU preference.");
            }
            Ok("DukkanGamesEngine.exe now runs on the High performance GPU.".into())
        }
        "shaders" => {
            let dir = resolve_shader_replace_dir(config, root)
                .context("Could not find the shader-replace folder to clean.")?;
            let audit = audit_shader_replace(&dir);
            let mut removed = 0usize;
            for file in &audit.foreign_files {
                fs::remove_file(file)
                    .with_context(|| format!("Removing foreign shader file {}", file.display()))?;
                removed += 1;
            }
            if removed == 0 {
                Ok("shader-replace is already clean.".into())
            } else {
                Ok(format!(
                    "Removed {removed} foreign file(s) from shader-replace. Run Prepare Shaders once if needed."
                ))
            }
        }
        "lmb_memory" => {
            let hw = crate::hardware::detect();
            let repaired = crate::lmb_settings::repair_stale_8gb_memory_settings(
                root,
                &hw,
                &config.hardware_tier,
                config.active_profile.as_deref(),
                &config.auto_tune_mode,
                false,
            )?;
            if repaired {
                Ok("Upgraded lmb.toml for 8 GB+ VRAM & >16 GB RAM (stream_budget = 3600, low_memory = auto).".into())
            } else {
                Ok("lmb.toml memory settings are already valid for this tier.".into())
            }
        }
        other => bail!("Nothing to apply for {other}"),
    }
}

// ---------------------------------------------------------------------------
// Saves from LarpCity
// ---------------------------------------------------------------------------

const TITLE: &str = "7952987A";

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SaveSource {
    /// The `data` folder holding `7952987A\saves`.
    pub data_dir: PathBuf,
    pub label: String,
    /// Story save slots (`SARC*`).
    pub slots: usize,
    /// Newest save, seconds since 1970.
    pub newest: u64,
}

/// Returns true when `<data_dir>/7952987A/saves` contains at least one save file.
pub fn has_saved_game_data(data_dir: &Path) -> bool {
    if data_dir.as_os_str().is_empty() {
        return false;
    }
    let saves = data_dir.join(TITLE).join("saves");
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

fn unique_backup_dir(title: &Path, stamp: u128) -> PathBuf {
    let base = title.join(format!("saves-backup-{stamp}"));
    if !base.exists() {
        return base;
    }
    for n in 1u32..10_000 {
        let candidate = title.join(format!("saves-backup-{stamp}-{n}"));
        if !candidate.exists() {
            return candidate;
        }
    }
    title.join(format!("saves-backup-{stamp}-{}", std::process::id()))
}

pub fn parse_xbox_save_manifest(bytes: &[u8]) -> Option<Vec<String>> {
    let mut out = Vec::new();
    let mut rest = bytes;
    while !rest.is_empty() {
        let (len, tail) = rest.split_first_chunk::<4>()?;
        let len = u32::from_le_bytes(*len) as usize;
        out.push(String::from_utf8(tail.get(..len)?.to_vec()).ok()?);
        rest = &tail[len..];
    }
    (out.len() >= 2).then_some(out)
}

pub fn parse_version_dir_num(name: &str) -> Option<u64> {
    let digits = name.strip_prefix('v')?;
    if digits.is_empty() || digits.starts_with('0') || !digits.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SaveProgressionScore {
    pub valid_story_slots: usize,
    pub max_story_revision: u64,
    pub total_story_bytes: u64,
    pub max_any_revision: u64,
    pub total_files: usize,
    pub newest_valid_unix: u64,
}

impl SaveProgressionScore {
    fn rank_key(&self) -> (bool, u64, u64, usize, u64, u64, usize) {
        (
            self.valid_story_slots > 0,
            self.max_story_revision,
            self.newest_valid_unix,
            self.valid_story_slots,
            self.total_story_bytes,
            self.max_any_revision,
            self.total_files,
        )
    }
}

impl PartialOrd for SaveProgressionScore {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for SaveProgressionScore {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.rank_key().cmp(&other.rank_key())
    }
}

struct ValidContainerInfo {
    rev: u64,
    blob0_bytes: u64,
    total_bytes: u64,
    newest_unix: u64,
}

fn mtime_unix(meta: &fs::Metadata) -> u64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs())
}

fn inspect_container_dir(container_dir: &Path, is_story: bool) -> (Option<ValidContainerInfo>, usize, u64) {
    let Ok(entries) = fs::read_dir(container_dir) else {
        return (None, 0, 0);
    };
    let mut versions: Vec<(u64, PathBuf)> = Vec::new();
    let mut flat_files = 0usize;
    let mut flat_newest = 0u64;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if name_str.starts_with(".tmp-") || name_str.ends_with(".new") {
            continue;
        }
        let path = entry.path();
        let Some(meta) = unlinked_metadata(&path) else {
            continue;
        };
        if meta.is_dir() {
            if let Some(rev) = parse_version_dir_num(&name_str) {
                versions.push((rev, path));
            }
        } else if meta.is_file() {
            flat_files += 1;
            flat_newest = flat_newest.max(mtime_unix(&meta));
        }
    }

    versions.sort_unstable_by(|a, b| b.0.cmp(&a.0));
    for (rev, vdir) in versions {
        let manifest_path = vdir.join("manifest");
        let Some(manifest_meta) = unlinked_metadata(&manifest_path) else {
            continue;
        };
        if !manifest_meta.is_file() {
            continue;
        }
        let Ok(manifest_bytes) = fs::read(&manifest_path) else {
            continue;
        };
        let Some(names) = parse_xbox_save_manifest(&manifest_bytes) else {
            continue;
        };
        let blobs = &names[2..];
        let mut blob0_bytes = 0u64;
        let mut total_bytes = 0u64;
        let mut newest_unix = mtime_unix(&manifest_meta);
        let mut complete = true;
        for b in 0..blobs.len() {
            let blob_path = vdir.join(b.to_string());
            let Some(blob_meta) = unlinked_metadata(&blob_path) else {
                complete = false;
                break;
            };
            if !blob_meta.is_file() {
                complete = false;
                break;
            }
            let len = blob_meta.len();
            if b == 0 {
                blob0_bytes = len;
            }
            total_bytes = total_bytes.saturating_add(len);
            newest_unix = newest_unix.max(mtime_unix(&blob_meta));
        }
        if !complete {
            continue;
        }
        if is_story && (blobs.is_empty() || blob0_bytes == 0) {
            continue;
        }
        let file_count = blobs.len() + 1;
        return (
            Some(ValidContainerInfo {
                rev,
                blob0_bytes,
                total_bytes,
                newest_unix,
            }),
            flat_files + file_count,
            flat_newest.max(newest_unix),
        );
    }

    (None, flat_files, flat_newest)
}

fn score_saves_dir(saves: &Path) -> SaveProgressionScore {
    let mut score = SaveProgressionScore::default();
    if !saves.is_dir() {
        return score;
    }
    let Ok(profiles) = fs::read_dir(saves) else {
        return score;
    };
    for profile in profiles.flatten() {
        let p_name = profile.file_name();
        let p_str = p_name.to_string_lossy();
        if p_str.starts_with(".tmp-") || p_str.ends_with(".new") {
            continue;
        }
        let p_path = profile.path();
        let Some(p_meta) = unlinked_metadata(&p_path) else {
            continue;
        };
        if !p_meta.is_dir() {
            if p_meta.is_file() {
                score.total_files += 1;
            }
            continue;
        }
        let Ok(titles) = fs::read_dir(&p_path) else {
            continue;
        };
        for title in titles.flatten() {
            let t_name = title.file_name();
            let t_str = t_name.to_string_lossy();
            if t_str.starts_with(".tmp-") || t_str.ends_with(".new") {
                continue;
            }
            let t_path = title.path();
            let Some(t_meta) = unlinked_metadata(&t_path) else {
                continue;
            };
            if !t_meta.is_dir() {
                if t_meta.is_file() {
                    score.total_files += 1;
                }
                continue;
            }
            // Flat legacy layout: <xuid>/SARC*/* (no <scid> nesting)
            if t_str.starts_with("SARC") {
                let (valid, files, newest) = inspect_container_dir(&t_path, true);
                score.total_files += files;
                if let Some(info) = valid {
                    score.valid_story_slots += 1;
                    score.max_story_revision = score.max_story_revision.max(info.rev);
                    score.max_any_revision = score.max_any_revision.max(info.rev);
                    score.total_story_bytes = score.total_story_bytes.saturating_add(info.total_bytes);
                    score.newest_valid_unix = score.newest_valid_unix.max(info.newest_unix);
                } else if files > 0 {
                    score.newest_valid_unix = score.newest_valid_unix.max(newest);
                }
                continue;
            }
            let Ok(containers) = fs::read_dir(&t_path) else {
                continue;
            };
            for container in containers.flatten() {
                let c_name = container.file_name();
                let c_str = c_name.to_string_lossy();
                if c_str.starts_with(".tmp-") || c_str.ends_with(".new") {
                    continue;
                }
                let c_path = container.path();
                let Some(c_meta) = unlinked_metadata(&c_path) else {
                    continue;
                };
                if !c_meta.is_dir() {
                    if c_meta.is_file() {
                        score.total_files += 1;
                    }
                    continue;
                }
                let is_story = c_str.starts_with("SARC");
                let (valid, files, newest) = inspect_container_dir(&c_path, is_story);
                score.total_files += files;
                if let Some(info) = valid {
                    score.max_any_revision = score.max_any_revision.max(info.rev);
                    score.newest_valid_unix = score.newest_valid_unix.max(info.newest_unix);
                    if is_story {
                        score.valid_story_slots += 1;
                        score.max_story_revision = score.max_story_revision.max(info.rev);
                        score.total_story_bytes = score.total_story_bytes.saturating_add(info.total_bytes);
                    }
                } else if files > 0 && is_story {
                    score.newest_valid_unix = score.newest_valid_unix.max(newest);
                }
            }
        }
    }
    score
}

pub fn score_save_data_dir(data_dir: &Path) -> SaveProgressionScore {
    if data_dir.as_os_str().is_empty() {
        return SaveProgressionScore::default();
    }
    score_saves_dir(&data_dir.join(TITLE).join("saves"))
}

#[allow(dead_code)]
pub fn has_story_saves(data_dir: &Path) -> bool {
    score_save_data_dir(data_dir).valid_story_slots > 0
}

fn story_slots(saves: &Path) -> (usize, u64) {
    let score = score_saves_dir(saves);
    if score.valid_story_slots > 0 {
        return (score.valid_story_slots, score.newest_valid_unix);
    }
    // Fallback for legacy flat SARC* folders without versioned manifest+blobs
    let mut slots = 0;
    let mut newest = 0;
    let Ok(profiles) = fs::read_dir(saves) else { return (0, 0) };
    for profile in profiles.flatten() {
        let Ok(titles) = fs::read_dir(profile.path()) else { continue };
        for title in titles.flatten() {
            let Ok(items) = fs::read_dir(title.path()) else { continue };
            for item in items.flatten() {
                if item.file_name().to_string_lossy().starts_with("SARC") {
                    slots += 1;
                    let time = item
                        .metadata()
                        .ok()
                        .map_or(0, |m| mtime_unix(&m));
                    newest = newest.max(time);
                }
            }
        }
    }
    (slots, newest)
}

/// LarpCity's data folders: `%LOCALAPPDATA%\larp\data`, `%APPDATA%\com.dukkangames.port\data`,
/// `%LOCALAPPDATA%\DukkanGames\Port\data`, sibling folders under `<install_root>`, the folders
/// previous launchers keep beside `larp.exe` under `%LOCALAPPDATA%` (two levels), and `extra`.
/// DukkanGames Port's own `current` is left out.
pub fn find_saves(current: &Path, extra: Option<&Path>) -> Vec<SaveSource> {
    let app_data = std::env::var_os("APPDATA").map(PathBuf::from);
    let local = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
    find_saves_with_roots(current, extra, app_data.as_deref(), local.as_deref())
}

fn find_saves_with_roots(
    current: &Path,
    extra: Option<&Path>,
    app_data: Option<&Path>,
    local: Option<&Path>,
) -> Vec<SaveSource> {
    let mut candidates: Vec<(PathBuf, String)> = Vec::new();
    if let Some(app_data) = app_data {
        candidates.push((
            app_data.join("com.dukkangames.port").join("data"),
            "DukkanGames Port profile (Roaming)".into(),
        ));
    }
    if let Some(local) = local {
        candidates.push((
            local.join("DukkanGames").join("Port").join("data"),
            "DukkanGames Port profile (Local)".into(),
        ));
        candidates.push((
            local.join("com.dukkangames.port").join("data"),
            "DukkanGames Port profile".into(),
        ));
        candidates.push((local.join("larp").join("data"), "Legacy saves (AppData)".into()));
        for entry in fs::read_dir(local).into_iter().flatten().flatten() {
            let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
            if !(name.contains("larp") || name.contains("americas") || name.contains("gta") || name.contains("dukkan")) {
                continue;
            }
            candidates.push((entry.path().join("data"), entry.file_name().to_string_lossy().into_owned()));
            for sub in fs::read_dir(entry.path()).into_iter().flatten().flatten() {
                candidates.push((sub.path().join("data"), entry.file_name().to_string_lossy().into_owned()));
                for deeper in fs::read_dir(sub.path()).into_iter().flatten().flatten() {
                    candidates.push((deeper.path().join("data"), entry.file_name().to_string_lossy().into_owned()));
                }
            }
        }
    }
    if let Some(install_root) = current.parent() {
        candidates.push((install_root.join("data"), "Port install folder".into()));
        if let Some(gta_root) = install_root.parent() {
            candidates.push((gta_root.join("Game Files").join("data"), "Game Files folder".into()));
            for sibling in fs::read_dir(gta_root).into_iter().flatten().flatten() {
                let name = sibling.file_name().to_string_lossy().to_ascii_lowercase();
                if name.contains("port") || name.contains("dukkan") || name.contains("vodka") || name.contains("larp") || name.contains("game") {
                    candidates.push((
                        sibling.path().join("data"),
                        sibling.file_name().to_string_lossy().into_owned(),
                    ));
                }
            }
        }
    }
    if let Some(extra) = extra {
        let label = "Chosen folder".to_owned();
        candidates.push((extra.to_owned(), label.clone()));
        candidates.push((extra.join("data"), label));
    }
    let current = fs::canonicalize(current).unwrap_or_else(|_| current.to_owned());
    let mut found: Vec<SaveSource> = Vec::new();
    for (dir, label) in candidates {
        let saves = dir.join(TITLE).join("saves");
        if !saves.is_dir() {
            continue;
        }
        let canonical = fs::canonicalize(&dir).unwrap_or_else(|_| dir.clone());
        if canonical == current || found.iter().any(|f| fs::canonicalize(&f.data_dir).ok().as_ref() == Some(&canonical)) {
            continue;
        }
        let (slots, newest) = story_slots(&saves);
        if slots > 0 {
            found.push(SaveSource { data_dir: dir, label, slots, newest });
        }
    }
    found.sort_by(|a, b| {
        let sa = score_save_data_dir(&a.data_dir);
        let sb = score_save_data_dir(&b.data_dir);
        sb.cmp(&sa).then_with(|| b.newest.cmp(&a.newest))
    });
    found
}

fn copy_tree(from: &Path, to: &Path) -> Result<u64> {
    anyhow::ensure!(
        !crate::storage::has_reparse_component(from)
            && !crate::storage::has_reparse_component(to),
        "Refusing to copy saves through a symlink or junction"
    );
    fs::create_dir_all(to)?;
    let mut copied = 0;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let child = entry.path();
        let ft = entry.file_type()?;
        if ft.is_symlink() || crate::storage::has_reparse_component(&child) {
            continue;
        }
        let target = to.join(entry.file_name());
        if ft.is_dir() {
            copied += copy_tree(&child, &target)?;
        } else if ft.is_file() {
            fs::copy(&child, &target)?;
            copied += 1;
        }
    }
    Ok(copied)
}

/// Copies the saves of `source` (a `data` folder) into DukkanGames Port's `data_dir`,
/// after moving existing saves to `saves-backup-<time>` beside them safely via staging.
pub fn import_saves(source: &Path, data_dir: &Path) -> Result<String> {
    anyhow::ensure!(
        !crate::storage::has_reparse_component(source)
            && !crate::storage::has_reparse_component(data_dir),
        "Refusing to access save folder through a symlink or junction"
    );
    let canon_source = fs::canonicalize(source).unwrap_or_else(|_| source.to_owned());
    let canon_dest = fs::canonicalize(data_dir).unwrap_or_else(|_| data_dir.to_owned());
    anyhow::ensure!(
        canon_source != canon_dest,
        "Choose a different folder than DukkanGames Port's own data directory"
    );
    let from = source.join(TITLE).join("saves");
    if !from.is_dir() {
        bail!("No saves in {}", source.display());
    }
    let title = data_dir.join(TITLE);
    fs::create_dir_all(&title)?;
    let to = title.join("saves");
    let stamp = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    let staged = title.join(format!("saves-staging-{stamp}"));
    if staged.exists() {
        let _ = fs::remove_dir_all(&staged);
    }
    let copied = match copy_tree(&from, &staged) {
        Ok(n) => n,
        Err(err) => {
            let _ = fs::remove_dir_all(&staged);
            return Err(err).context("Copying the saves");
        }
    };
    let mut note = String::new();
    let mut backup_path: Option<PathBuf> = None;
    if to.exists() {
        let backup = unique_backup_dir(&title, stamp);
        if let Err(err) = fs::rename(&to, &backup) {
            let _ = fs::remove_dir_all(&staged);
            return Err(err).with_context(|| format!("Backing up {}", to.display()));
        }
        note = format!(" Your previous DukkanGames Port saves were kept in {}.", backup.display());
        backup_path = Some(backup);
    }
    if let Err(err) = fs::rename(&staged, &to) {
        let _ = fs::remove_dir_all(&staged);
        if let Some(backup) = backup_path {
            let _ = fs::rename(backup, &to);
        }
        return Err(err).context("Installing imported saves");
    }
    Ok(format!("Imported {copied} save files.{note}"))
}

fn collect_zip_save_entries(root: &Path, dir: &Path, out: &mut Vec<(String, PathBuf)>) -> Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if entry.file_type()?.is_dir() {
            collect_zip_save_entries(root, &path, out)?;
        } else if entry.file_type()?.is_file() {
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

fn write_saves_zip_file(saves_dir: &Path, dest_zip: &Path) -> Result<usize> {
    let mut files = Vec::new();
    collect_zip_save_entries(saves_dir, saves_dir, &mut files)?;
    if files.is_empty() {
        bail!("No saved game files were found to back up.");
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
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        for (arc_name, src_path) in &files {
            writer.start_file(arc_name, options)?;
            let mut src = fs::File::open(src_path)?;
            std::io::copy(&mut src, &mut writer)?;
        }
        writer.finish()?;
    }
    tmp.as_file().sync_all()?;
    tmp.persist(dest_zip)
        .map_err(|e| e.error)
        .with_context(|| format!("Saving backup archive to {}", dest_zip.display()))?;
    Ok(files.len())
}

fn retain_recent_auto_backups(dir: &Path, keep: usize) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut autos: Vec<(u128, String, PathBuf)> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            if !(name.starts_with("pre-update-") && name.ends_with(".zip")) {
                return None;
            }
            let meta = entry.metadata().ok()?;
            if !meta.is_file() {
                return None;
            }
            let modified = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_nanos());
            Some((modified, name, entry.path()))
        })
        .collect();
    if autos.len() <= keep {
        return;
    }
    autos.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
    for (_, _, old_path) in autos.into_iter().skip(keep) {
        let _ = fs::remove_file(old_path);
    }
}

pub(crate) fn default_pre_update_backup_mirror() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .map(|base| base.join("DukkanGames").join("Port").join("save-backups"))
}

pub fn persistent_appdata_data_dir() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .map(|base| base.join("DukkanGames").join("Port").join("data"))
}

pub fn default_saves_vault_dir() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .map(|base| base.join("DukkanGames").join("Port").join("SavesVault").join("latest"))
}

fn saves_vault_disabled() -> bool {
    std::env::var_os("LARP_DATA_DIR").is_some_and(|v| !v.is_empty())
        || std::env::var_os("LARP_DISABLE_SAVES_VAULT")
            .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
}

fn sync_saves_tree_newer(from: &Path, to: &Path) -> Result<usize> {
    fs::create_dir_all(to)?;
    let mut copied = 0usize;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if name_str.starts_with(".tmp-") {
            continue;
        }
        let src_path = entry.path();
        let Some(src_meta) = unlinked_metadata(&src_path) else {
            continue;
        };
        let target = to.join(&name);
        if src_meta.is_dir() {
            copied += sync_saves_tree_newer(&src_path, &target)?;
        } else if src_meta.is_file() {
            let needs_copy = match fs::metadata(&target) {
                Ok(dst_meta) if dst_meta.is_file() => {
                    match (src_meta.modified().ok(), dst_meta.modified().ok()) {
                        (Some(s), Some(d)) if s < d => false,
                        (Some(s), Some(d)) if s > d => true,
                        _ => dst_meta.len() != src_meta.len(),
                    }
                }
                _ => true,
            };
            if needs_copy {
                let mut staged = tempfile::NamedTempFile::new_in(to)?;
                let mut src = fs::File::open(&src_path)?;
                std::io::copy(&mut src, &mut staged)?;
                staged.as_file().sync_all()?;
                staged
                    .persist(&target)
                    .map_err(|e| e.error)
                    .with_context(|| format!("Syncing save file {}", target.display()))?;
                copied += 1;
            }
        }
    }
    Ok(copied)
}

fn should_skip_vault_container_overwrite(src_container: &Path, dst_container: &Path, is_story: bool) -> bool {
    let (Some(dst_info), _, _) = inspect_container_dir(dst_container, is_story) else {
        return false;
    };
    let (Some(src_info), _, _) = inspect_container_dir(src_container, is_story) else {
        return true;
    };
    if dst_info.rev > src_info.rev {
        return true;
    }
    if is_story && dst_info.rev == src_info.rev && dst_info.blob0_bytes > src_info.blob0_bytes {
        return true;
    }
    false
}

/// Mirrors `<active_data_dir>/7952987A/saves` safely (additive, progression-guarded & newer-only)
/// into `vault_root` so customer progress survives game deletions, reinstalls, or folder moves.
pub fn sync_saves_to_vault_with(active_data_dir: &Path, vault_root: Option<&Path>) -> Result<usize> {
    if active_data_dir.as_os_str().is_empty() || !has_saved_game_data(active_data_dir) {
        return Ok(0);
    }
    let Some(vault) = vault_root else {
        return Ok(0);
    };
    let canon_src = fs::canonicalize(active_data_dir).unwrap_or_else(|_| active_data_dir.to_path_buf());
    let canon_vault = fs::canonicalize(vault).unwrap_or_else(|_| vault.to_path_buf());
    if canon_src == canon_vault {
        return Ok(0);
    }
    let active_score = score_save_data_dir(active_data_dir);
    let vault_score = score_save_data_dir(vault);
    if vault_score.valid_story_slots > 0 && active_score.valid_story_slots == 0 {
        return Ok(0);
    }
    let src_saves = active_data_dir.join(TITLE).join("saves");
    let dst_saves = vault.join(TITLE).join("saves");
    fs::create_dir_all(&dst_saves)?;
    let mut copied = 0usize;
    for profile in fs::read_dir(&src_saves)? {
        let profile = profile?;
        let p_name = profile.file_name();
        let p_str = p_name.to_string_lossy();
        if p_str.starts_with(".tmp-") || p_str.ends_with(".new") {
            continue;
        }
        let p_src = profile.path();
        let Some(p_meta) = unlinked_metadata(&p_src) else {
            continue;
        };
        let p_dst = dst_saves.join(&p_name);
        if !p_meta.is_dir() {
            if p_meta.is_file() {
                copied += sync_saves_tree_newer(&src_saves, &dst_saves)?;
                break;
            }
            continue;
        }
        for title in fs::read_dir(&p_src)? {
            let title = title?;
            let t_name = title.file_name();
            let t_str = t_name.to_string_lossy();
            if t_str.starts_with(".tmp-") || t_str.ends_with(".new") {
                continue;
            }
            let t_src = title.path();
            let Some(t_meta) = unlinked_metadata(&t_src) else {
                continue;
            };
            let t_dst = p_dst.join(&t_name);
            if !t_meta.is_dir() {
                continue;
            }
            if t_str.starts_with("SARC") {
                if should_skip_vault_container_overwrite(&t_src, &t_dst, true) {
                    continue;
                }
                copied += sync_saves_tree_newer(&t_src, &t_dst)?;
                continue;
            }
            for container in fs::read_dir(&t_src)? {
                let container = container?;
                let c_name = container.file_name();
                let c_str = c_name.to_string_lossy();
                if c_str.starts_with(".tmp-") || c_str.ends_with(".new") {
                    continue;
                }
                let c_src = container.path();
                let Some(c_meta) = unlinked_metadata(&c_src) else {
                    continue;
                };
                if !c_meta.is_dir() {
                    continue;
                }
                let c_dst = t_dst.join(&c_name);
                let is_story = c_str.starts_with("SARC");
                if should_skip_vault_container_overwrite(&c_src, &c_dst, is_story) {
                    continue;
                }
                copied += sync_saves_tree_newer(&c_src, &c_dst)?;
            }
        }
    }
    Ok(copied)
}

pub fn sync_saves_to_vault(active_data_dir: &Path) -> Result<usize> {
    if saves_vault_disabled() {
        return Ok(0);
    }
    sync_saves_to_vault_with(active_data_dir, default_saves_vault_dir().as_deref())
}

pub fn discover_all_save_candidates_with_roots(
    active_data_dir: &Path,
    extra_sources: &[PathBuf],
    vault_root: Option<&Path>,
    app_data: Option<&Path>,
    local: Option<&Path>,
) -> Vec<PathBuf> {
    let active_canon = fs::canonicalize(active_data_dir).unwrap_or_else(|_| active_data_dir.to_path_buf());
    let mut raw: Vec<PathBuf> = Vec::new();
    if let Some(vault) = vault_root {
        raw.push(vault.to_path_buf());
    }
    if let Some(app_data) = app_data {
        raw.push(app_data.join("com.dukkangames.port").join("data"));
    }
    if let Some(local) = local {
        raw.push(local.join("DukkanGames").join("Port").join("data"));
        raw.push(local.join("com.dukkangames.port").join("data"));
        raw.push(local.join("larp").join("data"));
    }
    for src in find_saves_with_roots(active_data_dir, None, app_data, local) {
        raw.push(src.data_dir);
    }
    raw.extend(extra_sources.iter().cloned());

    let mut seen: Vec<PathBuf> = Vec::new();
    let mut out: Vec<PathBuf> = Vec::new();
    for cand in raw {
        if cand.as_os_str().is_empty() {
            continue;
        }
        let canon = fs::canonicalize(&cand).unwrap_or_else(|_| cand.clone());
        if canon == active_canon || seen.iter().any(|s| s == &canon) {
            continue;
        }
        seen.push(canon);
        out.push(cand);
    }
    out
}

/// Automatically recovers saves into `active_data_dir` from `vault_root` or any discovered
/// higher-progression save source. Never downgrades or loses existing active saves: any displaced
/// active `<data_dir>/7952987A/saves` directory is renamed to `saves-backup-<stamp>` first.
pub fn auto_recover_saves_from_vault_with(
    active_data_dir: &Path,
    extra_sources: &[PathBuf],
    vault_root: Option<&Path>,
) -> Result<usize> {
    let app_data = std::env::var_os("APPDATA").map(PathBuf::from);
    let local = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
    auto_recover_saves_from_vault_in(
        active_data_dir,
        extra_sources,
        vault_root,
        app_data.as_deref(),
        local.as_deref(),
    )
}

pub(crate) fn auto_recover_saves_from_vault_in(
    active_data_dir: &Path,
    extra_sources: &[PathBuf],
    vault_root: Option<&Path>,
    app_data: Option<&Path>,
    local: Option<&Path>,
) -> Result<usize> {
    if active_data_dir.as_os_str().is_empty() {
        return Ok(0);
    }
    let active_score = score_save_data_dir(active_data_dir);
    // Never silently replace valid live story saves; user can explicitly restore from Vault UI.
    if active_score.valid_story_slots > 0 {
        return Ok(0);
    }
    let active_has_data = has_saved_game_data(active_data_dir);
    let candidates = discover_all_save_candidates_with_roots(
        active_data_dir,
        extra_sources,
        vault_root,
        app_data,
        local,
    );

    let mut best: Option<(SaveProgressionScore, PathBuf)> = None;
    for cand in candidates {
        if !has_saved_game_data(&cand) {
            continue;
        }
        let cand_score = score_save_data_dir(&cand);
        if best.as_ref().is_none_or(|(best_score, _)| cand_score > *best_score) {
            best = Some((cand_score, cand));
        }
    }

    let Some((best_score, source_root)) = best else {
        return Ok(0);
    };
    let should_recover = if !active_has_data {
        best_score > active_score
    } else {
        active_score.valid_story_slots == 0 && best_score.valid_story_slots > 0
    };
    if !should_recover {
        return Ok(0);
    }

    let from = source_root.join(TITLE).join("saves");
    let title = active_data_dir.join(TITLE);
    fs::create_dir_all(&title)?;
    let to = title.join("saves");
    let stamp = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    let staged = title.join(format!("saves-recover-{stamp}"));
    if staged.exists() {
        let _ = fs::remove_dir_all(&staged);
    }
    let copied = match copy_tree(&from, &staged) {
        Ok(n) => n as usize,
        Err(err) => {
            let _ = fs::remove_dir_all(&staged);
            return Err(err).context("Recovering saves from Windows Save Vault");
        }
    };
    let mut backup_path: Option<PathBuf> = None;
    if to.exists() {
        let backup = unique_backup_dir(&title, stamp);
        if let Err(err) = fs::rename(&to, &backup) {
            let _ = fs::remove_dir_all(&staged);
            return Err(err).with_context(|| format!("Backing up {}", to.display()));
        }
        backup_path = Some(backup);
    }
    if let Err(err) = fs::rename(&staged, &to) {
        let _ = fs::remove_dir_all(&staged);
        if let Some(backup) = backup_path {
            let _ = fs::rename(backup, &to);
        }
        return Err(err).context("Activating recovered saves");
    }
    Ok(copied)
}

pub fn auto_recover_saves_from_vault(active_data_dir: &Path, extra_sources: &[PathBuf]) -> Result<usize> {
    if saves_vault_disabled() {
        return Ok(0);
    }
    let mut all_sources = Vec::with_capacity(extra_sources.len() + 1);
    if let Some(appdata) = persistent_appdata_data_dir() {
        all_sources.push(appdata);
    }
    all_sources.extend(extra_sources.iter().cloned());
    auto_recover_saves_from_vault_with(active_data_dir, &all_sources, default_saves_vault_dir().as_deref())
}

fn unique_auto_backup_zip_path(dir: &Path, version_tag: &str, stamp: u128) -> PathBuf {
    let clean_ver: String = version_tag
        .trim()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '-'
            }
        })
        .take(32)
        .collect();
    let ver = if clean_ver.is_empty() { "update" } else { clean_ver.as_str() };
    let first = dir.join(format!("pre-update-v{ver}-{stamp}.zip"));
    if !first.exists() {
        return first;
    }
    for n in 1u32..10_000 {
        let candidate = dir.join(format!("pre-update-v{ver}-{stamp}-{n}.zip"));
        if !candidate.exists() {
            return candidate;
        }
    }
    dir.join(format!("pre-update-v{ver}-{stamp}-{}.zip", std::process::id()))
}

pub fn backup_saves_before_update_with_mirror(
    version: &str,
    candidate_dirs: &[PathBuf],
    mirror_root: Option<&Path>,
) -> Result<Vec<PathBuf>> {
    let mut seen: Vec<PathBuf> = Vec::new();
    let mut created: Vec<PathBuf> = Vec::new();
    let stamp = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());

    for raw in candidate_dirs {
        if raw.as_os_str().is_empty() || !has_saved_game_data(raw) {
            continue;
        }
        let canon = fs::canonicalize(raw).unwrap_or_else(|_| raw.clone());
        if seen.iter().any(|existing| existing == &canon) {
            continue;
        }
        seen.push(canon);

        let saves_dir = raw.join(TITLE).join("saves");
        let local_backup_dir = raw.join(TITLE).join("save-backups");
        let local_zip = unique_auto_backup_zip_path(&local_backup_dir, version, stamp);
        let count = write_saves_zip_file(&saves_dir, &local_zip)?;
        if count == 0 {
            continue;
        }
        retain_recent_auto_backups(&local_backup_dir, 5);
        created.push(local_zip.clone());

        if let Some(mirror_dir) = mirror_root {
            let mirror_canon = fs::canonicalize(mirror_dir).ok();
            let local_canon = fs::canonicalize(&local_backup_dir).ok();
            if mirror_canon.is_none() || mirror_canon != local_canon {
                let mirror_zip = unique_auto_backup_zip_path(mirror_dir, version, stamp);
                fs::create_dir_all(mirror_dir)?;
                let tmp = tempfile::NamedTempFile::new_in(mirror_dir)?;
                let mut src = fs::File::open(&local_zip)?;
                let mut dst = tmp;
                std::io::copy(&mut src, &mut dst)?;
                dst.as_file().sync_all()?;
                dst.persist(&mirror_zip)
                    .map_err(|e| e.error)
                    .with_context(|| format!("Writing mirror save backup {}", mirror_zip.display()))?;
                retain_recent_auto_backups(mirror_dir, 5);
                created.push(mirror_zip);
            }
        }
    }
    Ok(created)
}

/// Snapshot any active saves in `candidate_dirs` before updating DukkanGames Port, writing a
/// verified archive beside the saves and a mirror copy in `%LOCALAPPDATA%\DukkanGames\Port\save-backups`.
pub fn backup_saves_before_update(version: &str, candidate_dirs: &[PathBuf]) -> Result<Vec<PathBuf>> {
    let mirror = default_pre_update_backup_mirror();
    backup_saves_before_update_with_mirror(version, candidate_dirs, mirror.as_deref())
}

/// Packages `<data_dir>/<TITLE>/saves` into a compressed `.zip` backup written atomically.
pub fn backup_saves_zip(data_dir: &Path, dest_zip: &Path) -> Result<String> {
    let saves_dir = data_dir.join(TITLE).join("saves");
    if !saves_dir.is_dir() {
        bail!("No saved game files were found to back up.");
    }
    let count = write_saves_zip_file(&saves_dir, dest_zip)?;
    Ok(format!(
        "Backed up {} save files to {}.",
        count,
        dest_zip.display()
    ))
}

/// Validates and restores a DukkanGames Port saves `.zip` archive into `<data_dir>/<TITLE>/saves`,
/// preserving existing saves as `saves-backup-<timestamp>`.
pub fn restore_saves_zip(src_zip: &Path, data_dir: &Path) -> Result<String> {
    use std::io::Read;

    const MAX_RESTORE_FILES: usize = 5000;
    const MAX_RESTORE_BYTES: u64 = 256 * 1024 * 1024;

    anyhow::ensure!(
        !crate::storage::has_reparse_component(src_zip)
            && !crate::storage::has_reparse_component(data_dir),
        "Refusing to restore saves through a symlink or junction"
    );

    let file = fs::File::open(src_zip)
        .with_context(|| format!("Opening backup archive {}", src_zip.display()))?;
    let mut archive = zip::ZipArchive::new(file)
        .with_context(|| format!("Reading ZIP archive {}", src_zip.display()))?;

    let title = data_dir.join(TITLE);
    fs::create_dir_all(&title)?;
    anyhow::ensure!(
        !crate::storage::has_reparse_component(&title),
        "Refusing to restore saves through a symlink or junction"
    );
    let stamp = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    let staged = title.join(format!("saves-staging-{stamp}"));
    if staged.exists() {
        let _ = fs::remove_dir_all(&staged);
    }
    fs::create_dir_all(&staged)?;

    let mut restored_files = 0usize;
    let mut total_written = 0u64;
    let extract_res = (|| -> Result<()> {
        for i in 0..archive.len() {
            let mut entry = archive.by_index(i)?;
            if entry.unix_mode().is_some_and(|m| (m & 0o170000) == 0o120000) {
                bail!("Save backup contains a symlink entry");
            }
            if entry.is_dir() {
                continue;
            }
            let Some(enclosed) = entry.enclosed_name().map(|p| p.to_path_buf()) else {
                bail!("Save backup contains an invalid path");
            };
            if enclosed.components().any(|c| {
                let name = c.as_os_str().to_string_lossy();
                if name.contains(':') || name.ends_with(' ') || name.ends_with('.') {
                    return true;
                }
                let stem = name.split('.').next().unwrap_or("").to_ascii_uppercase();
                matches!(
                    stem.as_str(),
                    "CON" | "PRN" | "AUX" | "NUL"
                        | "COM1" | "COM2" | "COM3" | "COM4" | "COM5" | "COM6" | "COM7" | "COM8" | "COM9"
                        | "LPT1" | "LPT2" | "LPT3" | "LPT4" | "LPT5" | "LPT6" | "LPT7" | "LPT8" | "LPT9"
                )
            }) {
                bail!("Save backup contains a reserved or unsafe Windows path");
            }
            let rel = match enclosed.strip_prefix("saves") {
                Ok(stripped) if !stripped.as_os_str().is_empty() => stripped.to_path_buf(),
                _ => enclosed,
            };
            if rel.as_os_str().is_empty() {
                continue;
            }
            restored_files += 1;
            anyhow::ensure!(
                restored_files <= MAX_RESTORE_FILES,
                "Save backup contains too many files"
            );
            let remaining = MAX_RESTORE_BYTES.saturating_sub(total_written);
            anyhow::ensure!(
                remaining > 0,
                "Save backup exceeds 256 MB uncompressed safety limit"
            );

            let out_path = staged.join(&rel);
            anyhow::ensure!(
                !crate::storage::has_reparse_component(&out_path),
                "Refusing to extract save file through a symlink or junction"
            );
            if let Some(p) = out_path.parent() {
                fs::create_dir_all(p)?;
            }
            let mut out = fs::File::create(&out_path)?;
            let mut limited = (&mut entry).take(remaining.saturating_add(1));
            let written = std::io::copy(&mut limited, &mut out)?;
            anyhow::ensure!(
                written <= remaining,
                "Save backup exceeds 256 MB uncompressed safety limit"
            );
            total_written = total_written.saturating_add(written);
        }
        anyhow::ensure!(restored_files > 0, "No save files were found inside that ZIP.");
        Ok(())
    })();

    if let Err(err) = extract_res {
        let _ = fs::remove_dir_all(&staged);
        return Err(err);
    }

    let to = title.join("saves");
    let mut note = String::new();
    let mut backup_path: Option<PathBuf> = None;
    if to.exists() {
        let backup = unique_backup_dir(&title, stamp);
        if let Err(err) = fs::rename(&to, &backup) {
            let _ = fs::remove_dir_all(&staged);
            return Err(err).with_context(|| format!("Backing up {}", to.display()));
        }
        note = format!(" Previous saves were kept in {}.", backup.display());
        backup_path = Some(backup);
    }
    if let Err(err) = fs::rename(&staged, &to) {
        let _ = fs::remove_dir_all(&staged);
        if let Some(backup) = backup_path {
            let _ = fs::rename(backup, &to);
        }
        return Err(err).context("Installing restored saves");
    }
    Ok(format!("Restored {restored_files} save files.{note}"))
}

const GAME_ROOT_NAMES: &[&str] = &[
    "GTA 6",
    "GTA VI",
    "Grand Theft Auto VI",
    "Games",
    "DukkanGames",
    "Dukkan",
    "Game Files",
];

const GAME_SUBFOLDER_NAMES: &[&str] = &[
    "Game Files",
    "GTA 6",
    "GTA VI",
    "Grand Theft Auto VI",
];

fn is_valid_game_dir(dir: &Path) -> bool {
    !dir.as_os_str().is_empty() && dir.join(crate::config::GAME_EXE).is_file()
}

fn consider_game_candidate(candidate: &Path, best_stub: &mut Option<PathBuf>) -> Option<PathBuf> {
    if !is_valid_game_dir(candidate) {
        return None;
    }
    if candidate.join("appdata0.rpf").is_file() {
        return Some(candidate.to_path_buf());
    }
    if best_stub.is_none() {
        *best_stub = Some(candidate.to_path_buf());
    }
    None
}

fn scan_named_tree(root: &Path, best_stub: &mut Option<PathBuf>) -> Option<PathBuf> {
    if let Some(full) = consider_game_candidate(root, best_stub) {
        return Some(full);
    }
    for name in GAME_ROOT_NAMES {
        let level1 = root.join(name);
        if let Some(full) = consider_game_candidate(&level1, best_stub) {
            return Some(full);
        }
        if let Ok(entries) = fs::read_dir(&level1) {
            for entry in entries.flatten() {
                let child = entry.path();
                if child.is_dir() {
                    if let Some(full) = consider_game_candidate(&child, best_stub) {
                        return Some(full);
                    }
                }
            }
        }
    }
    None
}

#[cfg(windows)]
fn fixed_drive_roots() -> Vec<PathBuf> {
    use windows::Win32::Storage::FileSystem::GetDriveTypeW;
    use windows::core::PCWSTR;

    let mut roots = Vec::new();
    for letter in b'A'..=b'Z' {
        let wide = [u16::from(letter), u16::from(b':'), u16::from(b'\\'), 0];
        // SAFETY: `wide` is a valid NUL-terminated UTF-16 root path.
        if unsafe { GetDriveTypeW(PCWSTR(wide.as_ptr())) } == 3 {
            roots.push(PathBuf::from(format!("{}:\\", letter as char)));
        }
    }
    roots
}

#[cfg(not(windows))]
fn fixed_drive_roots() -> Vec<PathBuf> {
    Vec::new()
}

/// Deterministic game-directory locator used by both runtime startup and unit tests.
/// Prefers a folder containing both `game_scarlett_master.exe` and `appdata0.rpf`.
pub fn auto_find_game_dir_with_roots(
    base: Option<&Path>,
    exe_dir: Option<&Path>,
    remembered: Option<&Path>,
    user_roots: &[PathBuf],
    drive_roots: &[PathBuf],
) -> Option<PathBuf> {
    let mut best_stub: Option<PathBuf> = None;

    // a) Remembered AppData gamePath
    if let Some(dir) = remembered {
        if let Some(full) = consider_game_candidate(dir, &mut best_stub) {
            return Some(full);
        }
    }

    // b) Relative to base and exe_dir
    for anchor in [base, exe_dir].into_iter().flatten() {
        let game_files = anchor.join("Game Files");
        if let Some(full) = consider_game_candidate(anchor, &mut best_stub) {
            return Some(full);
        }
        if let Some(full) = consider_game_candidate(&game_files, &mut best_stub) {
            return Some(full);
        }
        if let Some(parent) = anchor.parent() {
            let parent_game = parent.join("Game Files");
            if let Some(full) = consider_game_candidate(parent, &mut best_stub) {
                return Some(full);
            }
            if let Some(full) = consider_game_candidate(&parent_game, &mut best_stub) {
                return Some(full);
            }
        }
    }

    // c) User profile roots (depth 0..=2 over named subfolders and their direct children)
    for user_root in user_roots {
        if let Some(full) = scan_named_tree(user_root, &mut best_stub) {
            return Some(full);
        }
        for sub in ["Desktop", "Downloads", "Documents", "Saved Games", "Games"] {
            let sub_path = user_root.join(sub);
            if sub_path.is_dir() {
                if let Some(full) = scan_named_tree(&sub_path, &mut best_stub) {
                    return Some(full);
                }
            }
        }
    }

    // d) Fixed local drive roots (bounded depth <= 2, no full disk walk)
    for drive in drive_roots {
        if let Some(full) = consider_game_candidate(drive, &mut best_stub) {
            return Some(full);
        }
        for name in GAME_ROOT_NAMES {
            let root = drive.join(name);
            if let Some(full) = consider_game_candidate(&root, &mut best_stub) {
                return Some(full);
            }
            if *name != "Game Files" {
                for sub in GAME_SUBFOLDER_NAMES {
                    let nested = root.join(sub);
                    if let Some(full) = consider_game_candidate(&nested, &mut best_stub) {
                        return Some(full);
                    }
                }
            }
        }
        let users = drive.join("Users");
        if let Ok(entries) = fs::read_dir(&users) {
            for entry in entries.flatten() {
                let user_dir = entry.path();
                if !user_dir.is_dir() {
                    continue;
                }
                for folder in ["Desktop", "Downloads", "Documents"] {
                    let base_folder = user_dir.join(folder);
                    if let Some(full) = consider_game_candidate(&base_folder, &mut best_stub) {
                        return Some(full);
                    }
                    for name in GAME_ROOT_NAMES {
                        let nested = base_folder.join(name);
                        if let Some(full) = consider_game_candidate(&nested, &mut best_stub) {
                            return Some(full);
                        }
                    }
                }
            }
        }
    }

    best_stub
}

/// Automatically locates the customer's Game Files folder across remembered AppData config,
/// launcher-relative paths, user profile folders, and fixed local drives.
pub fn auto_find_game_dir(base: Option<&Path>) -> Option<PathBuf> {
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_owned));
    let remembered = {
        let cfg = crate::dukkan_config::load_default();
        let p = PathBuf::from(cfg.game_path.trim());
        (!p.as_os_str().is_empty()).then_some(p)
    };
    let user_roots = std::env::var_os("USERPROFILE")
        .filter(|v| !v.is_empty())
        .map(|v| vec![PathBuf::from(v)])
        .unwrap_or_default();
    let drive_roots = fixed_drive_roots();
    auto_find_game_dir_with_roots(
        base,
        exe_dir.as_deref(),
        remembered.as_deref(),
        &user_roots,
        &drive_roots,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presets_follow_vram() {
        assert_eq!(recommended_preset(5.9), Some(("series-s", "2 levels down")));
        assert_eq!(recommended_preset(8.0), Some(("series-s", "default")));
        assert_eq!(recommended_preset(11.4), Some(("series-s", "default")));
        assert_eq!(recommended_preset(11.5), Some(("series-x", "default")));
        assert_eq!(recommended_preset(12.0), Some(("series-x", "default")));
        assert_eq!(recommended_preset(0.0), None);
    }

    #[test]
    fn classify_cpu_tiers_handle_low_mid_high_and_x3d() {
        assert_eq!(classify_cpu_tier(4, "Intel Core i3-10100F"), CpuTier::Low);
        assert_eq!(classify_cpu_tier(8, "AMD Ryzen 7 3700X 4-Core"), CpuTier::Low);
        assert_eq!(classify_cpu_tier(12, "AMD Ryzen 5 5600"), CpuTier::Mid);
        assert_eq!(classify_cpu_tier(16, "13th Gen Intel(R) Core(TM) i5-13400F"), CpuTier::Mid);
        assert_eq!(classify_cpu_tier(20, "Intel Core i7-14700K"), CpuTier::High);
        assert_eq!(classify_cpu_tier(16, "AMD Ryzen 7 7800X3D 8-Core Processor"), CpuTier::High);
        assert_eq!(classify_cpu_tier(0, ""), CpuTier::Mid);
    }

    #[test]
    fn normalize_tune_mode_maps_all_canonical_and_legacy_ids() {
        for (input, expected) in [
            ("6gb-weak-cpu", "6gb-weak-cpu"),
            ("low-pc", "6gb-weak-cpu"),
            ("low", "6gb-weak-cpu"),
            ("low_pc", "6gb-weak-cpu"),
            ("low-end", "6gb-weak-cpu"),
            ("6gb", "6gb-weak-cpu"),
            ("6gb-vram", "6gb-weak-cpu"),
            ("6gb_vram", "6gb-weak-cpu"),
            ("8-12gb-weak-cpu", "8-12gb-weak-cpu"),
            ("series-s", "8-12gb-power-cpu"),
            ("xss", "8-12gb-power-cpu"),
            ("xbox-s", "8-12gb-power-cpu"),
            ("8-12gb-power-cpu", "8-12gb-power-cpu"),
            ("dukkan-enhanced", "8-12gb-power-cpu"),
            ("smooth", "8-12gb-power-cpu"),
            ("dukkan-special", "8-12gb-power-cpu"),
            ("dukkan_special", "8-12gb-power-cpu"),
            ("balanced", "8-12gb-power-cpu"),
            ("auto", "8-12gb-power-cpu"),
            ("optimized", "8-12gb-power-cpu"),
            ("12gb-plus", "12gb-plus"),
            ("series-x", "12gb-plus"),
            ("xsx", "12gb-plus"),
            ("xbox-x", "12gb-plus"),
            ("ps5-pro", "ps5-pro"),
            ("ps5pro", "ps5-pro"),
            ("ps5_pro", "ps5-pro"),
            ("highest-quality", "ps5-pro"),
            ("quality", "ps5-pro"),
            ("cinematics", "cinematics"),
            ("cinematic", "cinematics"),
            ("high-end", "cinematics"),
            ("high_end", "cinematics"),
            ("profile", "profile"),
        ] {
            assert_eq!(normalize_tune_mode(input), expected, "input={input}");
        }
    }

    #[test]
    fn recommend_hardware_profile_covers_five_tier_matrix() {
        // 1. RTX 2060 6GB -> 6gb-weak-cpu
        let rtx_2060 = recommend_hardware_profile("NVIDIA GeForce RTX 2060", 6.0, 12, "Intel Core i5-10400F", "auto");
        assert_eq!(rtx_2060.recommended_tier_id, "6gb-weak-cpu");
        assert_eq!(rtx_2060.tier_id, "6gb-weak-cpu");
        assert_eq!(rtx_2060.console, "series-s");
        assert_eq!(rtx_2060.resolution, "1920x1080");
        assert_eq!(rtx_2060.upscaler, "dlss");
        assert_eq!(rtx_2060.upscaler_mode, "performance");
        assert_eq!(rtx_2060.frame_generator, "xess");
        assert_eq!(rtx_2060.frame_generation, "2x");
        assert_eq!(rtx_2060.texture, "2 levels down");
        assert_eq!(rtx_2060.game_settings.get("lod_scale"), Some(&"0.5"));
        assert_eq!(rtx_2060.game_settings.get("grass_lod"), Some(&"0.5"));
        assert_eq!(rtx_2060.game_settings.get("small_cull_threshold"), Some(&"4"));
        assert_eq!(rtx_2060.game_settings.get("vehicle_hd_count"), Some(&"1"));
        assert_eq!(rtx_2060.game_settings.get("bvh_quality"), Some(&"low"));
        assert_eq!(rtx_2060.game_settings.get("async_compute_enabled"), Some(&"off"));
        assert_eq!(rtx_2060.frame_rate, "40");
        assert!(!rtx_2060.async_compute);

        let gtx_1660_6c = recommend_hardware_profile("NVIDIA GeForce GTX 1660 Super", 6.0, 6, "Intel Core i5-9400F", "auto");
        assert_eq!(gtx_1660_6c.tier_id, "6gb-weak-cpu");
        assert_eq!(gtx_1660_6c.frame_rate, "30");
        assert!(!gtx_1660_6c.async_compute);
        assert_eq!(gtx_1660_6c.game_settings.get("bvh_quality"), Some(&"low"));
        assert_eq!(gtx_1660_6c.game_settings.get("async_compute_enabled"), Some(&"off"));

        // 2. RTX 3070 8GB: 8-thread weak CPU vs 16-thread powerful CPU
        let rtx_3070_weak = recommend_hardware_profile("NVIDIA GeForce RTX 3070", 8.0, 8, "Intel Core i3-12100F", "auto");
        assert_eq!(rtx_3070_weak.recommended_tier_id, "8-12gb-weak-cpu");
        assert_eq!(rtx_3070_weak.tier_id, "8-12gb-weak-cpu");
        assert_eq!(rtx_3070_weak.console, "series-s");
        assert_eq!(rtx_3070_weak.upscaler_mode, "balanced");
        assert_eq!(rtx_3070_weak.texture, "1 level down");
        assert_eq!(rtx_3070_weak.frame_generator, "xess");
        assert_eq!(rtx_3070_weak.frame_generation, "2x");
        assert_eq!(rtx_3070_weak.game_settings.get("lod_scale"), Some(&"0.75"));
        assert_eq!(rtx_3070_weak.game_settings.get("grass_lod"), Some(&"0.75"));
        assert_eq!(rtx_3070_weak.game_settings.get("small_cull_threshold"), Some(&"4"));
        assert_eq!(rtx_3070_weak.game_settings.get("vehicle_hd_count"), Some(&"2"));

        // Conservative CPU policy: 12- and 16-thread non-X3D CPUs (e.g. i5-13400F, i5-14400F, R5 5600)
        // default to `8-12gb-weak-cpu`; explicit `"dukkan-enhanced"` still selects `8-12gb-power-cpu`.
        let rtx_3070_mid = recommend_hardware_profile("NVIDIA GeForce RTX 3070", 8.0, 16, "Intel Core i5-13400F", "auto");
        assert_eq!(rtx_3070_mid.recommended_tier_id, "8-12gb-weak-cpu");
        assert_eq!(rtx_3070_mid.tier_id, "8-12gb-weak-cpu");

        let rtx_3070_14400 = recommend_hardware_profile("NVIDIA GeForce RTX 3070", 7.8, 16, "Intel(R) Core(TM) i5-14400F", "auto");
        assert_eq!(rtx_3070_14400.recommended_tier_id, "8-12gb-weak-cpu");
        assert_eq!(rtx_3070_14400.tier_id, "8-12gb-weak-cpu");

        // Legacy `"dukkan-enhanced"` follows conservative auto-detection; explicit `"8-12gb-power-cpu"` still selects it.
        let rtx_3070_legacy = recommend_hardware_profile("NVIDIA GeForce RTX 3070", 8.0, 16, "Intel Core i5-13400F", "dukkan-enhanced");
        assert_eq!(rtx_3070_legacy.recommended_tier_id, "8-12gb-weak-cpu");
        assert_eq!(rtx_3070_legacy.tier_id, "8-12gb-weak-cpu");

        let rtx_3070_power = recommend_hardware_profile("NVIDIA GeForce RTX 3070", 8.0, 16, "Intel Core i5-13400F", "8-12gb-power-cpu");
        assert_eq!(rtx_3070_power.recommended_tier_id, "8-12gb-weak-cpu");
        assert_eq!(rtx_3070_power.tier_id, "8-12gb-power-cpu");
        assert_eq!(rtx_3070_power.console, "series-s");
        assert_eq!(rtx_3070_power.upscaler_mode, "balanced");
        assert_eq!(rtx_3070_power.texture, "1 level down");
        assert_eq!(rtx_3070_power.game_settings.get("small_cull_threshold"), Some(&"4"));
        assert!(!rtx_3070_power.game_settings.contains_key("lod_scale"));
        assert!(!rtx_3070_power.game_settings.contains_key("grass_lod"));
        assert!(!rtx_3070_power.game_settings.contains_key("vehicle_hd_count"));

        let rtx_3070_x3d = recommend_hardware_profile("NVIDIA GeForce RTX 3070", 8.0, 16, "AMD Ryzen 7 7800X3D", "auto");
        assert_eq!(rtx_3070_x3d.recommended_tier_id, "8-12gb-power-cpu");
        assert_eq!(rtx_3070_x3d.tier_id, "8-12gb-power-cpu");

        // 3. RTX 3060 12GB (12.0 GiB <= HIGH_VRAM_GB, >= SERIES_X_MIN_VRAM_GB) -> conservative 8-12gb-weak-cpu with full texture
        let rtx_3060_12 = recommend_hardware_profile("NVIDIA GeForce RTX 3060", 12.0, 12, "AMD Ryzen 5 5600", "");
        assert_eq!(rtx_3060_12.recommended_tier_id, "8-12gb-weak-cpu");
        assert_eq!(rtx_3060_12.tier_id, "8-12gb-weak-cpu");
        assert_eq!(rtx_3060_12.texture, "full");
        assert_eq!(rtx_3060_12.game_settings.get("texture_detail"), Some(&"full"));

        let rtx_4070_14700k = recommend_hardware_profile("NVIDIA GeForce RTX 4070", 12.0, 28, "Intel Core i7-14700K", "auto");
        assert_eq!(rtx_4070_14700k.recommended_tier_id, "8-12gb-power-cpu");
        assert_eq!(rtx_4070_14700k.tier_id, "8-12gb-power-cpu");

        // 4. RTX 4070 Ti Super 16GB -> 12gb-plus
        let rtx_4070tis = recommend_hardware_profile("NVIDIA GeForce RTX 4070 Ti SUPER", 16.0, 16, "AMD Ryzen 7 7800X3D", "auto");
        assert_eq!(rtx_4070tis.recommended_tier_id, "12gb-plus");
        assert_eq!(rtx_4070tis.tier_id, "12gb-plus");
        assert_eq!(rtx_4070tis.console, "series-x");
        assert_eq!(rtx_4070tis.upscaler_mode, "quality");
        assert_eq!(rtx_4070tis.texture, "full");
        assert_eq!(rtx_4070tis.frame_generator, "dlss");
        assert_eq!(rtx_4070tis.frame_generation, "2x");
        assert_eq!(rtx_4070tis.game_settings.get("small_cull_threshold"), Some(&"2"));

        // 5. RTX 5090 32GB -> 12gb-plus with 3x FG; explicit ps5-pro -> 3x FG Beer RR; cinematics -> 4x FG Beer RR
        let rtx_5090 = recommend_hardware_profile("NVIDIA GeForce RTX 5090", 32.0, 32, "AMD Ryzen 9 9950X3D", "auto");
        assert_eq!(rtx_5090.recommended_tier_id, "12gb-plus");
        assert_eq!(rtx_5090.tier_id, "12gb-plus");
        assert_eq!(rtx_5090.frame_generator, "dlss");
        assert_eq!(rtx_5090.frame_generation, "3x");

        let rtx_5090_ps5 = recommend_hardware_profile("NVIDIA GeForce RTX 5090", 32.0, 32, "AMD Ryzen 9 9950X3D", "ps5-pro");
        assert_eq!(rtx_5090_ps5.tier_id, "ps5-pro");
        assert_eq!(rtx_5090_ps5.console, "series-x");
        assert_eq!(rtx_5090_ps5.upscaler, "dlss");
        assert_eq!(rtx_5090_ps5.game_settings.get("upscaler"), Some(&"dlss-rr"));
        assert_eq!(rtx_5090_ps5.upscaler_mode, "quality");
        assert_eq!(rtx_5090_ps5.texture, "full");
        assert_eq!(rtx_5090_ps5.frame_generation, "3x");
        assert_eq!(rtx_5090_ps5.game_settings.get("rr_raw"), Some(&"on"));
        assert_eq!(rtx_5090_ps5.game_settings.get("rt_ultra"), Some(&"crisp"));

        let rtx_5090_cin = recommend_hardware_profile("NVIDIA GeForce RTX 5090", 32.0, 32, "AMD Ryzen 9 9950X3D", "cinematics");
        assert_eq!(rtx_5090_cin.tier_id, "cinematics");
        assert_eq!(rtx_5090_cin.console, "series-x");
        assert_eq!(rtx_5090_cin.upscaler, "dlss");
        assert_eq!(rtx_5090_cin.game_settings.get("upscaler"), Some(&"dlss-rr"));
        assert_eq!(rtx_5090_cin.upscaler_mode, "native");
        assert_eq!(rtx_5090_cin.texture, "full");
        assert_eq!(rtx_5090_cin.frame_generation, "4x");
        assert_eq!(rtx_5090_cin.game_settings.get("rr_raw"), Some(&"on"));
        assert_eq!(rtx_5090_cin.game_settings.get("rt_ultra"), Some(&"crisp"));
        assert!(!rtx_5090_cin.game_settings.contains_key("lod_scale"));
        assert!(!rtx_5090_cin.game_settings.contains_key("grass_lod"));
        assert!(!rtx_5090_cin.game_settings.contains_key("small_cull_threshold"));
        assert!(!rtx_5090_cin.game_settings.contains_key("vehicle_hd_count"));

        // Confirm dead keys are NEVER emitted in any tier
        for mode in [
            "6gb-weak-cpu",
            "8-12gb-weak-cpu",
            "8-12gb-power-cpu",
            "12gb-plus",
            "ps5-pro",
            "cinematics",
        ] {
            let p = recommend_hardware_profile("NVIDIA GeForce RTX 4070", 12.0, 12, "AMD Ryzen 5 7600", mode);
            assert_eq!(p.resolution, "1920x1080", "mode={mode}");
            for bad in [
                "draw_scale",
                "crowd_density",
                "traffic_density",
                "texture_quality",
                "graphics_quality_preset",
                "sharpen_intensity",
            ] {
                assert!(!p.game_settings.contains_key(bad), "mode={mode} emitted {bad}");
            }
        }
    }

    #[test]
    fn check_preset_respects_all_canonical_presets() {
        let low_cpu_12gb = Facts {
            vram_gb: 11.8,
            cpu_tier: CpuTier::Low,
            ..Default::default()
        };
        assert_eq!(
            check_preset(&low_cpu_12gb, "series-s", "default", "dukkan-enhanced").unwrap().status,
            Status::Ok
        );
        assert_eq!(
            check_preset(&low_cpu_12gb, "series-s", "default", "smooth").unwrap().status,
            Status::Ok
        );
        assert_eq!(
            check_preset(&low_cpu_12gb, "series-x", "default", "ps5-pro").unwrap().status,
            Status::Ok
        );
        assert_eq!(
            check_preset(&low_cpu_12gb, "series-x", "default", "cinematic").unwrap().status,
            Status::Ok
        );

        let low_vram_6gb = Facts {
            vram_gb: 6.0,
            cpu_tier: CpuTier::Mid,
            ..Default::default()
        };
        assert_eq!(
            check_preset(&low_vram_6gb, "series-s", "2 levels down", "dukkan-enhanced").unwrap().status,
            Status::Ok
        );
        assert_eq!(
            check_preset(&low_vram_6gb, "series-s", "2 levels down", "6gb-vram").unwrap().status,
            Status::Ok
        );
        assert_eq!(
            check_preset(&low_vram_6gb, "series-s", "default", "series-s").unwrap().status,
            Status::Warn
        );
        let warn_check = check_preset(&low_vram_6gb, "series-x", "default", "cinematic").unwrap();
        assert_eq!(warn_check.status, Status::Warn);
        assert_eq!(warn_check.target_console.as_deref(), Some("series-s"));
        assert_eq!(warn_check.target_texture.as_deref(), Some("2 levels down"));

        let json = serde_json::to_value(&warn_check).unwrap();
        assert_eq!(json.get("targetConsole").and_then(|v| v.as_str()), Some("series-s"));
        assert_eq!(json.get("targetTexture").and_then(|v| v.as_str()), Some("2 levels down"));

        let ok_check = check_preset(&low_cpu_12gb, "series-s", "default", "dukkan-enhanced").unwrap();
        assert_eq!(ok_check.target_console.as_deref(), Some("series-s"));
        assert_eq!(ok_check.target_texture.as_deref(), Some("default"));
    }

    #[test]
    fn pagefile_values_are_read() {
        assert_eq!(parse_pagefile(r"?:\pagefile.sys"), Pagefile::Managed);
        assert_eq!(parse_pagefile(r"C:\pagefile.sys 0 0"), Pagefile::Managed);
        assert_eq!(parse_pagefile(r"C:\pagefile.sys 16 4096"), Pagefile::Custom(4096));
        assert_eq!(parse_pagefile(r"C:\pagefile.sys 1024 2048\0D:\pagefile.sys 8192 32768"), Pagefile::Custom(32768));
        assert_eq!(parse_pagefile(""), Pagefile::None);
        // Issue #236: configured non-C: managed pagefile drive is respected instead of assuming C:.
        assert_eq!(managed_pagefile_drives(r"g:\pagefile.sys 0 0", None, "C:"), vec!["G:"]);
        assert_eq!(
            managed_pagefile_drives(r"C:\pagefile.sys 1024 2048\0G:\pagefile.sys 0 0", None, "C:"),
            vec!["G:"]
        );
        assert_eq!(
            managed_pagefile_drives(r"?:\pagefile.sys", Some(r"\??\G:\pagefile.sys"), "C:"),
            vec!["G:"]
        );
        assert_eq!(managed_pagefile_drives(r"?:\pagefile.sys", None, "C:"), vec!["C:"]);
    }

    #[test]
    fn reg_query_output_is_parsed() {
        let text = "\r\nHKEY_LOCAL_MACHINE\\SYSTEM\\...\\GraphicsDrivers\r\n    HwSchMode    REG_DWORD    0x2\r\n\r\n";
        assert_eq!(parse_reg_value(text, "HwSchMode").as_deref(), Some("0x2"));
        assert_eq!(parse_reg_value(text, "hwschmode").as_deref(), Some("0x2"));
        assert_eq!(dword("0x2"), Some(2));
        let text = "    f:\\Games\\DukkanGamesEngine.exe    REG_SZ    GpuPreference=2;\r\n";
        assert_eq!(parse_reg_value(text, "F:\\Games\\DukkanGamesEngine.exe").as_deref(), Some("GpuPreference=2;"));
        assert_eq!(parse_reg_value(text, "F:\\Games\\Dukkan").as_deref(), None);
    }

    #[test]
    fn elevation_scripts_never_return_zero_when_uac_is_canceled() {
        let wrapper = elevated_wrapper_ps_script("QQBCAA==");
        assert!(wrapper.contains("$ErrorActionPreference = 'Stop'"));
        assert!(wrapper.contains("if ($null -eq $p) { exit 1 }"));
        assert!(wrapper.contains("catch { exit 1 }"));

        let hags = hags_ps_snippet();
        assert!(!hags.contains("New-Item"), "hags_ps_snippet must never use New-Item -Force on GraphicsDrivers");
        assert!(hags.contains("reg.exe"));
        assert!(hags.contains("HwSchMode"));
        assert!(hags.contains("/t REG_DWORD /d 2 /f"));
        assert!(hags.contains("$LASTEXITCODE -ne 0"));

        let nv = crate::process::nvprofile_elevated_ps_script(
            Path::new(r"G:\GTA 6\Port\DukkanGamesEngine.exe"),
            Path::new(r"G:\GTA 6\Port"),
        );
        assert!(nv.contains("-WindowStyle Hidden"));
        assert!(nv.contains("if ($null -eq $p) { exit 1 }"));
        assert!(nv.contains("catch { exit 1 }"));
    }

    #[test]
    fn nvidia_versions_come_from_the_umd_version() {
        // 32.0.15.7216
        let umd = (32u64 << 48) | (15 << 16) | 7216;
        assert_eq!(nvidia_version(umd), (572, 16));
        // 32.0.16.2147 → 621.47
        assert_eq!(nvidia_version((32u64 << 48) | (16 << 16) | 2147), (621, 47));
    }

    #[test]
    fn saves_import_keeps_a_backup() {
        let temp = tempfile::tempdir().unwrap();
        let larp = temp.path().join("larp").join("data");
        let slot = larp.join(TITLE).join("saves").join("0009000000000001").join("t").join("SARC0001~x").join("v1");
        fs::create_dir_all(&slot).unwrap();
        fs::write(slot.join("0"), b"save").unwrap();
        let port_dir = temp.path().join("gta").join("port");
        let own = port_dir.join(TITLE).join("saves").join("old");
        fs::create_dir_all(&own).unwrap();

        let found = find_saves_with_roots(&port_dir, Some(&larp), None, None);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].slots, 1);

        let message = import_saves(&larp, &port_dir).unwrap();
        assert!(message.contains("Imported 1"), "{message}");
        assert!(port_dir.join(TITLE).join("saves").join("0009000000000001").is_dir());
        let backups = fs::read_dir(port_dir.join(TITLE)).unwrap().flatten().filter(|e| e.file_name().to_string_lossy().starts_with("saves-backup-")).count();
        assert_eq!(backups, 1);
    }

    #[test]
    fn shader_replace_checks_native_auto_pack_modes_and_removes_foreign_markers() {
        let temp = tempfile::tempdir().unwrap();
        let mut cfg = Config::default();

        // Explicit native mode is always Ok even without any shader-replace folder.
        cfg.launch.shader_replace_mode = "native".into();
        let native_ok = check_shader_replace(&cfg, temp.path());
        assert_eq!(native_ok.status, Status::Ok);
        assert!(native_ok.detail.contains("LARP_SHADER_REPLACE=0"));

        // Pack mode without any folder fails Bad cleanly.
        cfg.launch.shader_replace_mode = "pack".into();
        assert_eq!(check_shader_replace(&cfg, temp.path()).status, Status::Bad);

        // Auto mode with an empty folder reports Ok in native fallback.
        let dir = temp.path().join("shader-replace");
        fs::create_dir_all(dir.join("6_10")).unwrap();
        cfg.launch.shader_replace_mode = "auto".into();
        cfg.paths.shader_replace = dir.clone();
        assert_eq!(check_shader_replace(&cfg, temp.path()).status, Status::Ok);

        // Pack mode requires .dxil files; once a recognized pack DXIL is present, pack mode is Ok.
        cfg.launch.shader_replace_mode = "pack".into();
        assert_eq!(check_shader_replace(&cfg, temp.path()).status, Status::Bad);
        let sample_dxil = SHIPPED_SHADERS
            .iter()
            .find(|s| s.ends_with(".dxil"))
            .copied()
            .unwrap_or("a53a7977fe762268.compute.dxil");
        fs::write(dir.join("6_10").join(sample_dxil), b"dxil").unwrap();
        let pack_ok = check_shader_replace(&cfg, temp.path());
        assert_eq!(pack_ok.status, Status::Ok);
        assert!(pack_ok.fix.is_none());

        // Foreign Victory marker flags Bad and is removed by apply("shaders").
        fs::write(dir.join(".shader-pack-version"), b"1").unwrap();
        let dirty = check_shader_replace(&cfg, temp.path());
        assert_eq!(dirty.status, Status::Bad);
        assert_eq!(dirty.fix, Some("Remove foreign shaders"));
        assert!(dirty.detail.contains("Victory"), "{}", dirty.detail);

        let msg = apply("shaders", &cfg, temp.path()).unwrap();
        assert!(msg.contains("Removed 1"), "{msg}");
        assert!(dir.join("6_10").join(sample_dxil).is_file());
        assert!(!dir.join(".shader-pack-version").exists());
        assert_eq!(check_shader_replace(&cfg, temp.path()).status, Status::Ok);
    }

    #[test]
    fn nvprofile_stdout_parser_reads_configured_and_unset_states() {
        assert_eq!(
            parse_nvprofile_heap_mb("DukkanGamesEngine.exe: profile \"DukkanGames\", shader heap 2048 MiB (0x80000000)\n"),
            Some(Some(2048))
        );
        assert_eq!(
            parse_nvprofile_heap_mb("DukkanGamesEngine.exe: shader heap not set (the driver's 512 MiB)\n"),
            Some(None)
        );
        assert_eq!(parse_nvprofile_heap_mb(""), None);
    }

    #[test]
    fn check_gpu_and_driver_report_amd_info_and_r580_rtx2030_hint() {
        let amd = Facts {
            gpu: "AMD Radeon RX 7900 XT".into(),
            vendor: 0x1002,
            vram_gb: 20.0,
            ..Facts::default()
        };
        let amd_check = check_gpu(&amd);
        assert_eq!(amd_check.status, Status::Info);
        assert!(amd_check.detail.contains("Experimental"));

        let old_rtx30 = Facts {
            gpu: "NVIDIA GeForce RTX 3070".into(),
            vendor: 0x10de,
            vram_gb: 8.0,
            nvidia_driver: Some((576, 80)),
            ..Facts::default()
        };
        let drv = check_driver(&old_rtx30).unwrap();
        assert_eq!(drv.status, Status::Info);
        assert!(drv.detail.contains("R580+"));
    }

    #[test]
    fn import_saves_rejects_same_directory_and_encodes_utf16le_ps() {
        let temp = tempfile::tempdir().unwrap();
        assert!(import_saves(temp.path(), temp.path()).is_err());
        let encoded = crate::process::encode_ps_utf16le_base64("abc");
        assert_eq!(encoded, "YQBiAGMA");
    }

    #[test]
    fn backup_and_restore_saves_zip_roundtrips_and_backs_up_existing() {
        let temp = tempfile::tempdir().unwrap();
        let data_dir = temp.path().join("data");
        let slot = data_dir
            .join(TITLE)
            .join("saves")
            .join("0009000000000001")
            .join("slot1");
        fs::create_dir_all(&slot).unwrap();
        fs::write(slot.join("save.dat"), b"story-progress-v1").unwrap();

        let zip_path = temp.path().join("backups").join("my-saves.zip");
        let msg = backup_saves_zip(&data_dir, &zip_path).unwrap();
        assert!(msg.contains("Backed up 1 save files"), "{msg}");
        assert!(zip_path.is_file());

        // Modify live saves and add old marker, then restore from zip
        let saves_root = data_dir.join(TITLE).join("saves");
        fs::write(slot.join("save.dat"), b"overwritten").unwrap();
        fs::write(saves_root.join("extra.tmp"), b"old").unwrap();

        let restore_msg = restore_saves_zip(&zip_path, &data_dir).unwrap();
        assert!(restore_msg.contains("Restored 1 save files"), "{restore_msg}");
        assert_eq!(
            fs::read(slot.join("save.dat")).unwrap(),
            b"story-progress-v1"
        );
        assert!(!saves_root.join("extra.tmp").exists());
        let backups = fs::read_dir(data_dir.join(TITLE))
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with("saves-backup-"))
            .count();
        assert_eq!(backups, 1);
    }

    #[test]
    fn pre_update_save_backup_snapshots_saves_creates_mirror_and_rotates() {
        let temp = tempfile::tempdir().unwrap();
        let data_dir = temp.path().join("Port").join("data");
        let empty_dir = temp.path().join("EmptyData");
        fs::create_dir_all(&empty_dir).unwrap();
        let slot = data_dir
            .join(TITLE)
            .join("saves")
            .join("0009000000000001")
            .join("SARC0001~slot");
        fs::create_dir_all(&slot).unwrap();
        fs::write(slot.join("story.sav"), b"mission-42").unwrap();

        let mirror = temp.path().join("LocalAppData").join("DukkanGames").join("Port").join("save-backups");
        let manual_keep = data_dir.join(TITLE).join("save-backups").join("manual-backup.zip");
        fs::create_dir_all(manual_keep.parent().unwrap()).unwrap();
        fs::write(&manual_keep, b"user-manual-zip").unwrap();

        assert!(has_saved_game_data(&data_dir));
        assert!(!has_saved_game_data(&empty_dir));

        for rev in 1..=7 {
            let paths = backup_saves_before_update_with_mirror(
                &format!("0.7.5-dukkangames.{rev}"),
                &[empty_dir.clone(), data_dir.clone(), data_dir.clone()],
                Some(&mirror),
            )
            .unwrap();
            assert_eq!(paths.len(), 2, "Should write local + mirror backup once per unique data dir");
        }

        // Active saves & user manual backups remain untouched; auto-backups rotate at 5
        assert_eq!(fs::read(slot.join("story.sav")).unwrap(), b"mission-42");
        assert!(manual_keep.is_file());
        let local_autos = fs::read_dir(data_dir.join(TITLE).join("save-backups"))
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with("pre-update-"))
            .count();
        let mirror_autos = fs::read_dir(&mirror)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with("pre-update-"))
            .count();
        assert_eq!(local_autos, 5);
        assert_eq!(mirror_autos, 5);
    }

    #[test]
    fn find_saves_discovers_sibling_port_and_game_folders() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("GTA 6");
        let old_port_saves = root.join("DukkanGames Port").join("data").join(TITLE).join("saves").join("0009000000000001").join("t").join("SARC0001~x");
        fs::create_dir_all(&old_port_saves).unwrap();
        fs::write(old_port_saves.join("v1"), b"save-bytes").unwrap();

        let new_data = root.join("DukkanGames Port v2").join("data");
        fs::create_dir_all(&new_data).unwrap();
        let found = find_saves(&new_data, None);
        assert!(
            found.iter().any(|s| s.data_dir == root.join("DukkanGames Port").join("data") && s.slots == 1),
            "Expected sibling old Port data folder in find_saves: {found:?}"
        );
    }

    #[test]
    fn saves_vault_mirrors_and_auto_recovers_only_when_active_empty() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("isolated").join("port");
        let active = root.join("GamePort").join("data");
        let vault = root.join("LocalAppData").join("DukkanGames").join("Port").join("SavesVault").join("latest");
        let active_slot = active.join(TITLE).join("saves").join("0009000000000001").join("SARC0001~slot");
        fs::create_dir_all(&active_slot).unwrap();
        fs::write(active_slot.join("story.sav"), b"chapter-3").unwrap();

        let synced = sync_saves_to_vault_with(&active, Some(&vault)).unwrap();
        assert_eq!(synced, 1);
        assert_eq!(
            fs::read(vault.join(TITLE).join("saves").join("0009000000000001").join("SARC0001~slot").join("story.sav")).unwrap(),
            b"chapter-3"
        );

        // Simulate accidental deletion of active saves folder; vault must never be emptied
        fs::remove_dir_all(&active).unwrap();
        assert_eq!(sync_saves_to_vault_with(&active, Some(&vault)).unwrap(), 0);
        assert!(has_saved_game_data(&vault));

        // Fresh/reinstalled active dir automatically recovers saves from vault
        let fresh_active = root.join("NewInstall").join("data");
        let recovered = auto_recover_saves_from_vault_in(&fresh_active, &[], Some(&vault), None, None).unwrap();
        assert_eq!(recovered, 1);
        assert_eq!(
            fs::read(fresh_active.join(TITLE).join("saves").join("0009000000000001").join("SARC0001~slot").join("story.sav")).unwrap(),
            b"chapter-3"
        );

        // Once active saves exist, auto_recover refuses to touch or overwrite them
        fs::write(fresh_active.join(TITLE).join("saves").join("0009000000000001").join("SARC0001~slot").join("story.sav"), b"chapter-9-newer").unwrap();
        assert_eq!(auto_recover_saves_from_vault_in(&fresh_active, &[], Some(&vault), None, None).unwrap(), 0);
        assert_eq!(
            fs::read(fresh_active.join(TITLE).join("saves").join("0009000000000001").join("SARC0001~slot").join("story.sav")).unwrap(),
            b"chapter-9-newer"
        );
    }

    fn write_xbox_save_container(
        data_dir: &Path,
        xuid: &str,
        scid: &str,
        container: &str,
        rev: u64,
        blobs: &[(&str, &[u8])],
    ) -> PathBuf {
        let vdir = data_dir
            .join(TITLE)
            .join("saves")
            .join(xuid)
            .join(scid)
            .join(container)
            .join(format!("v{rev}"));
        fs::create_dir_all(&vdir).unwrap();
        let mut manifest = Vec::new();
        let push_str = |buf: &mut Vec<u8>, s: &str| {
            buf.extend_from_slice(&(s.len() as u32).to_le_bytes());
            buf.extend_from_slice(s.as_bytes());
        };
        push_str(&mut manifest, container);
        push_str(&mut manifest, container);
        for (name, _) in blobs {
            push_str(&mut manifest, name);
        }
        fs::write(vdir.join("manifest"), &manifest).unwrap();
        for (i, (_, data)) in blobs.iter().enumerate() {
            fs::write(vdir.join(i.to_string()), data).unwrap();
        }
        vdir
    }

    #[test]
    fn save_progression_scorer_prefers_campaign_over_empty_settings_and_tutorial() {
        let temp = tempfile::tempdir().unwrap();
        let settings_only = temp.path().join("SettingsOnly");
        write_xbox_save_container(
            &settings_only,
            "0009000000000001",
            "scid",
            "SettingsProfileSettings",
            50,
            &[("0", b"settings-data")],
        );

        let campaign = temp.path().join("Campaign");
        write_xbox_save_container(
            &campaign,
            "0009000000000001",
            "scid",
            "SARC0001~slot1",
            104,
            &[("0", &vec![b'A'; 4096])],
        );
        write_xbox_save_container(
            &campaign,
            "0009000000000001",
            "scid",
            "SARC0002~slot2",
            104,
            &[("0", &vec![b'B'; 4096])],
        );
        // Corrupt newer v105 (manifest without blob 0) must fall back to valid v104
        let corrupt_v105 = campaign
            .join(TITLE)
            .join("saves")
            .join("0009000000000001")
            .join("scid")
            .join("SARC0001~slot1")
            .join("v105");
        fs::create_dir_all(&corrupt_v105).unwrap();
        fs::write(corrupt_v105.join("manifest"), b"bad").unwrap();

        let tutorial = temp.path().join("Tutorial");
        write_xbox_save_container(
            &tutorial,
            "0009000000000001",
            "scid",
            "SARC0001~slot1",
            1,
            &[("0", b"tiny")],
        );

        let s_settings = score_save_data_dir(&settings_only);
        let s_tutorial = score_save_data_dir(&tutorial);
        let s_campaign = score_save_data_dir(&campaign);
        assert_eq!(s_settings.valid_story_slots, 0);
        assert_eq!(s_tutorial.valid_story_slots, 1);
        assert_eq!(s_campaign.valid_story_slots, 2);
        assert_eq!(s_campaign.max_story_revision, 104);
        assert!(s_campaign > s_tutorial);
        assert!(s_tutorial > s_settings);

        // Valid live tutorial story save MUST be preserved (never silently replaced).
        let kept = auto_recover_saves_from_vault_with(&tutorial, &[campaign.clone()], Some(&settings_only)).unwrap();
        assert_eq!(kept, 0);
        assert_eq!(score_save_data_dir(&tutorial).valid_story_slots, 1);

        // Recovering into settings_only (0 valid story slots) installs campaign and backs up displaced data.
        let recovered = auto_recover_saves_from_vault_with(&settings_only, &[campaign.clone()], None).unwrap();
        assert!(recovered > 0);
        assert_eq!(score_save_data_dir(&settings_only).valid_story_slots, 2);
        let has_backup = fs::read_dir(settings_only.join(TITLE))
            .unwrap()
            .flatten()
            .any(|e| e.file_name().to_string_lossy().starts_with("saves-backup-"));
        assert!(has_backup, "Expected displaced active saves to be backed up in saves-backup-*");
    }

    #[test]
    fn saves_vault_sync_never_downgrades_higher_progression_campaign() {
        let temp = tempfile::tempdir().unwrap();
        let vault = temp.path().join("Vault");
        let active_settings = temp.path().join("ActiveSettingsOnly");
        let active_tutorial = temp.path().join("ActiveTutorial");

        write_xbox_save_container(
            &vault,
            "0009000000000001",
            "scid",
            "SARC0001~slot1",
            104,
            &[("0", &vec![b'X'; 2048])],
        );
        write_xbox_save_container(
            &active_settings,
            "0009000000000001",
            "scid",
            "SettingsProfileSettings",
            200,
            &[("0", b"settings")],
        );
        write_xbox_save_container(
            &active_tutorial,
            "0009000000000001",
            "scid",
            "SARC0001~slot1",
            1,
            &[("0", b"tiny")],
        );

        assert_eq!(sync_saves_to_vault_with(&active_settings, Some(&vault)).unwrap(), 0);
        assert_eq!(sync_saves_to_vault_with(&active_tutorial, Some(&vault)).unwrap(), 0);
        assert_eq!(score_save_data_dir(&vault).max_story_revision, 104);
    }

    #[test]
    fn all_preset_game_settings_persist_cleanly_to_settings_ini() {
        let dir = tempfile::tempdir().unwrap();
        for mode in ["dukkan-enhanced", "6gb-vram", "series-s", "series-x", "ps5-pro", "cinematic"] {
            let profile = recommend_hardware_profile("NVIDIA GeForce RTX 4070", 8.0, 12, "AMD Ryzen 5 5600", mode);
            let changes: crate::settings::Values = profile
                .game_settings
                .iter()
                .map(|(&k, &v)| (k.to_owned(), v.to_owned()))
                .collect();
            let sub = dir.path().join(mode);
            fs::create_dir_all(&sub).unwrap();
            crate::settings::save(&sub, &changes)
                .unwrap_or_else(|e| panic!("Preset {mode} failed writing settings.ini: {e:#}"));
        }
    }

    #[test]
    fn auto_find_game_dir_prefers_full_game_over_stub_and_ignores_junk() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().join("Launcher");
        let exe_dir = temp.path().join("ExeDir");
        let user_root = temp.path().join("UserProfile");
        let drive_root = temp.path().join("FixedDrive");
        fs::create_dir_all(&base).unwrap();
        fs::create_dir_all(&exe_dir).unwrap();
        fs::create_dir_all(&user_root).unwrap();
        fs::create_dir_all(&drive_root).unwrap();

        // Junk folder with no game exe must be ignored.
        let junk = drive_root.join("RandomJunk").join("GTA 6");
        fs::create_dir_all(&junk).unwrap();
        fs::write(junk.join("readme.txt"), b"not the game").unwrap();

        // Earlier remembered stub has game exe without appdata0.rpf.
        let stub = temp.path().join("StubGame");
        fs::create_dir_all(&stub).unwrap();
        fs::write(stub.join(crate::config::GAME_EXE), b"stub").unwrap();

        // Mock fixed drive full game folder with both exe and appdata0.rpf.
        let full = drive_root.join("GTA 6").join("Game Files");
        fs::create_dir_all(&full).unwrap();
        fs::write(full.join(crate::config::GAME_EXE), b"full").unwrap();
        fs::write(full.join("appdata0.rpf"), b"rpf").unwrap();

        let found = auto_find_game_dir_with_roots(
            Some(&base),
            Some(&exe_dir),
            Some(&stub),
            &[user_root.clone()],
            &[drive_root.clone()],
        );
        assert_eq!(found.as_deref(), Some(full.as_path()));

        // Without any full game folder, falls back to the stub folder.
        let found_stub_only = auto_find_game_dir_with_roots(
            Some(&base),
            Some(&exe_dir),
            Some(&stub),
            &[user_root],
            &[],
        );
        assert_eq!(found_stub_only.as_deref(), Some(stub.as_path()));

        // With only junk present, returns None.
        let found_none = auto_find_game_dir_with_roots(
            Some(&base),
            Some(&exe_dir),
            None,
            &[],
            &[temp.path().join("EmptyDrive")],
        );
        assert_eq!(found_none, None);
    }

    #[test]
    fn check_lmb_memory_budget_flags_stale_8gb_and_preserves_ultra_low_6gb() {
        let temp = tempfile::tempdir().unwrap();
        let mut hw_8gb = crate::hardware::Hardware {
            gpu: Some("NVIDIA GeForce RTX 3070".into()),
            arch: "ampere".into(),
            vendor_id: Some(0x10DE),
            vram_bytes: Some((78u64 * (1 << 30)) / 10),
            vram_budget_bytes: None,
            vram_current_usage_bytes: None,
            logical_cores: 16,
            cpu: Some("Intel Core i5-14400F".into()),
            os: "Windows 11".into(),
            driver: Some("572.16".into()),
            monitor_max_width: Some(1920),
            monitor_max_height: Some(1080),
        };
        let mut cfg = Config::default();
        cfg.hardware_tier = "low_spec_8gb".into();
        cfg.active_profile = Some("optimized-rtx-20-30".into());
        cfg.auto_tune_mode = "profile".into();

        // Stale 8 GB lmb.toml -> Warn with non-admin fix.
        crate::lmb_settings::apply_preset(temp.path(), "low_spec_8gb", &hw_8gb, false).unwrap();
        crate::lmb_settings::set_values(
            temp.path(),
            &[
                crate::lmb_settings::LmbValuePatch {
                    section: "graphics".into(),
                    key: "stream_budget".into(),
                    value: Some("2880".into()),
                },
                crate::lmb_settings::LmbValuePatch {
                    section: "graphics".into(),
                    key: "low_memory".into(),
                    value: Some("on".into()),
                },
            ],
            &hw_8gb,
            false,
        )
        .unwrap();
        let check = check_lmb_memory_budget_with_hw(&cfg, temp.path(), &hw_8gb, 32_768).unwrap();
        assert_eq!(check.id, "lmb_memory");
        assert_eq!(check.status, Status::Warn);
        assert!(check.fix.is_some());
        assert!(!check.admin);

        // Explicit ultra_low_6gb -> None (never flagged or clobbered).
        crate::lmb_settings::apply_preset(temp.path(), "ultra_low_6gb", &hw_8gb, false).unwrap();
        assert!(check_lmb_memory_budget_with_hw(&cfg, temp.path(), &hw_8gb, 32_768).is_none());

        // < 7.5 GiB VRAM -> None.
        hw_8gb.vram_bytes = Some(6 * (1 << 30));
        assert!(check_lmb_memory_budget_with_hw(&cfg, temp.path(), &hw_8gb, 32_768).is_none());
    }
}
