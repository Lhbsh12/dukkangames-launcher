//! Portable `lmb.toml` settings service backed by `larp-settings-core`.

use std::{
    collections::{BTreeMap, HashSet},
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    sync::{
        Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use anyhow::{Context, Result, anyhow};
use larp_settings_core::{
    lock::{LockMarker, LockProbe, classify_marker, lock_path},
    pipeline::{
        EffectivePipeline, FeatureStatus, FeatureTruth, NvidiaArch, RawHardwareProbe,
        normalize_caps, probe_install_dlls_with_overrides, resolve_pipeline,
        resolve_pipeline_intent,
    },
    presets::{BUILTIN_PRESETS, Preset, apply_preset as core_apply_preset, detect_active_preset},
    registry::{
        BlockKind, Kind, PresetScope, RAW_BLOCK_REGISTRY, REGISTRY, Surface, Tab, Tier, When,
    },
    toml::{LmbDoc, LmbValue, migrate_in_place, parse_tolerant_bool},
};
use serde::{Deserialize, Serialize};

use crate::hardware::Hardware;

static LMB_IO_LOCK: Mutex<()> = Mutex::new(());
static SAVE_SEQ: AtomicU64 = AtomicU64::new(1);

const SAVE_RENAME_ATTEMPTS: usize = 5;
const LEGACY_TITLE_ID: &str = "7952987A";
const ULTRA_LOW_6GB_ID: &str = "ultra_low_6gb";
const EXP_CRISP_RT_ID: &str = "exp_crisp_rt";
const EXP_RAY_RECON_ID: &str = "exp_ray_recon";
const ULTRA_LOW_6GB_QUALITY_STR_KEYS: &[(&str, &str, &str)] = &[
    ("meta", "console", "series-s"),
    ("graphics", "upscaler_mode", "balanced"),
    ("graphics", "dlss_preset", "m"),
    ("graphics", "sharpening", "0.1"),
    ("graphics", "sharpen_mode", "cas"),
    ("graphics", "fg_multiplier", "off"),
    ("graphics", "texture_detail", "1 level down"),
    ("graphics", "texture_bias", "auto"),
    ("graphics", "vram_limit", "85"),
    ("graphics", "low_memory", "on"),
    ("graphics", "lod_scale", "0.75"),
    ("graphics", "ped_density", "0.5"),
    ("graphics", "vehicle_density", "0.5"),
    ("graphics", "directional_shadow_quality", "medium"),
    ("graphics", "local_shadow_quality", "low"),
    ("graphics", "soft_shadows", "medium"),
    ("graphics", "volumetrics_quality", "low"),
    ("graphics", "reflection_quality", "medium"),
    ("graphics", "water_quality", "low"),
    ("graphics", "rt_ultra", "off"),
];
const ULTRA_LOW_6GB_QUALITY_BOOL_KEYS: &[(&str, &str, bool)] = &[
    ("graphics", "aniso_16", true),
    ("graphics", "hair_tile_shadows", false),
    ("graphics", "tree_tessellation", false),
    ("graphics", "rt_gi_ultra", false),
];
const ULTRA_LOW_6GB_STREAM_BUDGET: i64 = 2880;
const ULTRA_LOW_6GB_VIEW_DISTANCE: f64 = 1.0;
const ULTRA_LOW_6GB_RAW_STR_KEYS: &[(&str, &str)] = &[
    ("global_illumination_quality", "medium"),
    ("lighting_quality", "medium"),
    ("ambient_lighting_quality", "medium"),
    ("mirror_quality", "low"),
    ("particle_quality", "low"),
    ("subsurface_scatter_quality", "medium"),
    ("tessellation", "low"),
    ("texture_quality", "high"),
    ("ped_max_texture_quality", "high"),
    ("ped_prop_max_texture_quality", "medium"),
    ("vehicle_max_texture_quality", "high"),
    ("weapon_max_texture_quality", "high"),
    ("texture_streaming_quality", "medium"),
    ("max_tex_upgrades_per_frame", "5"),
    ("bvh_quality", "low"),
    ("rt_directional_shadows", "low"),
    ("rt_local_shadows", "low"),
    ("small_cull_threshold", "2"),
    ("grass_lod", "0.75"),
    ("vehicle_hd_count", "2"),
    ("decoration_resolution_shift", "1"),
    ("hair_gpu_memory_budget", "medium"),
    ("hair_simulation_quality", "medium"),
    ("volumetrics_lighting_quality", "low"),
    ("volumetrics_raymarch_quality", "low"),
    ("shadow_grass_shadows", "low"),
    ("shadow_alpha_shadow_quality", "medium"),
    ("directional_screen_space_shadow_quality", "1"),
    ("water_reflection_res_x", "512"),
    ("water_reflection_res_y", "256"),
    ("deepsurface_quality", "medium"),
    ("decal_quality", "medium"),
    ("pom_quality", "medium"),
    ("timecycle_quality", "medium"),
    ("ssro_sample_count", "2"),
];
const ULTRA_LOW_6GB_RAW_BOOL_KEYS: &[(&str, bool)] = &[
    ("async_compute_enabled", false),
    ("rt_lod_light_shadows", false),
    ("rt_dynamic_shadows", false),
    ("volumetrics_raymarch_resolution_unclamped", false),
    ("shadow_long_shadows", false),
    ("shadow_particle_shadows", false),
    ("shadow_alpha_tinted_shadows", false),
    ("water_reflection_ssr", true),
    ("map_msaa", false),
    ("vrs_enabled", false),
];
const LOW_RAM_LIMIT_MIB: u64 = 16_384;

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LmbPresetDto {
    pub id: String,
    pub label: String,
    pub console: String,
    pub description: String,
    pub recommended: bool,
    pub manual_opt_in: bool,
    pub experimental: bool,
    pub min_vram_gb: f32,
    pub recommended_vram_gb: f32,
    pub tier_id: &'static str,
}

fn preset_vram_tier(id: &str) -> (f32, f32, &'static str) {
    match id {
        ULTRA_LOW_6GB_ID => (4.0, 6.0, "ultra_low"),
        "low_spec_8gb" => (6.0, 8.0, "low_spec"),
        "series_s" => (8.0, 10.5, "console_s"),
        "series_x" => (10.0, 12.0, "console_x"),
        "ps5_pro" => (12.0, 16.0, "enthusiast"),
        "high_end_pc" => (16.0, 24.0, "flagship"),
        EXP_CRISP_RT_ID => (6.0, 8.0, EXP_CRISP_RT_ID),
        EXP_RAY_RECON_ID => (8.0, 10.0, EXP_RAY_RECON_ID),
        _ => (0.0, 0.0, "custom"),
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LmbChoiceDto {
    pub value: String,
    pub label: String,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LmbSettingMetaDto {
    pub id: String,
    pub section: String,
    pub key: String,
    pub label: String,
    pub tab: String,
    pub tier: String,
    pub when: String,
    pub surface: String,
    pub preset_scope: String,
    pub kind: String,
    pub default_value: String,
    pub choices: Vec<LmbChoiceDto>,
    pub min: Option<i64>,
    pub max: Option<i64>,
    pub step: Option<i64>,
    pub unit: Option<String>,
    pub float_values: Option<Vec<f64>>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LmbRawKeyMetaDto {
    pub key: String,
    pub label: String,
    pub offset: usize,
    pub kind: String,
    pub when: String,
    pub choices: Vec<LmbChoiceDto>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LmbFeatureTruthDto {
    pub requested: String,
    pub effective: String,
    pub status: String,
    pub detail: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LmbPipelineEffectiveDto {
    pub upscaler: LmbFeatureTruthDto,
    pub ray_reconstruction: LmbFeatureTruthDto,
    pub frame_gen: LmbFeatureTruthDto,
    pub mfg_unlocker: LmbFeatureTruthDto,
    pub dlss5_nr: LmbFeatureTruthDto,
    pub latency: LmbFeatureTruthDto,
    pub frame_warp: LmbFeatureTruthDto,
    pub hdr: LmbFeatureTruthDto,
    pub fg_backend: String,
    pub fg_multiplier: String,
    pub beer_rr_requested: bool,
    pub beer_rr_active: bool,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LmbValuePatch {
    pub section: String,
    pub key: String,
    /// Stringified value (`"on"`, `"off"`, `"2x"`, `"1920x1080"`, `"42"`, etc.).
    /// `None` removes the key (reverting to default / inherited preset).
    pub value: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LmbLockStatusDto {
    pub locked: bool,
    pub reason: Option<String>,
    pub pid: Option<u32>,
    pub image_hint: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LmbStateDto {
    pub path: String,
    pub exists: bool,
    pub active_preset: String,
    pub recommended_preset: String,
    pub effective_console: String,
    pub low_memory_active: bool,
    pub total_ram_mib: u64,
    pub lock: LmbLockStatusDto,
    pub presets: Vec<LmbPresetDto>,
    pub settings: Vec<LmbSettingMetaDto>,
    pub raw_keys: Vec<LmbRawKeyMetaDto>,
    pub values: BTreeMap<String, String>,
    pub pipeline: LmbPipelineEffectiveDto,
}

fn lock_io() -> std::sync::MutexGuard<'static, ()> {
    LMB_IO_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

pub fn lmb_toml_path(port_root: &Path) -> PathBuf {
    port_root.join("lmb.toml")
}

pub fn load_doc(port_root: &Path) -> Result<LmbDoc> {
    let path = lmb_toml_path(port_root);
    if !path.is_file() {
        return Ok(LmbDoc::new());
    }
    let text = fs::read_to_string(&path)
        .with_context(|| format!("read {}", path.display()))?;
    let mut doc = LmbDoc::parse(&text);
    migrate_in_place(&mut doc);
    Ok(doc)
}

fn save_doc_atomic(path: &Path, doc: &LmbDoc) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("create parent dir {}", parent.display()))?;
    }
    let payload = doc.to_toml();
    let seq = SAVE_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_name = format!(
        "{}.tmp.{}.{}",
        path.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("lmb.toml"),
        std::process::id(),
        seq
    );
    let tmp_path = path.with_file_name(tmp_name);

    let write_res = (|| -> Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&tmp_path)
            .with_context(|| format!("create temp file {}", tmp_path.display()))?;
        file.write_all(payload.as_bytes())
            .with_context(|| format!("write temp file {}", tmp_path.display()))?;
        file.sync_all()
            .with_context(|| format!("sync temp file {}", tmp_path.display()))?;
        Ok(())
    })();

    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }

    let mut last_err = None;
    for attempt in 0..SAVE_RENAME_ATTEMPTS {
        match fs::rename(&tmp_path, path) {
            Ok(()) => return Ok(()),
            Err(err) => {
                last_err = Some(err);
                if attempt + 1 < SAVE_RENAME_ATTEMPTS {
                    std::thread::sleep(Duration::from_millis(20 * (attempt as u64 + 1)));
                }
            }
        }
    }

    let _ = fs::remove_file(&tmp_path);
    Err(anyhow!(
        "failed to atomically replace {} after {SAVE_RENAME_ATTEMPTS} attempts: {}",
        path.display(),
        last_err
            .map(|e| e.to_string())
            .unwrap_or_else(|| "unknown error".into())
    ))
}

pub fn is_live_engine_process_name(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    if lower.starts_with("dukkangameslauncher") || lower.starts_with("larp-launcher") {
        return false;
    }
    lower.ends_with(".exe")
        && (lower.starts_with("dukkangamesengine") || lower.starts_with("larp"))
}

#[cfg(windows)]
fn is_live_engine_pid(pid: u32) -> bool {
    use windows::Win32::{
        Foundation::CloseHandle,
        System::Threading::{
            OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
            QueryFullProcessImageNameW,
        },
    };
    use windows::core::PWSTR;

    if pid == 0 {
        return false;
    }
    // SAFETY: Handle is checked for errors and always closed before returning.
    unsafe {
        let Ok(handle) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return false;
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
        if !ok || len == 0 {
            return false;
        }
        let full = String::from_utf16_lossy(&buf[..len as usize]);
        let file_name = Path::new(&full)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("");
        is_live_engine_process_name(file_name)
    }
}

#[cfg(not(windows))]
fn is_live_engine_pid(_pid: u32) -> bool {
    false
}

pub fn probe_lmb_lock(port_root: &Path, is_engine_running: bool) -> LmbLockStatusDto {
    if is_engine_running {
        return LmbLockStatusDto {
            locked: true,
            reason: Some("Game engine is currently running".into()),
            pid: None,
            image_hint: None,
        };
    }

    let marker_path = lock_path(&lmb_toml_path(port_root));
    let Ok(text) = fs::read_to_string(&marker_path) else {
        return LmbLockStatusDto {
            locked: false,
            reason: None,
            pid: None,
            image_hint: None,
        };
    };

    match classify_marker(&text, |pid, _started_unix| is_live_engine_pid(pid)) {
        LockProbe::Free | LockProbe::Stale(_) => LmbLockStatusDto {
            locked: false,
            reason: None,
            pid: None,
            image_hint: None,
        },
        LockProbe::Held(LockMarker {
            pid, image_hint, ..
        }) => LmbLockStatusDto {
            locked: true,
            reason: Some(format!("Settings locked by running engine (PID {pid})")),
            pid: Some(pid),
            image_hint: (!image_hint.is_empty()).then_some(image_hint),
        },
    }
}

pub fn total_ram_mib() -> u64 {
    #[cfg(windows)]
    {
        use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
        let mut status = MEMORYSTATUSEX {
            dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
            ..Default::default()
        };
        // SAFETY: `dwLength` is initialized to the exact struct size.
        if unsafe { GlobalMemoryStatusEx(&mut status) }.is_ok() {
            return status.ullTotalPhys / (1024 * 1024);
        }
    }
    0
}

fn default_upscaler_for_hw(hw: &Hardware) -> &'static str {
    let arch_lower = hw.arch.to_ascii_lowercase();
    let gpu_lower = hw.gpu.as_deref().unwrap_or("").to_ascii_lowercase();
    if hw.vendor_id == Some(0x10de)
        || matches!(
            arch_lower.as_str(),
            "turing" | "ampere" | "ada" | "blackwell"
        )
        || gpu_lower.contains("nvidia")
        || gpu_lower.contains("geforce")
        || gpu_lower.contains("rtx")
        || gpu_lower.contains("gtx")
    {
        "dlss"
    } else if hw.vendor_id == Some(0x8086)
        || arch_lower == "arc"
        || gpu_lower.contains("intel")
        || gpu_lower.contains("arc")
    {
        "xess"
    } else if hw.vendor_id == Some(0x1002)
        || matches!(arch_lower.as_str(), "rdna2" | "rdna3" | "rdna4")
        || gpu_lower.contains("radeon")
        || gpu_lower.contains("amd")
    {
        "fsr"
    } else {
        "dlss"
    }
}

fn default_fg_backend_for_hw(hw: &Hardware) -> &'static str {
    let arch_lower = hw.arch.to_ascii_lowercase();
    match arch_lower.as_str() {
        "turing" | "ampere" => "xess",
        "ada" | "blackwell" => "auto", // resolves to dlss_streamline/dlss_ngx via pipeline.rs
        _ => {
            let gpu_lower = hw.gpu.as_deref().unwrap_or("").to_ascii_lowercase();
            if hw.vendor_id == Some(0x1002)
                || gpu_lower.contains("radeon")
                || gpu_lower.contains("amd")
            {
                "fsr"
            } else if hw.vendor_id == Some(0x8086)
                || gpu_lower.contains("intel")
                || gpu_lower.contains("arc")
            {
                "xess"
            } else {
                "auto"
            }
        }
    }
}

pub fn recommend_preset(hw: &Hardware) -> &'static str {
    let vram_mib = hw.vram_bytes.unwrap_or(0) / (1024 * 1024);
    let arch_lower = hw.arch.to_ascii_lowercase();
    let is_rtx_40_or_50 = matches!(arch_lower.as_str(), "ada" | "blackwell");

    if hw.vram_bytes.is_some() && vram_mib < 7_168 {
        ULTRA_LOW_6GB_ID
    } else if vram_mib < 10_752 || hw.logical_cores < 12 {
        "low_spec_8gb"
    } else if vram_mib >= 15_872 && is_rtx_40_or_50 {
        "ps5_pro"
    } else if vram_mib >= 11_776 {
        "series_x"
    } else if vram_mib >= 10_752 {
        "series_s"
    } else {
        "low_spec_8gb"
    }
}

pub fn effective_console_for_doc(doc: &LmbDoc) -> String {
    doc.get("meta", "console")
        .and_then(LmbValue::as_str)
        .filter(|s| matches!(*s, "series-x" | "series-s"))
        .unwrap_or("series-x")
        .to_owned()
}

pub fn is_low_memory_for_ram(doc: &LmbDoc, ram_mib: u64) -> bool {
    let token = doc
        .get("graphics", "low_memory")
        .and_then(LmbValue::scalar_text)
        .unwrap_or_else(|| "auto".into())
        .trim()
        .to_ascii_lowercase();
    match token.as_str() {
        "on" | "true" | "1" | "yes" => true,
        "off" | "false" | "0" | "no" => false,
        _ => (1..=16_384).contains(&ram_mib),
    }
}

pub fn beer_rr_requested(doc: &LmbDoc) -> bool {
    doc.get("graphics", "rr_raw")
        .and_then(LmbValue::as_bool)
        .unwrap_or(false)
}

pub fn beer_rr_active(doc: &LmbDoc, effective: &EffectivePipeline) -> bool {
    beer_rr_requested(doc) && effective.ray_reconstruction.effective == "on"
}

fn find_builtin_preset(name: &str) -> Option<&'static Preset> {
    BUILTIN_PRESETS.iter().find(|p| p.name == name)
}

fn scalar_matches_def(kind: Kind, actual: &str, expected: &str, default_val: &str) -> bool {
    let act = if actual.trim().eq_ignore_ascii_case("default") {
        default_val
    } else {
        actual.trim()
    };
    let exp = if expected.trim().eq_ignore_ascii_case("default") {
        default_val
    } else {
        expected.trim()
    };
    match kind {
        Kind::Bool => match (parse_tolerant_bool(act), parse_tolerant_bool(exp)) {
            (Some(a), Some(b)) => a == b,
            _ => act.eq_ignore_ascii_case(exp),
        },
        Kind::FloatStep { .. } => match (act.parse::<f64>(), exp.parse::<f64>()) {
            (Ok(a), Ok(b)) => (a - b).abs() < 1e-6,
            _ => act.eq_ignore_ascii_case(exp),
        },
        Kind::IntRange { .. } => match (act.parse::<i64>(), exp.parse::<i64>()) {
            (Ok(a), Ok(b)) => a == b,
            _ => act.eq_ignore_ascii_case(exp),
        },
        Kind::Enum(_) | Kind::Text => act.eq_ignore_ascii_case(exp),
    }
}

fn matches_ultra_low_6gb(doc: &LmbDoc, hw: &Hardware) -> bool {
    let expected_raw_count =
        ULTRA_LOW_6GB_RAW_STR_KEYS.len() + ULTRA_LOW_6GB_RAW_BOOL_KEYS.len();
    let actual_raw: Vec<(&str, &LmbValue)> = doc.section("raw_block").collect();
    if actual_raw.len() != expected_raw_count {
        return false;
    }
    for (key, expected) in ULTRA_LOW_6GB_RAW_BOOL_KEYS {
        let Some(actual) = doc.get("raw_block", key).and_then(LmbValue::scalar_text) else {
            return false;
        };
        if parse_tolerant_bool(&actual) != Some(*expected) {
            return false;
        }
    }
    for (key, expected) in ULTRA_LOW_6GB_RAW_STR_KEYS {
        let Some(actual) = doc.get("raw_block", key).and_then(LmbValue::scalar_text) else {
            return false;
        };
        let Some(def) = RAW_BLOCK_REGISTRY.iter().find(|r| r.key == *key) else {
            return false;
        };
        let matches = match def.kind {
            BlockKind::Bool => parse_tolerant_bool(&actual) == parse_tolerant_bool(expected),
            BlockKind::F32 => match (actual.trim().parse::<f64>(), expected.parse::<f64>()) {
                (Ok(a), Ok(b)) => (a - b).abs() < 1e-6,
                _ => actual.trim().eq_ignore_ascii_case(expected),
            },
            _ => actual.trim().eq_ignore_ascii_case(expected),
        };
        if !matches {
            return false;
        }
    }
    let upscaler = default_upscaler_for_hw(hw);
    let fg_backend = default_fg_backend_for_hw(hw);
    let expected_override = |section: &str, key: &str| -> Option<&'static str> {
        if section == "graphics" && key == "upscaler" {
            return Some(upscaler);
        }
        if section == "graphics" && key == "fg_backend" {
            return Some(fg_backend);
        }
        if section == "graphics" && key == "stream_budget" {
            return Some("2880");
        }
        if section == "graphics" && key == "view_distance" {
            return Some("1");
        }
        if let Some((_, _, v)) = ULTRA_LOW_6GB_QUALITY_STR_KEYS
            .iter()
            .find(|(s, k, _)| *s == section && *k == key)
        {
            return Some(*v);
        }
        ULTRA_LOW_6GB_QUALITY_BOOL_KEYS
            .iter()
            .find(|(s, k, _)| *s == section && *k == key)
            .map(|(_, _, v)| if *v { "true" } else { "false" })
    };
    REGISTRY
        .iter()
        .filter(|def| def.preset_scope == PresetScope::Quality)
        .all(|def| {
            let expected = expected_override(def.section, def.key).unwrap_or(def.default);
            match doc.get(def.section, def.key).and_then(LmbValue::scalar_text) {
                None => scalar_matches_def(def.kind, def.default, expected, def.default),
                Some(actual) => scalar_matches_def(def.kind, &actual, expected, def.default),
            }
        })
}

fn normalize_low_spec_8gb_for_ram(doc: &LmbDoc, ram_mib: u64) -> Option<LmbDoc> {
    if ram_mib <= LOW_RAM_LIMIT_MIB {
        return None;
    }
    let low_mem = doc
        .get("graphics", "low_memory")
        .and_then(LmbValue::scalar_text)
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("auto"));
    if !low_mem {
        return None;
    }
    let mut normalized = doc.clone();
    normalized.set("graphics", "low_memory", "on");
    Some(normalized)
}

fn matches_exp_fg_backend(doc: &LmbDoc, hw_fg: &str) -> bool {
    let actual = doc
        .get("graphics", "fg_backend")
        .and_then(LmbValue::scalar_text)
        .unwrap_or_else(|| "auto".into());
    let actual_trimmed = actual.trim();
    if actual_trimmed.eq_ignore_ascii_case("mvfg") {
        return false;
    }
    let safe_hw_fg = if hw_fg.eq_ignore_ascii_case("mvfg") {
        "auto"
    } else {
        hw_fg
    };
    actual_trimmed.eq_ignore_ascii_case(safe_hw_fg) || actual_trimmed.eq_ignore_ascii_case("auto")
}

fn normalize_experimental_to_low_spec_8gb(
    doc: &LmbDoc,
    preset_id: &str,
    hw: &Hardware,
    ram_mib: u64,
) -> bool {
    let hw_fg = default_fg_backend_for_hw(hw);
    if !matches_exp_fg_backend(doc, hw_fg) {
        return false;
    }

    let get_text = |section: &str, key: &str| {
        doc.get(section, key)
            .and_then(LmbValue::scalar_text)
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase()
    };

    let mut normalized = doc.clone();
    match preset_id {
        EXP_CRISP_RT_ID => {
            let expected_up = default_upscaler_for_hw(hw);
            let actual_up = get_text("graphics", "upscaler");
            if !actual_up.eq_ignore_ascii_case(expected_up) {
                return false;
            }
            if get_text("graphics", "rt_ultra") != "crisp" {
                return false;
            }
            let expected_dlss_preset = if expected_up == "dlss" { "k" } else { "default" };
            let actual_dlss_preset = doc
                .get("graphics", "dlss_preset")
                .and_then(LmbValue::scalar_text)
                .unwrap_or_else(|| "default".into());
            if !actual_dlss_preset.trim().eq_ignore_ascii_case(expected_dlss_preset) {
                return false;
            }
            let rr_is_false = match doc.get("graphics", "ray_reconstruction").and_then(LmbValue::scalar_text) {
                None => true,
                Some(v) => parse_tolerant_bool(&v) == Some(false),
            };
            if !rr_is_false {
                return false;
            }
            let rr_raw_is_false = match doc.get("graphics", "rr_raw").and_then(LmbValue::scalar_text) {
                None => true,
                Some(v) => parse_tolerant_bool(&v) == Some(false),
            };
            if !rr_raw_is_false {
                return false;
            }

            let sharp_is_03 = doc
                .get("graphics", "sharpening")
                .and_then(LmbValue::scalar_text)
                .and_then(|v| v.trim().parse::<f64>().ok())
                .is_some_and(|v| (v - 0.3).abs() < 1e-6);
            if !sharp_is_03 {
                return false;
            }
            if get_text("graphics", "fg_multiplier") != "2x" {
                return false;
            }
            normalized.set("graphics", "upscaler", "dlss");
            normalized.set("graphics", "rt_ultra", "off");
            normalized.set("graphics", "dlss_preset", "m");
            normalized.set("graphics", "sharpening", "0.1");
            normalized.set("graphics", "fg_multiplier", "off");
            normalized.set("graphics", "ray_reconstruction", LmbValue::Bool(false));
            normalized.remove("graphics", "rr_raw");
            normalized.set("graphics", "fg_backend", "auto");
        }
        EXP_RAY_RECON_ID => {
            if get_text("graphics", "upscaler") != "dlss" {
                return false;
            }
            if get_text("graphics", "fg_multiplier") != "2x" {
                return false;
            }
            let rr = doc
                .get("graphics", "ray_reconstruction")
                .and_then(LmbValue::scalar_text)
                .and_then(|v| parse_tolerant_bool(&v))
                .unwrap_or(false);
            let rr_raw = doc
                .get("graphics", "rr_raw")
                .and_then(LmbValue::scalar_text)
                .and_then(|v| parse_tolerant_bool(&v))
                .unwrap_or(false);
            if !(rr && rr_raw) {
                return false;
            }
            if get_text("graphics", "rt_ultra") != "crisp" {
                return false;
            }
            let rr_mode = doc
                .get("graphics", "rr_mode")
                .and_then(LmbValue::scalar_text)
                .unwrap_or_else(|| "default".into());
            if !rr_mode.trim().eq_ignore_ascii_case("default") {
                return false;
            }
            let dlss_preset = doc
                .get("graphics", "dlss_preset")
                .and_then(LmbValue::scalar_text)
                .unwrap_or_else(|| "default".into());
            if !dlss_preset.trim().eq_ignore_ascii_case("default") {
                return false;
            }

            normalized.set("graphics", "ray_reconstruction", LmbValue::Bool(false));
            normalized.remove("graphics", "rr_raw");
            normalized.set("graphics", "rt_ultra", "off");
            normalized.set("graphics", "rr_mode", "default");
            normalized.set("graphics", "dlss_preset", "m");
            normalized.set("graphics", "fg_multiplier", "off");
            normalized.set("graphics", "fg_backend", "auto");
        }
        _ => return false,
    }

    if let Some(normalized_low) = normalize_low_spec_8gb_for_ram(&normalized, ram_mib)
        && detect_active_preset(&normalized_low, BUILTIN_PRESETS.as_slice()) == "low_spec_8gb"
    {
        return true;
    }
    detect_active_preset(&normalized, BUILTIN_PRESETS.as_slice()) == "low_spec_8gb"
}

fn detect_active_preset_with_overlay(doc: &LmbDoc, hw: &Hardware) -> &'static str {
    detect_active_preset_with_overlay_for_ram(doc, hw, total_ram_mib())
}

fn detect_active_preset_with_overlay_for_ram(
    doc: &LmbDoc,
    hw: &Hardware,
    ram_mib: u64,
) -> &'static str {
    if matches_ultra_low_6gb(doc, hw) {
        return ULTRA_LOW_6GB_ID;
    }
    if normalize_experimental_to_low_spec_8gb(doc, EXP_CRISP_RT_ID, hw, ram_mib) {
        return EXP_CRISP_RT_ID;
    }
    if normalize_experimental_to_low_spec_8gb(doc, EXP_RAY_RECON_ID, hw, ram_mib) {
        return EXP_RAY_RECON_ID;
    }
    let direct = detect_active_preset(doc, BUILTIN_PRESETS.as_slice());
    if direct != "Custom" {
        return direct;
    }
    let hw_fg = default_fg_backend_for_hw(hw);
    let mut candidate_doc = doc.clone();
    let mut changed = false;
    if matches!(hw_fg, "xess" | "fsr")
        && candidate_doc
            .get("graphics", "fg_backend")
            .and_then(LmbValue::scalar_text)
            .is_some_and(|v| v.trim().eq_ignore_ascii_case(hw_fg))
    {
        candidate_doc.set("graphics", "fg_backend", "auto");
        changed = true;
    }
    if changed {
        let candidate = detect_active_preset(&candidate_doc, BUILTIN_PRESETS.as_slice());
        if let Some(preset) = find_builtin_preset(candidate) {
            let preset_fg_mult = preset
                .settings
                .get("graphics", "fg_multiplier")
                .and_then(LmbValue::scalar_text)
                .unwrap_or_else(|| "off".into());
            if !preset_fg_mult.trim().eq_ignore_ascii_case("off") {
                return candidate;
            }
        }
    }
    if let Some(normalized_low) = normalize_low_spec_8gb_for_ram(&candidate_doc, ram_mib)
        && detect_active_preset(&normalized_low, BUILTIN_PRESETS.as_slice()) == "low_spec_8gb"
    {
        return "low_spec_8gb";
    }
    if let Some(normalized_low) = normalize_low_spec_8gb_for_ram(doc, ram_mib)
        && detect_active_preset(&normalized_low, BUILTIN_PRESETS.as_slice()) == "low_spec_8gb"
    {
        return "low_spec_8gb";
    }
    "custom"
}

fn apply_preset_to_doc(doc: &mut LmbDoc, preset_id: &str, hw: &Hardware) -> Result<()> {
    apply_preset_to_doc_for_ram(doc, preset_id, hw, total_ram_mib())
}

fn apply_preset_to_doc_for_ram(
    doc: &mut LmbDoc,
    preset_id: &str,
    hw: &Hardware,
    ram_mib: u64,
) -> Result<()> {
    if preset_id == ULTRA_LOW_6GB_ID {
        migrate_in_place(doc);
        for def in REGISTRY
            .iter()
            .filter(|def| def.preset_scope == PresetScope::Quality)
        {
            doc.remove(def.section, def.key);
        }
        let raw_keys: Vec<String> = doc
            .section("raw_block")
            .map(|(k, _)| k.to_owned())
            .collect();
        for key in raw_keys {
            doc.remove("raw_block", &key);
        }
        doc.remove_empty_section("raw_block");
        for (section, key, value) in ULTRA_LOW_6GB_QUALITY_STR_KEYS {
            doc.set(section, key, *value);
        }
        for (section, key, value) in ULTRA_LOW_6GB_QUALITY_BOOL_KEYS {
            doc.set(section, key, LmbValue::Bool(*value));
        }
        doc.set(
            "graphics",
            "stream_budget",
            LmbValue::Int(ULTRA_LOW_6GB_STREAM_BUDGET),
        );
        doc.set(
            "graphics",
            "view_distance",
            LmbValue::Float(ULTRA_LOW_6GB_VIEW_DISTANCE),
        );
        doc.set("graphics", "upscaler", default_upscaler_for_hw(hw));
        doc.set("graphics", "fg_backend", default_fg_backend_for_hw(hw));
        for (key, value) in ULTRA_LOW_6GB_RAW_STR_KEYS {
            doc.set("raw_block", key, *value);
        }
        for (key, value) in ULTRA_LOW_6GB_RAW_BOOL_KEYS {
            doc.set("raw_block", key, LmbValue::Bool(*value));
        }

        // Stamped UserPersonal / non-Quality defaults for 6 GB preset (editable without losing badge).
        doc.set("meta", "profile", "custom");
        doc.set("display", "frame_rate", LmbValue::Int(40));
        doc.set("graphics", "motion_blur", LmbValue::Bool(false));
        doc.set("graphics", "depth_of_field", LmbValue::Bool(false));
        doc.set("graphics", "vignette", LmbValue::Bool(false));
        doc.set("graphics", "aim_vignette", LmbValue::Bool(false));
        if doc.get("ui", "perf_overlay").is_none() {
            doc.set("ui", "perf_overlay", "mini");
        }
        if doc.get("ui", "boot_hint").is_none() {
            doc.set("ui", "boot_hint", LmbValue::Bool(true));
        }
        if doc.get("ui", "pad_chord").is_none() {
            doc.set("ui", "pad_chord", LmbValue::Bool(true));
        }
    } else if preset_id == EXP_CRISP_RT_ID || preset_id == EXP_RAY_RECON_ID {
        let base_preset = find_builtin_preset("low_spec_8gb")
            .ok_or_else(|| anyhow!("missing builtin preset 'low_spec_8gb'"))?;
        core_apply_preset(doc, base_preset);
        if ram_mib > LOW_RAM_LIMIT_MIB {
            doc.set("graphics", "low_memory", "auto");
        }
        doc.set("graphics", "vram_limit", "85");
        let hw_fg = default_fg_backend_for_hw(hw);
        let safe_fg = if hw_fg.eq_ignore_ascii_case("mvfg") {
            "auto"
        } else {
            hw_fg
        };
        doc.set("graphics", "fg_backend", safe_fg);
        doc.set("graphics", "fg_multiplier", "2x");

        if preset_id == EXP_CRISP_RT_ID {
            let upscaler = default_upscaler_for_hw(hw);
            doc.set("graphics", "upscaler", upscaler);
            doc.set("graphics", "rt_ultra", "crisp");
            doc.set("graphics", "rr_mode", "default");
            doc.set("graphics", "sharpening", "0.3");
            doc.set(
                "graphics",
                "dlss_preset",
                if upscaler == "dlss" { "k" } else { "default" },
            );
            doc.set("graphics", "ray_reconstruction", LmbValue::Bool(false));
            doc.set("graphics", "rr_raw", LmbValue::Bool(false));
        } else {
            doc.set("graphics", "upscaler", "dlss");
            doc.set("graphics", "ray_reconstruction", LmbValue::Bool(true));
            doc.set("graphics", "rr_raw", LmbValue::Bool(true));
            doc.set("graphics", "rt_ultra", "crisp");
            doc.set("graphics", "rr_mode", "default");
            doc.set("graphics", "dlss_preset", "default");
        }
    } else {
        let preset = find_builtin_preset(preset_id)
            .ok_or_else(|| anyhow!("unknown preset '{preset_id}'"))?;
        core_apply_preset(doc, preset);
        if preset_id == "low_spec_8gb" && ram_mib > LOW_RAM_LIMIT_MIB {
            // Keep vram_limit="85" and stream_budget=3600 on 8 GB VRAM (stream_budget=0
            // causes 94% critical VRAM trims), while relaxing low_memory on >16 GiB RAM systems.
            doc.set("graphics", "low_memory", "auto");
        }
        let hw_fg = default_fg_backend_for_hw(hw);
        if matches!(hw_fg, "xess" | "fsr") {
            let preset_fg_mult = preset
                .settings
                .get("graphics", "fg_multiplier")
                .and_then(LmbValue::scalar_text)
                .unwrap_or_else(|| "off".into());
            if !preset_fg_mult.trim().eq_ignore_ascii_case("off") {
                doc.set("graphics", "fg_backend", hw_fg);
            }
        }
    }
    Ok(())
}

fn tab_token(tab: Tab) -> &'static str {
    match tab {
        Tab::Graphics => "graphics",
        Tab::DisplayHdr => "displayHdr",
        Tab::Controls => "controls",
        Tab::OverlayHud => "overlayHud",
        Tab::Experimental => "experimental",
        Tab::PreLaunch => "preLaunch",
    }
}

fn tier_token(tier: Tier) -> &'static str {
    match tier {
        Tier::Standard => "standard",
        Tier::Experimental => "experimental",
        Tier::RawBlock => "rawBlock",
    }
}

fn when_token(when: When) -> &'static str {
    match when {
        When::Live => "live",
        When::FrameReset => "frameReset",
        When::Restart => "restart",
    }
}

fn surface_token(surface: Surface) -> &'static str {
    match surface {
        Surface::Both => "both",
        Surface::LauncherOnly => "launcherOnly",
    }
}

fn scope_token(scope: PresetScope) -> &'static str {
    match scope {
        PresetScope::Quality => "quality",
        PresetScope::UserPersonal => "userPersonal",
    }
}

fn block_kind_token(kind: BlockKind) -> &'static str {
    match kind {
        BlockKind::Bool => "bool",
        BlockKind::U32 => "u32",
        BlockKind::I32 => "i32",
        BlockKind::F32 => "f32",
        BlockKind::Resolution => "resolution",
    }
}

fn preset_label(name: &str) -> String {
    match name {
        ULTRA_LOW_6GB_ID => "Ultra Low-Spec 6 GB".into(),
        "low_spec_8gb" => "Low Spec (8 GB)".into(),
        "series_s" => "Xbox Series S".into(),
        "series_x" => "Xbox Series X".into(),
        "ps5_pro" => "PS5 Pro".into(),
        "high_end_pc" => "High-End PC".into(),
        EXP_CRISP_RT_ID => "Crisp RT · 8 GB".into(),
        EXP_RAY_RECON_ID => "Ray Reconstruction · RTX".into(),
        other => other.replace('_', " "),
    }
}

fn preset_description(name: &str) -> String {
    match name {
        ULTRA_LOW_6GB_ID => "Maximum VRAM savings tuned for 6 GB VRAM GPUs.".into(),
        "low_spec_8gb" => "Balanced visuals tuned for 8 GB VRAM GPUs and lower-core CPUs.".into(),
        "series_s" => "Series S baseline console profile with balanced upscaling.".into(),
        "series_x" => "Series X baseline console profile with quality upscaling.".into(),
        "ps5_pro" => "Enhanced ray tracing and Beer RR profile for 16 GB+ RTX 40/50 GPUs.".into(),
        "high_end_pc" => "Maximum quality manual opt-in profile for flagship systems.".into(),
        EXP_CRISP_RT_ID => "Faster RTGI/shadow denoiser + DLSS Preset K to reduce dark silhouette halos (~2–5% GPU cost).".into(),
        EXP_RAY_RECON_ID => "NVIDIA AI denoiser for the cleanest RTGI & shadows (RTX 8 GB+, ~10–18% GPU, +300–500 MiB VRAM).".into(),
        _ => String::new(),
    }
}

fn truth_dto(truth: &FeatureTruth) -> LmbFeatureTruthDto {
    let (status, detail) = match &truth.status {
        FeatureStatus::Active => ("active".into(), None),
        FeatureStatus::Off => ("off".into(), None),
        FeatureStatus::Adjusted { reason } => ("adjusted".into(), Some(reason.clone())),
        FeatureStatus::Blocked { reason, .. } => ("blocked".into(), Some(reason.clone())),
        FeatureStatus::OverriddenByEnv { env_var } => (
            "overridden".into(),
            Some(format!("Overridden by {env_var}")),
        ),
    };
    LmbFeatureTruthDto {
        requested: truth.requested.clone(),
        effective: truth.effective.clone(),
        status,
        detail,
    }
}

fn nvidia_arch_from_hw(hw: &Hardware) -> Option<NvidiaArch> {
    match hw.arch.to_ascii_lowercase().as_str() {
        "blackwell" => Some(NvidiaArch::Blackwell50),
        "ada" => Some(NvidiaArch::Ada40),
        "ampere" => Some(NvidiaArch::Ampere30),
        "turing" => Some(NvidiaArch::Turing20),
        _ => None,
    }
}

fn compute_pipeline_dto(port_root: &Path, doc: &LmbDoc, hw: &Hardware) -> LmbPipelineEffectiveDto {
    let dlls = probe_install_dlls_with_overrides(port_root, None, None, None);
    let raw = RawHardwareProbe {
        vendor_id: hw.vendor_id,
        nvidia_arch: nvidia_arch_from_hw(hw),
        vram_mib: (hw.vram_bytes.unwrap_or(0) / (1024 * 1024)) as u32,
        hags_registry_value: None,
        is_windows_11_or_newer: hw.os.contains("Windows 11"),
        dlls,
        hdr_capable: None,
        vrr_capable: None,
        refresh_hz: None,
    };
    let caps = normalize_caps(&raw);
    let intent = resolve_pipeline_intent(doc, |name| std::env::var(name).ok());
    let effective = resolve_pipeline(&intent, &caps);
    let beer_req = beer_rr_requested(doc);
    let beer_act = beer_rr_active(doc, &effective);

    LmbPipelineEffectiveDto {
        upscaler: truth_dto(&effective.upscaler),
        ray_reconstruction: truth_dto(&effective.ray_reconstruction),
        frame_gen: truth_dto(&effective.frame_gen),
        mfg_unlocker: truth_dto(&effective.mfg_unlocker),
        dlss5_nr: truth_dto(&effective.dlss5_nr),
        latency: truth_dto(&effective.latency),
        frame_warp: truth_dto(&effective.frame_warp),
        hdr: truth_dto(&effective.hdr),
        fg_backend: effective.fg_backend.as_str().into(),
        fg_multiplier: if effective.fg_multiplier.factor() <= 1 {
            "off".into()
        } else {
            format!("{}x", effective.fg_multiplier.factor())
        },
        beer_rr_requested: beer_req,
        beer_rr_active: beer_act,
    }
}

fn build_values_map(doc: &LmbDoc) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    for def in REGISTRY {
        let key = format!("{}.{}", def.section, def.key);
        let value = doc
            .get(def.section, def.key)
            .and_then(LmbValue::scalar_text)
            .unwrap_or_else(|| def.default.to_owned());
        map.insert(key, value);
    }
    for raw in RAW_BLOCK_REGISTRY {
        let key = format!("raw_block.{}", raw.key);
        if let Some(value) = doc
            .get("raw_block", raw.key)
            .and_then(LmbValue::scalar_text)
        {
            map.insert(key, value);
        }
    }
    map
}

fn build_state_dto(
    port_root: &Path,
    doc: &LmbDoc,
    hw: &Hardware,
    is_engine_running: bool,
) -> LmbStateDto {
    let path = lmb_toml_path(port_root);
    let recommended = recommend_preset(hw);
    let ram_mib = total_ram_mib();
    let active = detect_active_preset_with_overlay(doc, hw).to_owned();

    let mut presets = Vec::with_capacity(BUILTIN_PRESETS.len() + 3);
    let (ultra_min_vram, ultra_rec_vram, ultra_tier_id) = preset_vram_tier(ULTRA_LOW_6GB_ID);
    presets.push(LmbPresetDto {
        id: ULTRA_LOW_6GB_ID.to_owned(),
        label: preset_label(ULTRA_LOW_6GB_ID),
        console: "series-s".to_owned(),
        description: preset_description(ULTRA_LOW_6GB_ID),
        recommended: recommended == ULTRA_LOW_6GB_ID,
        manual_opt_in: false,
        experimental: false,
        min_vram_gb: ultra_min_vram,
        recommended_vram_gb: ultra_rec_vram,
        tier_id: ultra_tier_id,
    });
    presets.extend(BUILTIN_PRESETS.iter().map(|preset| {
        let (min_vram_gb, recommended_vram_gb, tier_id) = preset_vram_tier(&preset.name);
        LmbPresetDto {
            id: preset.name.clone(),
            label: preset_label(&preset.name),
            console: preset
                .settings
                .get("meta", "console")
                .and_then(LmbValue::as_str)
                .unwrap_or("series-x")
                .to_owned(),
            description: preset_description(&preset.name),
            recommended: preset.name == recommended,
            manual_opt_in: preset.name == "high_end_pc",
            experimental: false,
            min_vram_gb,
            recommended_vram_gb,
            tier_id,
        }
    }));
    for exp_id in [EXP_CRISP_RT_ID, EXP_RAY_RECON_ID] {
        let (min_vram_gb, recommended_vram_gb, tier_id) = preset_vram_tier(exp_id);
        presets.push(LmbPresetDto {
            id: exp_id.to_owned(),
            label: preset_label(exp_id),
            console: "series-s".to_owned(),
            description: preset_description(exp_id),
            recommended: false,
            manual_opt_in: true,
            experimental: true,
            min_vram_gb,
            recommended_vram_gb,
            tier_id,
        });
    }

    let settings = REGISTRY
        .iter()
        .map(|def| {
            let (kind, choices, min, max, step, unit, float_values) = match def.kind {
                Kind::Bool => ("bool", Vec::new(), None, None, None, None, None),
                Kind::Enum(items) => (
                    "enum",
                    items
                        .iter()
                        .map(|c| LmbChoiceDto {
                            value: c.text.to_owned(),
                            label: c.text.to_owned(),
                        })
                        .collect(),
                    None,
                    None,
                    None,
                    None,
                    None,
                ),
                Kind::IntRange {
                    min,
                    max,
                    step,
                    unit,
                } => (
                    "intRange",
                    Vec::new(),
                    Some(min),
                    Some(max),
                    Some(step),
                    (!unit.is_empty()).then_some(unit.to_owned()),
                    None,
                ),
                Kind::FloatStep { values } => (
                    "floatStep",
                    Vec::new(),
                    None,
                    None,
                    None,
                    None,
                    Some(values.to_vec()),
                ),
                Kind::Text => ("text", Vec::new(), None, None, None, None, None),
            };
            LmbSettingMetaDto {
                id: format!("{:?}", def.id),
                section: def.section.to_owned(),
                key: def.key.to_owned(),
                label: def.label.to_owned(),
                tab: tab_token(def.tab).to_owned(),
                tier: tier_token(def.tier).to_owned(),
                when: when_token(def.when).to_owned(),
                surface: surface_token(def.surface).to_owned(),
                preset_scope: scope_token(def.preset_scope).to_owned(),
                kind: kind.to_owned(),
                default_value: def.default.to_owned(),
                choices,
                min,
                max,
                step,
                unit,
                float_values,
            }
        })
        .collect();

    let raw_keys = RAW_BLOCK_REGISTRY
        .iter()
        .map(|raw| LmbRawKeyMetaDto {
            key: raw.key.to_owned(),
            label: raw.label.to_owned(),
            offset: raw.offset,
            kind: block_kind_token(raw.kind).to_owned(),
            when: when_token(raw.when).to_owned(),
            choices: raw
                .choices
                .iter()
                .map(|c| LmbChoiceDto {
                    value: c.text.to_owned(),
                    label: c.text.to_owned(),
                })
                .collect(),
        })
        .collect();

    LmbStateDto {
        path: path.to_string_lossy().into_owned(),
        exists: path.is_file(),
        active_preset: active,
        recommended_preset: recommended.to_owned(),
        effective_console: effective_console_for_doc(doc),
        low_memory_active: is_low_memory_for_ram(doc, ram_mib),
        total_ram_mib: ram_mib,
        lock: probe_lmb_lock(port_root, is_engine_running),
        presets,
        settings,
        raw_keys,
        values: build_values_map(doc),
        pipeline: compute_pipeline_dto(port_root, doc, hw),
    }
}

pub fn get_state(
    port_root: &Path,
    hw: &Hardware,
    is_engine_running: bool,
) -> Result<LmbStateDto> {
    let _guard = lock_io();
    let doc = load_doc(port_root)?;
    Ok(build_state_dto(port_root, &doc, hw, is_engine_running))
}

pub fn apply_preset(
    port_root: &Path,
    preset_id: &str,
    hw: &Hardware,
    is_engine_running: bool,
) -> Result<LmbStateDto> {
    let _guard = lock_io();
    let lock = probe_lmb_lock(port_root, is_engine_running);
    if lock.locked {
        return Err(anyhow!(
            "{}",
            lock.reason
                .unwrap_or_else(|| "lmb.toml is locked by a running engine".into())
        ));
    }
    let mut doc = load_doc(port_root)?;
    apply_preset_to_doc(&mut doc, preset_id, hw)?;
    save_doc_atomic(&lmb_toml_path(port_root), &doc)?;
    Ok(build_state_dto(port_root, &doc, hw, is_engine_running))
}

fn parse_patch_value(section: &str, key: &str, raw_value: &str) -> Result<LmbValue> {
    if section == "raw_block" {
        let def = RAW_BLOCK_REGISTRY
            .iter()
            .find(|r| r.key == key)
            .ok_or_else(|| anyhow!("unknown raw_block key '{key}'"))?;
        if !def.accepts(raw_value) {
            return Err(anyhow!(
                "invalid value '{raw_value}' for raw_block.{key}"
            ));
        }
        return Ok(match def.kind {
            BlockKind::Bool => LmbValue::Bool(parse_tolerant_bool(raw_value).unwrap_or(false)),
            BlockKind::U32 | BlockKind::I32 => {
                if let Ok(n) = raw_value.parse::<i64>() {
                    LmbValue::Int(n)
                } else {
                    LmbValue::Str(raw_value.to_owned())
                }
            }
            BlockKind::F32 => {
                if let Ok(f) = raw_value.parse::<f64>() {
                    LmbValue::Float(f)
                } else {
                    LmbValue::Str(raw_value.to_owned())
                }
            }
            BlockKind::Resolution => LmbValue::Str(raw_value.to_owned()),
        });
    }

    let def = REGISTRY
        .iter()
        .find(|d| d.section == section && d.key == key)
        .ok_or_else(|| anyhow!("unknown setting [{section}] {key}"))?;
    if !def.accepts(raw_value) {
        return Err(anyhow!(
            "invalid value '{raw_value}' for [{section}] {key}"
        ));
    }
    Ok(match def.kind {
        Kind::Bool => LmbValue::Bool(parse_tolerant_bool(raw_value).unwrap_or(false)),
        Kind::IntRange { .. } => raw_value
            .parse::<i64>()
            .map(LmbValue::Int)
            .unwrap_or_else(|_| LmbValue::Str(raw_value.to_owned())),
        Kind::FloatStep { .. } => raw_value
            .parse::<f64>()
            .map(LmbValue::Float)
            .unwrap_or_else(|_| LmbValue::Str(raw_value.to_owned())),
        Kind::Enum(_) | Kind::Text => LmbValue::Str(raw_value.to_owned()),
    })
}

pub fn set_values(
    port_root: &Path,
    patches: &[LmbValuePatch],
    hw: &Hardware,
    is_engine_running: bool,
) -> Result<LmbStateDto> {
    let _guard = lock_io();
    let lock = probe_lmb_lock(port_root, is_engine_running);
    if lock.locked {
        return Err(anyhow!(
            "{}",
            lock.reason
                .unwrap_or_else(|| "lmb.toml is locked by a running engine".into())
        ));
    }
    let mut doc = load_doc(port_root)?;
    for patch in patches {
        match patch.value.as_deref() {
            None => {
                doc.remove(&patch.section, &patch.key);
            }
            Some(raw) => {
                let value = parse_patch_value(&patch.section, &patch.key, raw)?;
                doc.set(&patch.section, &patch.key, value);
            }
        }
    }
    save_doc_atomic(&lmb_toml_path(port_root), &doc)?;
    Ok(build_state_dto(port_root, &doc, hw, is_engine_running))
}

fn monitor_capped_resolution(hw: &Hardware) -> &'static str {
    let w = hw.monitor_max_width.unwrap_or(1920);
    let h = hw.monitor_max_height.unwrap_or(1080);
    if w >= 3840 && h >= 2160 {
        "3840x2160"
    } else if w >= 2560 && h >= 1440 {
        "2560x1440"
    } else if w >= 1920 && h >= 1080 {
        "1920x1080"
    } else {
        "1280x720"
    }
}

pub fn reset_to_recommended(
    port_root: &Path,
    hw: &Hardware,
    is_engine_running: bool,
) -> Result<LmbStateDto> {
    let _guard = lock_io();
    let lock = probe_lmb_lock(port_root, is_engine_running);
    if lock.locked {
        return Err(anyhow!(
            "{}",
            lock.reason
                .unwrap_or_else(|| "lmb.toml is locked by a running engine".into())
        ));
    }
    let recommended = recommend_preset(hw);
    let mut doc = load_doc(port_root)?;
    apply_preset_to_doc(&mut doc, recommended, hw)?;
    doc.set("display", "resolution", monitor_capped_resolution(hw));
    save_doc_atomic(&lmb_toml_path(port_root), &doc)?;
    Ok(build_state_dto(port_root, &doc, hw, is_engine_running))
}

fn parse_legacy_ini(text: &str) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with(';') || trimmed.starts_with('[') {
            continue;
        }
        if let Some((k, v)) = trimmed.split_once('=') {
            out.insert(k.trim().to_ascii_lowercase(), v.trim().to_owned());
        }
    }
    out
}

fn apply_safe_legacy_prefs(doc: &mut LmbDoc, ini: &BTreeMap<String, String>) {
    if let Some(mode) = ini.get("display_mode").or_else(|| ini.get("window_mode")) {
        let norm = mode.to_ascii_lowercase();
        if matches!(norm.as_str(), "borderless" | "fullscreen" | "windowed") {
            doc.set("display", "window_mode", norm.as_str());
        }
    }
    for (ini_key, lmb_key) in [
        ("ds_haptics", "ds_haptics"),
        ("ds_triggers", "ds_triggers"),
        ("ds_trigger_rumble", "ds_trigger_rumble"),
        ("ds_speaker", "ds_speaker"),
        ("ds_police_radio", "ds_police_radio"),
        ("ds_lightbar", "ds_lightbar"),
        ("ds_touchpad_map", "ds_touchpad_map"),
    ] {
        if let Some(val) = ini.get(ini_key).and_then(|v| parse_tolerant_bool(v)) {
            doc.set("controls", lmb_key, LmbValue::Bool(val));
        }
    }
    if let Some(lang) = ini.get("language") {
        let trimmed = lang.trim();
        if !trimmed.is_empty() {
            doc.set("meta", "language", trimmed);
        }
    }
}

/// Idempotently migrates legacy `settings.ini` files from `data_dir/7952987A/settings.ini`
/// and (when distinct) `state_base/data/7952987A/settings.ini` into `port_root/lmb.toml`.
///
/// Copies each legacy file to `settings.ini.pre-v3.bak` (if absent) and removes the active
/// `settings.ini`. Never touches save files or `bindings.ini`.
pub fn migrate_legacy_settings_ini_once(
    port_root: &Path,
    data_dir: &Path,
    state_base: &Path,
    hw: &Hardware,
) -> Result<bool> {
    let _guard = lock_io();
    let mut candidates = Vec::with_capacity(2);
    let primary = data_dir.join(LEGACY_TITLE_ID).join("settings.ini");
    candidates.push(primary);
    let secondary = state_base
        .join("data")
        .join(LEGACY_TITLE_ID)
        .join("settings.ini");
    candidates.push(secondary);

    let mut seen = HashSet::new();
    let mut legacy_files = Vec::new();
    for path in candidates {
        let key = fs::canonicalize(&path)
            .unwrap_or_else(|_| path.clone())
            .to_string_lossy()
            .to_ascii_lowercase();
        if seen.insert(key) && path.is_file() {
            legacy_files.push(path);
        }
    }

    if legacy_files.is_empty() {
        return Ok(false);
    }

    let lmb_path = lmb_toml_path(port_root);
    let mut merged_ini = BTreeMap::new();
    for legacy in &legacy_files {
        if let Ok(text) = fs::read_to_string(legacy) {
            for (k, v) in parse_legacy_ini(&text) {
                merged_ini.entry(k).or_insert(v);
            }
        }
    }

    if lmb_path.is_file() {
        return Ok(false);
    }

    let recommended = recommend_preset(hw);
    let mut doc = LmbDoc::new();
    let _ = apply_preset_to_doc(&mut doc, recommended, hw);
    doc.set("display", "resolution", monitor_capped_resolution(hw));
    doc.set("ui", "perf_overlay", "mini");
    doc.set("ui", "boot_hint", "on");
    doc.set("ui", "shader_toast", "on");
    doc.set("ui", "pad_chord", "on");
    apply_safe_legacy_prefs(&mut doc, &merged_ini);
    save_doc_atomic(&lmb_path, &doc)?;

    for legacy in legacy_files {
        let backup = legacy.with_file_name("settings.ini.pre-v3.bak");
        if !backup.exists() {
            fs::copy(&legacy, &backup).with_context(|| {
                format!(
                    "backup legacy {} to {}",
                    legacy.display(),
                    backup.display()
                )
            })?;
        }
        fs::remove_file(&legacy)
            .with_context(|| format!("remove migrated legacy {}", legacy.display()))?;
    }

    Ok(true)
}

/// Returns `true` when `raw` identifies a 6 GB-class preset, tier, or profile that
/// intentionally pins `stream_budget = 2880` and `low_memory = "on"`.
pub(crate) fn is_6gb_tier_or_preset(raw: &str) -> bool {
    let norm = raw.trim().to_ascii_lowercase();
    matches!(
        norm.as_str(),
        "ultra_low_6gb"
            | "6gb-weak-cpu"
            | "6gb-vram"
            | "6gb_vram"
            | "6gb"
            | "low-pc"
            | "low_pc"
            | "low-end"
            | "low"
    )
}

/// Returns `true` when detected GPU VRAM meets the 8 GB+ tier threshold (`>= 7.5 GiB`).
pub fn has_8gb_plus_vram(hw: &Hardware) -> bool {
    hw.vram_bytes
        .is_some_and(|bytes| (bytes as f64 / (1u64 << 30) as f64) >= crate::pcsetup::LOW_VRAM_GB)
}

/// Repairs a stale/throttled 8 GB `lmb.toml` (`stream_budget == 2880` and `low_memory == "on"`)
/// to `stream_budget = 3600` and `low_memory = "auto"` ONLY when:
/// - VRAM `>= 7.5 GiB`
/// - System RAM `> 16_384 MiB`
/// - `hardware_tier`, `active_profile`, `auto_tune_mode`, `meta.profile`, and the detected
///   active preset are NOT `ultra_low_6gb` / `6gb-weak-cpu` (never clobbering intentional 6 GB
///   presets or benchmarks).
///
/// Returns `true` if `doc` was modified.
pub fn repair_stale_8gb_memory_in_doc_for_ram(
    doc: &mut LmbDoc,
    hw: &Hardware,
    ram_mib: u64,
    hardware_tier: &str,
    active_profile: Option<&str>,
    auto_tune_mode: &str,
) -> bool {
    if !has_8gb_plus_vram(hw) || ram_mib <= LOW_RAM_LIMIT_MIB {
        return false;
    }
    if is_6gb_tier_or_preset(hardware_tier)
        || active_profile.is_some_and(is_6gb_tier_or_preset)
        || is_6gb_tier_or_preset(auto_tune_mode)
    {
        return false;
    }
    if doc
        .get("meta", "profile")
        .and_then(LmbValue::scalar_text)
        .is_some_and(|v| is_6gb_tier_or_preset(&v))
    {
        return false;
    }
    let stream_is_2880 = doc
        .get("graphics", "stream_budget")
        .and_then(LmbValue::scalar_text)
        .and_then(|v| v.trim().parse::<i64>().ok())
        == Some(ULTRA_LOW_6GB_STREAM_BUDGET);
    let low_mem_is_on = doc
        .get("graphics", "low_memory")
        .and_then(LmbValue::scalar_text)
        .is_some_and(|v| {
            v.trim().eq_ignore_ascii_case("on") || parse_tolerant_bool(&v) == Some(true)
        });
    if !(stream_is_2880 && low_mem_is_on) {
        return false;
    }
    if detect_active_preset_with_overlay_for_ram(doc, hw, ram_mib) == ULTRA_LOW_6GB_ID {
        return false;
    }
    doc.set("graphics", "stream_budget", LmbValue::Int(3600));
    doc.set("graphics", "low_memory", "auto");
    true
}

/// Atomically repairs a stale/throttled `lmb.toml` on disk when eligible for 8 GB+ VRAM &
/// >16 GiB RAM systems, returning `Ok(true)` if `lmb.toml` was updated.
pub fn repair_stale_8gb_memory_settings(
    port_root: &Path,
    hw: &Hardware,
    hardware_tier: &str,
    active_profile: Option<&str>,
    auto_tune_mode: &str,
    is_engine_running: bool,
) -> Result<bool> {
    let _guard = lock_io();
    let path = lmb_toml_path(port_root);
    if !path.is_file() {
        return Ok(false);
    }
    let lock = probe_lmb_lock(port_root, is_engine_running);
    if lock.locked {
        return Ok(false);
    }
    let mut doc = load_doc(port_root)?;
    if !repair_stale_8gb_memory_in_doc_for_ram(
        &mut doc,
        hw,
        total_ram_mib(),
        hardware_tier,
        active_profile,
        auto_tune_mode,
    ) {
        return Ok(false);
    }
    save_doc_atomic(&path, &doc)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn sample_hw(gpu: &str, arch: &str, vram_gib: u64, cpu: &str, logical_cores: usize) -> Hardware {
        Hardware {
            gpu: Some(gpu.into()),
            arch: arch.into(),
            vendor_id: Some(0x10DE),
            vram_bytes: Some(vram_gib * 1024 * 1024 * 1024),
            vram_budget_bytes: None,
            vram_current_usage_bytes: None,
            logical_cores,
            cpu: Some(cpu.into()),
            os: "Windows 11 · 10.0.26100".into(),
            driver: Some("572.16".into()),
            monitor_max_width: Some(1920),
            monitor_max_height: Some(1080),
        }
    }

    #[test]
    fn registry_presets_and_raw_keys_match_core_counts() {
        assert_eq!(BUILTIN_PRESETS.len(), 5);
        let names: Vec<&str> = BUILTIN_PRESETS.iter().map(|p| p.name.as_str()).collect();
        assert!(names.contains(&"low_spec_8gb"));
        assert!(names.contains(&"series_s"));
        assert!(names.contains(&"series_x"));
        assert!(names.contains(&"ps5_pro"));
        assert!(names.contains(&"high_end_pc"));
        assert_eq!(REGISTRY.len(), 109);
        assert_eq!(RAW_BLOCK_REGISTRY.len(), 76);
    }

    #[test]
    fn recommend_preset_rules_are_conservative() {
        let rtx3070_i5 = sample_hw(
            "NVIDIA GeForce RTX 3070",
            "ampere",
            8,
            "Intel Core i5-14400F",
            16,
        );
        assert_eq!(recommend_preset(&rtx3070_i5), "low_spec_8gb");

        let rtx4090_x3d = sample_hw(
            "NVIDIA GeForce RTX 4090",
            "ada",
            24,
            "AMD Ryzen 7 7800X3D",
            16,
        );
        assert_eq!(recommend_preset(&rtx4090_x3d), "ps5_pro");

        let rtx4070_ti_20c = sample_hw(
            "NVIDIA GeForce RTX 4070 Ti",
            "ada",
            12,
            "Intel Core i7-14700K",
            28,
        );
        assert_eq!(recommend_preset(&rtx4070_ti_20c), "series_x");

        let eleven_gb_20c = sample_hw(
            "NVIDIA GeForce RTX 2080 Ti",
            "turing",
            11,
            "Intel Core i7-13700K",
            24,
        );
        assert_eq!(recommend_preset(&eleven_gb_20c), "series_s");
    }

    #[test]
    fn live_engine_process_name_filters_launchers() {
        assert!(is_live_engine_process_name("DukkanGamesEngine.exe"));
        assert!(is_live_engine_process_name("dukkangamesengine-avx2.exe"));
        assert!(is_live_engine_process_name("larp.exe"));
        assert!(is_live_engine_process_name("LARP-v081.exe"));
        assert!(!is_live_engine_process_name("DukkanGamesLauncher.exe"));
        assert!(!is_live_engine_process_name("larp-launcher.exe"));
        assert!(!is_live_engine_process_name("notepad.exe"));
    }

    #[test]
    fn low_memory_auto_threshold() {
        let mut doc = LmbDoc::new();
        doc.set("graphics", "low_memory", "auto");
        assert!(is_low_memory_for_ram(&doc, 16_384));
        assert!(is_low_memory_for_ram(&doc, 8_192));
        assert!(!is_low_memory_for_ram(&doc, 32_768));
        assert!(!is_low_memory_for_ram(&doc, 0));

        doc.set("graphics", "low_memory", "on");
        assert!(is_low_memory_for_ram(&doc, 65_536));
        doc.set("graphics", "low_memory", "off");
        assert!(!is_low_memory_for_ram(&doc, 8_192));
    }

    #[test]
    fn atomic_save_and_roundtrip_work() {
        let dir = tempdir().unwrap();
        let hw = sample_hw(
            "NVIDIA GeForce RTX 3070",
            "ampere",
            8,
            "Intel Core i5-14400F",
            16,
        );
        let state = apply_preset(dir.path(), "low_spec_8gb", &hw, false).unwrap();
        assert_eq!(state.active_preset, "low_spec_8gb");
        assert!(lmb_toml_path(dir.path()).is_file());

        let updated = set_values(
            dir.path(),
            &[LmbValuePatch {
                section: "display".into(),
                key: "window_mode".into(),
                value: Some("windowed".into()),
            }],
            &hw,
            false,
        )
        .unwrap();
        assert_eq!(
            updated.values.get("display.window_mode").map(String::as_str),
            Some("windowed")
        );
    }

    #[test]
    fn dual_root_legacy_migration_is_idempotent() {
        let tmp = tempdir().unwrap();
        let port_root = tmp.path().join("port");
        let data_dir = tmp.path().join("data_dir");
        let state_base = tmp.path().join("state_base");
        let primary_dir = data_dir.join(LEGACY_TITLE_ID);
        let secondary_dir = state_base.join("data").join(LEGACY_TITLE_ID);
        fs::create_dir_all(&primary_dir).unwrap();
        fs::create_dir_all(&secondary_dir).unwrap();

        let primary_ini = primary_dir.join("settings.ini");
        let secondary_ini = secondary_dir.join("settings.ini");
        let bindings = primary_dir.join("bindings.ini");
        fs::write(&primary_ini, "window_mode = windowed\nds_haptics = off\n").unwrap();
        fs::write(&secondary_ini, "language = ar\n").unwrap();
        fs::write(&bindings, "jump = space\n").unwrap();

        let hw = sample_hw(
            "NVIDIA GeForce RTX 3070",
            "ampere",
            8,
            "Intel Core i5-14400F",
            16,
        );

        let migrated_first =
            migrate_legacy_settings_ini_once(&port_root, &data_dir, &state_base, &hw).unwrap();
        assert!(migrated_first);
        assert!(lmb_toml_path(&port_root).is_file());
        assert!(!primary_ini.exists());
        assert!(!secondary_ini.exists());
        assert!(primary_dir.join("settings.ini.pre-v3.bak").is_file());
        assert!(secondary_dir.join("settings.ini.pre-v3.bak").is_file());
        assert!(bindings.is_file());

        let doc = load_doc(&port_root).unwrap();
        assert_eq!(
            doc.get("display", "window_mode").and_then(LmbValue::as_str),
            Some("windowed")
        );
        assert_eq!(
            doc.get("controls", "ds_haptics").and_then(LmbValue::as_bool),
            Some(false)
        );
        assert_eq!(
            doc.get("meta", "language").and_then(LmbValue::as_str),
            Some("ar")
        );

        let migrated_second =
            migrate_legacy_settings_ini_once(&port_root, &data_dir, &state_base, &hw).unwrap();
        assert!(!migrated_second);
    }

    #[test]
    fn ultra_low_6gb_preset_uses_valid_keys_and_roundtrips() {
        let dir = tempdir().unwrap();
        let hw_6gb = sample_hw(
            "NVIDIA GeForce GTX 1660 Super",
            "turing",
            6,
            "Intel Core i5-12400F",
            12,
        );
        assert_eq!(recommend_preset(&hw_6gb), ULTRA_LOW_6GB_ID);

        let rtx3070 = sample_hw(
            "NVIDIA GeForce RTX 3070",
            "ampere",
            8,
            "Intel Core i5-14400F",
            16,
        );
        assert_eq!(recommend_preset(&rtx3070), "low_spec_8gb");

        let state = apply_preset(dir.path(), ULTRA_LOW_6GB_ID, &hw_6gb, false).unwrap();
        assert_eq!(state.presets.len(), 8);
        assert_eq!(state.presets[0].id, ULTRA_LOW_6GB_ID);
        assert_eq!(state.active_preset, ULTRA_LOW_6GB_ID);

        let doc = load_doc(dir.path()).unwrap();
        assert_eq!(
            doc.get("meta", "profile").and_then(LmbValue::as_str),
            Some("custom")
        );
        assert_eq!(
            doc.get("meta", "console").and_then(LmbValue::as_str),
            Some("series-s")
        );
        let texture_detail = doc
            .get("graphics", "texture_detail")
            .and_then(LmbValue::scalar_text);
        assert_eq!(texture_detail.as_deref(), Some("1 level down"));
        assert_ne!(texture_detail.as_deref(), Some("-1"));
        assert_eq!(
            doc.get("graphics", "upscaler_mode")
                .and_then(LmbValue::scalar_text)
                .as_deref(),
            Some("balanced")
        );
        assert_eq!(
            doc.get("graphics", "view_distance")
                .and_then(LmbValue::scalar_text)
                .as_deref(),
            Some("1")
        );
        assert_eq!(
            doc.get("graphics", "low_memory")
                .and_then(LmbValue::scalar_text)
                .as_deref(),
            Some("on")
        );
        assert_eq!(
            doc.get("graphics", "vram_limit")
                .and_then(LmbValue::scalar_text)
                .as_deref(),
            Some("85")
        );
        assert_eq!(
            doc.get("graphics", "stream_budget")
                .and_then(LmbValue::scalar_text)
                .as_deref(),
            Some("2880")
        );
        assert_eq!(
            doc.get("graphics", "dlss_preset")
                .and_then(LmbValue::scalar_text)
                .as_deref(),
            Some("m")
        );
        assert_eq!(
            doc.get("graphics", "sharpening")
                .and_then(LmbValue::scalar_text)
                .as_deref(),
            Some("0.1")
        );
        assert_eq!(
            doc.get("graphics", "sharpen_mode")
                .and_then(LmbValue::scalar_text)
                .as_deref(),
            Some("cas")
        );
        assert_eq!(
            doc.get("graphics", "upscaler")
                .and_then(LmbValue::scalar_text)
                .as_deref(),
            Some("dlss")
        );
        assert_eq!(
            doc.get("graphics", "lod_scale")
                .and_then(LmbValue::scalar_text)
                .as_deref(),
            Some("0.75")
        );
        assert_eq!(
            doc.get("graphics", "aniso_16").and_then(LmbValue::as_bool),
            Some(true)
        );
        assert_eq!(
            doc.get("raw_block", "small_cull_threshold")
                .and_then(LmbValue::scalar_text)
                .as_deref(),
            Some("2")
        );
        assert_eq!(
            doc.get("raw_block", "decoration_resolution_shift")
                .and_then(LmbValue::scalar_text)
                .as_deref(),
            Some("1")
        );
        let tier_by_id: BTreeMap<&str, (f32, f32, &str)> = state
            .presets
            .iter()
            .map(|p| (p.id.as_str(), (p.min_vram_gb, p.recommended_vram_gb, p.tier_id)))
            .collect();
        assert_eq!(tier_by_id.get("ultra_low_6gb"), Some(&(4.0, 6.0, "ultra_low")));
        assert_eq!(tier_by_id.get("low_spec_8gb"), Some(&(6.0, 8.0, "low_spec")));
        assert_eq!(tier_by_id.get("series_s"), Some(&(8.0, 10.5, "console_s")));
        assert_eq!(tier_by_id.get("series_x"), Some(&(10.0, 12.0, "console_x")));
        assert_eq!(tier_by_id.get("ps5_pro"), Some(&(12.0, 16.0, "enthusiast")));
        assert_eq!(tier_by_id.get("high_end_pc"), Some(&(16.0, 24.0, "flagship")));
        assert_eq!(tier_by_id.get("exp_crisp_rt"), Some(&(6.0, 8.0, "exp_crisp_rt")));
        assert_eq!(tier_by_id.get("exp_ray_recon"), Some(&(8.0, 10.0, "exp_ray_recon")));
        assert_eq!(
            doc.get("graphics", "hair_tile_shadows")
                .and_then(LmbValue::as_bool),
            Some(false)
        );
        assert_eq!(
            doc.get("graphics", "tree_tessellation")
                .and_then(LmbValue::as_bool),
            Some(false)
        );
        assert_eq!(
            doc.get("display", "frame_rate")
                .and_then(LmbValue::scalar_text)
                .as_deref(),
            Some("40")
        );
        assert_eq!(
            doc.get("graphics", "motion_blur").and_then(LmbValue::as_bool),
            Some(false)
        );
        assert_eq!(
            doc.get("graphics", "depth_of_field")
                .and_then(LmbValue::as_bool),
            Some(false)
        );
        assert_eq!(
            doc.get("graphics", "vignette").and_then(LmbValue::as_bool),
            Some(false)
        );
        assert_eq!(
            doc.get("graphics", "aim_vignette").and_then(LmbValue::as_bool),
            Some(false)
        );
        assert_eq!(
            doc.get("ui", "perf_overlay")
                .and_then(LmbValue::scalar_text)
                .as_deref(),
            Some("mini")
        );
        assert_eq!(
            doc.get("ui", "boot_hint").and_then(LmbValue::as_bool),
            Some(true)
        );
        assert_eq!(
            doc.get("ui", "pad_chord").and_then(LmbValue::as_bool),
            Some(true)
        );
        assert_eq!(
            doc.get("raw_block", "async_compute_enabled")
                .and_then(LmbValue::as_bool),
            Some(false)
        );
        assert_eq!(
            doc.get("raw_block", "bvh_quality")
                .and_then(LmbValue::scalar_text)
                .as_deref(),
            Some("low")
        );
        assert_eq!(
            doc.get("raw_block", "grass_lod")
                .and_then(LmbValue::scalar_text)
                .as_deref(),
            Some("0.75")
        );
        assert_eq!(
            doc.get("raw_block", "vehicle_hd_count")
                .and_then(LmbValue::scalar_text)
                .as_deref(),
            Some("2")
        );
        assert_eq!(
            doc.get("raw_block", "water_reflection_ssr")
                .and_then(LmbValue::as_bool),
            Some(true)
        );
        assert_eq!(
            doc.get("graphics", "fg_multiplier")
                .and_then(LmbValue::scalar_text)
                .as_deref(),
            Some("off")
        );
        assert_eq!(
            doc.get("graphics", "fg_backend")
                .and_then(LmbValue::scalar_text)
                .as_deref(),
            Some("xess")
        );
        assert_eq!(
            detect_active_preset_with_overlay(&doc, &hw_6gb),
            ULTRA_LOW_6GB_ID
        );
        // Editing UserPersonal keys preserves ultra_low_6gb badge
        let mut user_edited = doc.clone();
        user_edited.set("display", "frame_rate", LmbValue::Int(60));
        user_edited.set("graphics", "motion_blur", LmbValue::Bool(true));
        assert_eq!(
            detect_active_preset_with_overlay(&user_edited, &hw_6gb),
            ULTRA_LOW_6GB_ID
        );

        let mut fg_2x = doc.clone();
        fg_2x.set("graphics", "fg_multiplier", "2x");
        assert_eq!(detect_active_preset_with_overlay(&fg_2x, &hw_6gb), "custom");
        let ada_hw = sample_hw(
            "NVIDIA GeForce RTX 4060",
            "ada",
            6,
            "AMD Ryzen 5 7600",
            12,
        );
        let ada_state = apply_preset(dir.path(), ULTRA_LOW_6GB_ID, &ada_hw, false).unwrap();
        assert_eq!(ada_state.active_preset, ULTRA_LOW_6GB_ID);
        let ada_doc = load_doc(dir.path()).unwrap();
        assert_eq!(
            ada_doc
                .get("graphics", "fg_backend")
                .and_then(LmbValue::scalar_text)
                .as_deref(),
            Some("auto")
        );
        assert_eq!(
            ada_doc
                .get("raw_block", "small_cull_threshold")
                .and_then(LmbValue::scalar_text)
                .as_deref(),
            Some("2")
        );
        assert_eq!(
            ada_doc
                .get("graphics", "mfg_unlocker")
                .and_then(LmbValue::scalar_text),
            None
        );
        let amd_hw = Hardware {
            gpu: Some("AMD Radeon RX 6600".into()),
            arch: String::new(),
            vendor_id: Some(0x1002),
            vram_bytes: Some(6 * 1024 * 1024 * 1024),
            vram_budget_bytes: None,
            vram_current_usage_bytes: None,
            logical_cores: 12,
            cpu: Some("AMD Ryzen 5 5600".into()),
            os: "Windows 11".into(),
            driver: None,
            monitor_max_width: Some(1920),
            monitor_max_height: Some(1080),
        };
        let amd_state = apply_preset(dir.path(), ULTRA_LOW_6GB_ID, &amd_hw, false).unwrap();
        assert_eq!(amd_state.active_preset, ULTRA_LOW_6GB_ID);
        let amd_doc = load_doc(dir.path()).unwrap();
        assert_eq!(
            amd_doc
                .get("graphics", "upscaler")
                .and_then(LmbValue::scalar_text)
                .as_deref(),
            Some("fsr")
        );
        assert_eq!(
            amd_doc
                .get("graphics", "fg_backend")
                .and_then(LmbValue::scalar_text)
                .as_deref(),
            Some("fsr")
        );
        let intel_hw = Hardware {
            gpu: Some("Intel(R) Arc(TM) A580 Graphics".into()),
            arch: String::new(),
            vendor_id: Some(0x8086),
            vram_bytes: Some(6 * 1024 * 1024 * 1024),
            vram_budget_bytes: None,
            vram_current_usage_bytes: None,
            logical_cores: 6,
            cpu: Some("Intel Core i5-10400F".into()),
            os: "Windows 11".into(),
            driver: None,
            monitor_max_width: Some(1920),
            monitor_max_height: Some(1080),
        };
        let intel_state = apply_preset(dir.path(), ULTRA_LOW_6GB_ID, &intel_hw, false).unwrap();
        assert_eq!(intel_state.active_preset, ULTRA_LOW_6GB_ID);
        let intel_doc = load_doc(dir.path()).unwrap();
        assert_eq!(
            intel_doc
                .get("graphics", "upscaler")
                .and_then(LmbValue::scalar_text)
                .as_deref(),
            Some("xess")
        );
        assert_eq!(
            intel_doc
                .get("graphics", "fg_backend")
                .and_then(LmbValue::scalar_text)
                .as_deref(),
            Some("xess")
        );
        assert_eq!(
            intel_doc
                .get("display", "frame_rate")
                .and_then(LmbValue::scalar_text)
                .as_deref(),
            Some("40")
        );
        let mut ada_3x = ada_doc.clone();
        ada_3x.set("graphics", "fg_multiplier", "3x");
        assert_eq!(detect_active_preset_with_overlay(&ada_3x, &ada_hw), "custom");

        // Verify TOML migration leaves ultra_low_6gb clean with zero unmapped/retired keys
        let report = migrate_in_place(&mut ada_doc.clone());
        assert!(report.unmapped_keys.is_empty(), "{report:?}");
        assert!(report.removed_retired.is_empty(), "{report:?}");
    }

    #[test]
    fn low_spec_8gb_adapts_low_memory_and_stream_budget_to_host_ram() {
        let rtx3070 = sample_hw(
            "NVIDIA GeForce RTX 3070",
            "ampere",
            8,
            "Intel Core i5-14400F",
            16,
        );
        let mut doc_32 = LmbDoc::new();
        apply_preset_to_doc_for_ram(&mut doc_32, "low_spec_8gb", &rtx3070, 32_768).unwrap();
        assert_eq!(
            doc_32.get("graphics", "low_memory").and_then(LmbValue::scalar_text).as_deref(),
            Some("auto")
        );
        assert_eq!(
            doc_32.get("graphics", "stream_budget").and_then(LmbValue::scalar_text).as_deref(),
            Some("3600")
        );
        assert_eq!(
            doc_32.get("graphics", "vram_limit").and_then(LmbValue::scalar_text).as_deref(),
            Some("85")
        );
        assert_eq!(
            detect_active_preset_with_overlay_for_ram(&doc_32, &rtx3070, 32_768),
            "low_spec_8gb"
        );

        let mut doc_16 = LmbDoc::new();
        apply_preset_to_doc_for_ram(&mut doc_16, "low_spec_8gb", &rtx3070, 16_384).unwrap();
        assert_eq!(
            doc_16.get("graphics", "low_memory").and_then(LmbValue::scalar_text).as_deref(),
            Some("on")
        );
        assert_eq!(
            doc_16.get("graphics", "stream_budget").and_then(LmbValue::scalar_text).as_deref(),
            Some("3600")
        );
        assert_eq!(
            detect_active_preset_with_overlay_for_ram(&doc_16, &rtx3070, 16_384),
            "low_spec_8gb"
        );
    }

    #[test]
    fn registry_defaults_keep_mfg_off_and_f9_f10_defaults_intact() {
        let def = |section: &str, key: &str| {
            REGISTRY
                .iter()
                .find(|d| d.section == section && d.key == key)
                .map(|d| d.default)
        };
        assert_eq!(def("graphics", "mfg_unlocker"), Some("off"));
        assert_eq!(def("ui", "perf_overlay"), Some("mini"));
        assert_eq!(def("ui", "shader_toast"), Some("on"));
        assert_eq!(def("ui", "boot_hint"), Some("on"));
        assert_eq!(def("ui", "pad_chord"), Some("on"));
    }

    #[test]
    fn fresh_migration_seeds_ui_personal_defaults() {
        let tmp = tempdir().unwrap();
        let port_root = tmp.path().join("port");
        let data_dir = tmp.path().join("data_dir");
        let state_base = tmp.path().join("state_base");
        let primary_dir = data_dir.join(LEGACY_TITLE_ID);
        fs::create_dir_all(&primary_dir).unwrap();
        fs::write(primary_dir.join("settings.ini"), "window_mode = borderless\n").unwrap();

        let hw = sample_hw(
            "NVIDIA GeForce RTX 3070",
            "ampere",
            8,
            "Intel Core i5-14400F",
            16,
        );
        let migrated =
            migrate_legacy_settings_ini_once(&port_root, &data_dir, &state_base, &hw).unwrap();
        assert!(migrated);

        let doc = load_doc(&port_root).unwrap();
        assert_eq!(
            doc.get("ui", "perf_overlay").and_then(LmbValue::scalar_text).as_deref(),
            Some("mini")
        );
        assert_eq!(
            doc.get("ui", "boot_hint").and_then(LmbValue::scalar_text).as_deref(),
            Some("true")
        );
        assert_eq!(
            doc.get("ui", "shader_toast").and_then(LmbValue::scalar_text).as_deref(),
            Some("true")
        );
        assert_eq!(
            doc.get("ui", "pad_chord").and_then(LmbValue::scalar_text).as_deref(),
            Some("true")
        );
    }

    #[test]
    fn existing_lmb_toml_skips_migration_and_keeps_settings_ini() {
        let tmp = tempdir().unwrap();
        let port_root = tmp.path().join("port");
        let data_dir = tmp.path().join("data_dir");
        let state_base = tmp.path().join("state_base");
        let primary_dir = data_dir.join(LEGACY_TITLE_ID);
        fs::create_dir_all(&primary_dir).unwrap();

        let legacy_ini = primary_dir.join("settings.ini");
        fs::write(&legacy_ini, "window_mode = windowed\n").unwrap();

        let mut existing = LmbDoc::new();
        existing.set("ui", "perf_overlay", "mini");
        existing.set("display", "window_mode", "fullscreen");
        save_doc_atomic(&lmb_toml_path(&port_root), &existing).unwrap();

        let hw = sample_hw(
            "NVIDIA GeForce RTX 3070",
            "ampere",
            8,
            "Intel Core i5-14400F",
            16,
        );
        let migrated =
            migrate_legacy_settings_ini_once(&port_root, &data_dir, &state_base, &hw).unwrap();
        assert!(!migrated);
        assert!(legacy_ini.is_file());
        assert!(!primary_dir.join("settings.ini.pre-v3.bak").exists());

        let doc = load_doc(&port_root).unwrap();
        assert_eq!(
            doc.get("ui", "perf_overlay").and_then(LmbValue::scalar_text).as_deref(),
            Some("mini")
        );
        assert_eq!(
            doc.get("display", "window_mode").and_then(LmbValue::scalar_text).as_deref(),
            Some("fullscreen")
        );
    }

    #[test]
    fn switching_all_six_presets_preserves_ui_personal_keys() {
        let dir = tempdir().unwrap();
        let hw = sample_hw(
            "NVIDIA GeForce RTX 3070",
            "ampere",
            8,
            "Intel Core i5-14400F",
            16,
        );

        let mut seed = LmbDoc::new();
        seed.set("ui", "perf_overlay", "mini");
        seed.set("ui", "boot_hint", "on");
        seed.set("ui", "pad_chord", "off");
        seed.set("ui", "shader_toast", "off");
        save_doc_atomic(&lmb_toml_path(dir.path()), &seed).unwrap();

        for preset_id in [
            ULTRA_LOW_6GB_ID,
            "low_spec_8gb",
            "series_s",
            "series_x",
            "ps5_pro",
            "high_end_pc",
        ] {
            let state = apply_preset(dir.path(), preset_id, &hw, false).unwrap();
            assert_eq!(state.active_preset, preset_id);
            let doc = load_doc(dir.path()).unwrap();
            assert_eq!(
                doc.get("ui", "perf_overlay").and_then(LmbValue::scalar_text).as_deref(),
                Some("mini")
            );
            assert_eq!(
                doc.get("ui", "boot_hint").and_then(LmbValue::scalar_text).as_deref(),
                Some("true")
            );
            assert_eq!(
                doc.get("ui", "pad_chord").and_then(LmbValue::scalar_text).as_deref(),
                Some("false")
            );
            assert_eq!(
                doc.get("ui", "shader_toast").and_then(LmbValue::scalar_text).as_deref(),
                Some("false")
            );
        }
    }

    #[test]
    fn ultra_low_6gb_fg_multiplier_changes_never_flip_to_unrelated_preset() {
        // RTX 20/30 6 GB defaults to XeSS FG off and toggling 2x / Off never flips to another preset.
        let dir30 = tempdir().unwrap();
        let hw30 = sample_hw(
            "NVIDIA GeForce RTX 3060 Laptop GPU",
            "ampere",
            6,
            "Intel Core i5-12500H",
            16,
        );
        let s0 = apply_preset(dir30.path(), ULTRA_LOW_6GB_ID, &hw30, false).unwrap();
        assert_eq!(s0.active_preset, ULTRA_LOW_6GB_ID);
        assert_eq!(
            s0.values.get("graphics.fg_backend").map(String::as_str),
            Some("xess")
        );
        assert_eq!(
            s0.values.get("graphics.fg_multiplier").map(String::as_str),
            Some("off")
        );

        let s_2x = set_values(
            dir30.path(),
            &[LmbValuePatch {
                section: "graphics".into(),
                key: "fg_multiplier".into(),
                value: Some("2x".into()),
            }],
            &hw30,
            false,
        )
        .unwrap();
        assert!(
            s_2x.active_preset == ULTRA_LOW_6GB_ID || s_2x.active_preset == "custom",
            "expected ultra_low_6gb or custom, got {}",
            s_2x.active_preset
        );

        let s_back = set_values(
            dir30.path(),
            &[LmbValuePatch {
                section: "graphics".into(),
                key: "fg_multiplier".into(),
                value: Some("off".into()),
            }],
            &hw30,
            false,
        )
        .unwrap();
        assert_eq!(s_back.active_preset, ULTRA_LOW_6GB_ID);

        // RTX 40/50 6 GB defaults to hardware FG off and supports Off / 2x / 3x / 4x cleanly.
        let dir40 = tempdir().unwrap();
        let hw40 = sample_hw(
            "NVIDIA GeForce RTX 4050 Laptop GPU",
            "ada",
            6,
            "Intel Core i7-13700H",
            16,
        );
        let a0 = apply_preset(dir40.path(), ULTRA_LOW_6GB_ID, &hw40, false).unwrap();
        assert_eq!(a0.active_preset, ULTRA_LOW_6GB_ID);
        assert_eq!(
            a0.values.get("graphics.fg_multiplier").map(String::as_str),
            Some("off")
        );
        for mult in ["off", "2x", "3x", "4x"] {
            let st = set_values(
                dir40.path(),
                &[LmbValuePatch {
                    section: "graphics".into(),
                    key: "fg_multiplier".into(),
                    value: Some(mult.into()),
                }],
                &hw40,
                false,
            )
            .unwrap();
            assert!(
                st.active_preset == ULTRA_LOW_6GB_ID || st.active_preset == "custom",
                "RTX 40/50 fg_multiplier={mult} unexpectedly flipped preset to {}",
                st.active_preset
            );
            assert_eq!(
                st.values.get("graphics.fg_multiplier").map(String::as_str),
                Some(mult)
            );
        }
    }

    #[test]
    fn exp_crisp_rt_applies_and_detects_for_nvidia_amd_and_intel() {
        let cases = [
            (
                "NVIDIA GeForce RTX 3070",
                "ampere",
                8,
                Some(0x10de),
                "dlss",
                "k",
                "xess",
            ),
            (
                "AMD Radeon RX 6700 XT",
                "rdna2",
                12,
                Some(0x1002),
                "fsr",
                "default",
                "fsr",
            ),
            (
                "Intel Arc A750",
                "arc",
                8,
                Some(0x8086),
                "xess",
                "default",
                "xess",
            ),
            (
                "NVIDIA GeForce RTX 4070",
                "ada",
                12,
                Some(0x10de),
                "dlss",
                "k",
                "auto",
            ),
        ];

        for (gpu, arch, vram_gb, vendor_id, exp_up, exp_dlss_preset, exp_fg) in cases {
            let mut hw = sample_hw(gpu, arch, vram_gb, "Intel Core i5-14400F", 16);
            hw.vendor_id = vendor_id;
            for ram_mib in [16_384_u64, 32_768_u64] {
                let mut doc = LmbDoc::new();
                apply_preset_to_doc_for_ram(&mut doc, EXP_CRISP_RT_ID, &hw, ram_mib).unwrap();

                assert_eq!(doc.get("meta", "console").and_then(LmbValue::as_str), Some("series-s"));
                assert_eq!(doc.get("graphics", "upscaler").and_then(LmbValue::as_str), Some(exp_up));
                assert_eq!(doc.get("graphics", "rt_ultra").and_then(LmbValue::as_str), Some("crisp"));
                assert_eq!(doc.get("graphics", "sharpening").and_then(LmbValue::as_str), Some("0.3"));
                assert_eq!(
                    doc.get("graphics", "dlss_preset").and_then(LmbValue::as_str),
                    Some(exp_dlss_preset)
                );
                assert_eq!(
                    doc.get("graphics", "ray_reconstruction").and_then(LmbValue::as_bool),
                    Some(false)
                );
                assert_eq!(doc.get("graphics", "rr_raw").and_then(LmbValue::as_bool), Some(false));
                assert_eq!(doc.get("graphics", "vram_limit").and_then(LmbValue::as_str), Some("85"));
                assert_eq!(doc.get("graphics", "fg_backend").and_then(LmbValue::as_str), Some(exp_fg));
                assert_eq!(doc.get("graphics", "fg_multiplier").and_then(LmbValue::as_str), Some("2x"));
                assert_ne!(doc.get("graphics", "fg_backend").and_then(LmbValue::as_str), Some("mvfg"));

                if ram_mib > LOW_RAM_LIMIT_MIB {
                    assert_eq!(doc.get("graphics", "low_memory").and_then(LmbValue::as_str), Some("auto"));
                    assert_eq!(
                        doc.get("graphics", "stream_budget").and_then(LmbValue::scalar_text).as_deref(),
                        Some("3600")
                    );
                } else {
                    assert_eq!(doc.get("graphics", "low_memory").and_then(LmbValue::as_str), Some("on"));
                    assert_eq!(
                        doc.get("graphics", "stream_budget").and_then(LmbValue::scalar_text).as_deref(),
                        Some("3600")
                    );
                }

                assert_eq!(
                    detect_active_preset_with_overlay_for_ram(&doc, &hw, ram_mib),
                    EXP_CRISP_RT_ID,
                    "gpu={gpu} ram={ram_mib}"
                );
                assert_ne!(recommend_preset(&hw), EXP_CRISP_RT_ID);

                // Fallback fg_backend="auto" (e.g. missing libxess_fg.dll) still detects cleanly.
                let mut auto_fg_doc = doc.clone();
                auto_fg_doc.set("graphics", "fg_backend", "auto");
                assert_eq!(
                    detect_active_preset_with_overlay_for_ram(&auto_fg_doc, &hw, ram_mib),
                    EXP_CRISP_RT_ID
                );
            }
        }
    }

    #[test]
    fn exp_ray_recon_roundtrips_metadata_and_edit_behavior() {
        let dir = tempdir().unwrap();
        let mut rtx3070 = sample_hw(
            "NVIDIA GeForce RTX 3070",
            "ampere",
            8,
            "Intel Core i5-14400F",
            16,
        );
        rtx3070.vendor_id = Some(0x10de);
        assert_ne!(recommend_preset(&rtx3070), EXP_RAY_RECON_ID);

        let state = apply_preset(dir.path(), EXP_RAY_RECON_ID, &rtx3070, false).unwrap();
        assert_eq!(state.presets.len(), 8);
        assert_eq!(state.active_preset, EXP_RAY_RECON_ID);

        for (id, min_v, rec_v) in [(EXP_CRISP_RT_ID, 6.0, 8.0), (EXP_RAY_RECON_ID, 8.0, 10.0)] {
            let dto = state.presets.iter().find(|p| p.id == id).unwrap();
            assert!(dto.experimental);
            assert!(dto.manual_opt_in);
            assert!(!dto.recommended);
            assert_eq!(dto.min_vram_gb, min_v);
            assert_eq!(dto.recommended_vram_gb, rec_v);
            assert_eq!(dto.tier_id, id);
            assert_eq!(dto.console, "series-s");
        }
        for id in [
            ULTRA_LOW_6GB_ID,
            "low_spec_8gb",
            "series_s",
            "series_x",
            "ps5_pro",
            "high_end_pc",
        ] {
            let dto = state.presets.iter().find(|p| p.id == id).unwrap();
            assert!(!dto.experimental);
        }

        let doc = load_doc(dir.path()).unwrap();
        assert_eq!(doc.get("graphics", "upscaler").and_then(LmbValue::as_str), Some("dlss"));
        assert_eq!(
            doc.get("graphics", "ray_reconstruction").and_then(LmbValue::as_bool),
            Some(true)
        );
        assert_eq!(doc.get("graphics", "rr_raw").and_then(LmbValue::as_bool), Some(true));
        assert_eq!(doc.get("graphics", "rt_ultra").and_then(LmbValue::as_str), Some("crisp"));
        assert_eq!(doc.get("graphics", "rr_mode").and_then(LmbValue::as_str), Some("default"));
        assert_eq!(doc.get("graphics", "dlss_preset").and_then(LmbValue::as_str), Some("default"));
        assert_eq!(doc.get("graphics", "vram_limit").and_then(LmbValue::as_str), Some("85"));
        assert_eq!(doc.get("graphics", "fg_backend").and_then(LmbValue::as_str), Some("xess"));
        assert_eq!(doc.get("graphics", "fg_multiplier").and_then(LmbValue::as_str), Some("2x"));

        // UserPersonal edits preserve the experimental preset badge.
        let after_personal = set_values(
            dir.path(),
            &[
                LmbValuePatch {
                    section: "ui".into(),
                    key: "perf_overlay".into(),
                    value: Some("medium".into()),
                },
                LmbValuePatch {
                    section: "display".into(),
                    key: "frame_rate".into(),
                    value: Some("60".into()),
                },
            ],
            &rtx3070,
            false,
        )
        .unwrap();
        assert_eq!(after_personal.active_preset, EXP_RAY_RECON_ID);

        // Quality edit (rt_ultra = off) flips active preset to "custom".
        let after_quality = set_values(
            dir.path(),
            &[LmbValuePatch {
                section: "graphics".into(),
                key: "rt_ultra".into(),
                value: Some("off".into()),
            }],
            &rtx3070,
            false,
        )
        .unwrap();
        assert_eq!(after_quality.active_preset, "custom");

        // Same check on exp_crisp_rt: Quality edit (rt_ultra = off) flips to "custom".
        let c0 = apply_preset(dir.path(), EXP_CRISP_RT_ID, &rtx3070, false).unwrap();
        assert_eq!(c0.active_preset, EXP_CRISP_RT_ID);
        let c1 = set_values(
            dir.path(),
            &[LmbValuePatch {
                section: "graphics".into(),
                key: "rt_ultra".into(),
                value: Some("off".into()),
            }],
            &rtx3070,
            false,
        )
        .unwrap();
        assert_eq!(c1.active_preset, "custom");

        // Non-NVIDIA hardware requesting exp_ray_recon still writes upscaler="dlss" strictly.
        let mut amd = sample_hw("AMD Radeon RX 7800 XT", "rdna3", 16, "AMD Ryzen 7 7800X3D", 16);
        amd.vendor_id = Some(0x1002);
        let mut amd_doc = LmbDoc::new();
        apply_preset_to_doc_for_ram(&mut amd_doc, EXP_RAY_RECON_ID, &amd, 16_384).unwrap();
        assert_eq!(amd_doc.get("graphics", "upscaler").and_then(LmbValue::as_str), Some("dlss"));
        assert_eq!(amd_doc.get("graphics", "fg_backend").and_then(LmbValue::as_str), Some("fsr"));
        assert_eq!(
            detect_active_preset_with_overlay_for_ram(&amd_doc, &amd, 16_384),
            EXP_RAY_RECON_ID
        );

        // mvfg is never detected as an experimental preset (even if matches_exp_fg_backend were given "mvfg").
        assert!(!matches_exp_fg_backend(
            &{
                let mut d = amd_doc.clone();
                d.set("graphics", "fg_backend", "mvfg");
                d
            },
            "mvfg"
        ));
        let mut mvfg_doc = amd_doc.clone();
        mvfg_doc.set("graphics", "fg_backend", "mvfg");
        assert_eq!(
            detect_active_preset_with_overlay_for_ram(&mvfg_doc, &rtx3070, 16_384),
            "custom"
        );

        // Malformed rr_raw string must NOT silently detect as exp_crisp_rt.
        let mut bad_bool_doc = LmbDoc::new();
        apply_preset_to_doc_for_ram(&mut bad_bool_doc, EXP_CRISP_RT_ID, &rtx3070, 16_384).unwrap();
        bad_bool_doc.set("graphics", "rr_raw", "maybe");
        assert_eq!(
            detect_active_preset_with_overlay_for_ram(&bad_bool_doc, &rtx3070, 16_384),
            "custom"
        );
    }

    #[test]
    fn stale_8gb_memory_settings_repaired_on_8gb_vram_32gb_ram_when_not_6gb_preset() {
        let mut hw_8gb = sample_hw(
            "NVIDIA GeForce RTX 3070",
            "ampere",
            8,
            "Intel Core i5-14400F",
            16,
        );
        // Simulate real Windows DXGI reported VRAM (~7.8 GiB >= 7.5 GiB).
        hw_8gb.vram_bytes = Some((78u64 * (1 << 30)) / 10);

        let mut doc = LmbDoc::new();
        apply_preset_to_doc_for_ram(&mut doc, "low_spec_8gb", &hw_8gb, 16_384).unwrap();
        doc.set("graphics", "stream_budget", LmbValue::Int(2880));
        doc.set("graphics", "low_memory", "on");

        // 16 GiB RAM must NOT trigger repair.
        assert!(!repair_stale_8gb_memory_in_doc_for_ram(
            &mut doc,
            &hw_8gb,
            16_384,
            "low_spec_8gb",
            Some("optimized-rtx-20-30"),
            "profile",
        ));
        assert_eq!(
            doc.get("graphics", "stream_budget")
                .and_then(LmbValue::scalar_text)
                .as_deref(),
            Some("2880")
        );

        // 6 GB VRAM (< 7.5 GiB) must NOT trigger repair even on 32 GiB RAM.
        let hw_6gb = sample_hw(
            "NVIDIA GeForce GTX 1660 Super",
            "turing",
            6,
            "Intel Core i5-12400F",
            12,
        );
        assert!(!repair_stale_8gb_memory_in_doc_for_ram(
            &mut doc,
            &hw_6gb,
            32_768,
            "low_spec_8gb",
            Some("optimized-rtx-20-30"),
            "profile",
        ));

        // 8 GB (>= 7.5 GiB) + 32 GiB RAM + non-6GB tier repairs to 3600 + auto.
        let repaired = repair_stale_8gb_memory_in_doc_for_ram(
            &mut doc,
            &hw_8gb,
            32_768,
            "low_spec_8gb",
            Some("optimized-rtx-20-30"),
            "profile",
        );
        assert!(repaired);
        assert_eq!(
            doc.get("graphics", "stream_budget")
                .and_then(LmbValue::scalar_text)
                .as_deref(),
            Some("3600")
        );
        assert_eq!(
            doc.get("graphics", "low_memory")
                .and_then(LmbValue::scalar_text)
                .as_deref(),
            Some("auto")
        );
        assert!(!is_low_memory_for_ram(&doc, 32_768));
        // Visual quality keys remain untouched.
        assert_eq!(
            doc.get("raw_block", "texture_quality")
                .and_then(LmbValue::scalar_text)
                .as_deref(),
            Some("high")
        );

        // Re-running repair is idempotent.
        assert!(!repair_stale_8gb_memory_in_doc_for_ram(
            &mut doc,
            &hw_8gb,
            32_768,
            "low_spec_8gb",
            Some("optimized-rtx-20-30"),
            "profile",
        ));
    }

    #[test]
    fn ultra_low_6gb_and_6gb_tiers_are_never_clobbered_by_8gb_repair() {
        let dir = tempdir().unwrap();
        let hw_8gb = sample_hw(
            "NVIDIA GeForce RTX 3070",
            "ampere",
            8,
            "Intel Core i5-14400F",
            16,
        );
        // Even if ultra_low_6gb is explicitly applied on an 8 GB + 32 GB machine,
        // repair MUST preserve stream_budget=2880 and low_memory="on".
        apply_preset(dir.path(), ULTRA_LOW_6GB_ID, &hw_8gb, false).unwrap();
        let mut ultra_doc = load_doc(dir.path()).unwrap();
        assert!(!repair_stale_8gb_memory_in_doc_for_ram(
            &mut ultra_doc,
            &hw_8gb,
            32_768,
            "low_spec_8gb",
            Some("optimized-rtx-20-30"),
            "auto",
        ));
        assert_eq!(
            ultra_doc
                .get("graphics", "stream_budget")
                .and_then(LmbValue::scalar_text)
                .as_deref(),
            Some("2880")
        );
        assert_eq!(
            ultra_doc
                .get("graphics", "low_memory")
                .and_then(LmbValue::scalar_text)
                .as_deref(),
            Some("on")
        );
        assert_eq!(
            detect_active_preset_with_overlay_for_ram(&ultra_doc, &hw_8gb, 32_768),
            ULTRA_LOW_6GB_ID
        );

        // Explicit 6 GB hardware_tier / active_profile / auto_tune_mode also block repair.
        let mut custom_doc = LmbDoc::new();
        apply_preset_to_doc_for_ram(&mut custom_doc, "low_spec_8gb", &hw_8gb, 16_384).unwrap();
        custom_doc.set("graphics", "stream_budget", LmbValue::Int(2880));
        custom_doc.set("graphics", "low_memory", "on");

        for (tier, prof, tune) in [
            ("ultra_low_6gb", None, "auto"),
            ("6gb-weak-cpu", None, "auto"),
            ("low_spec_8gb", Some("6gb-weak-cpu"), "auto"),
            ("low_spec_8gb", Some("ultra_low_6gb"), "auto"),
            ("low_spec_8gb", None, "6gb-weak-cpu"),
        ] {
            assert!(
                !repair_stale_8gb_memory_in_doc_for_ram(
                    &mut custom_doc,
                    &hw_8gb,
                    32_768,
                    tier,
                    prof,
                    tune,
                ),
                "tier={tier} prof={prof:?} tune={tune}"
            );
            assert_eq!(
                custom_doc
                    .get("graphics", "stream_budget")
                    .and_then(LmbValue::scalar_text)
                    .as_deref(),
                Some("2880")
            );
            assert_eq!(
                custom_doc
                    .get("graphics", "low_memory")
                    .and_then(LmbValue::scalar_text)
                    .as_deref(),
                Some("on")
            );
        }
    }
}
