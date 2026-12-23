use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};

use crate::{
    bindings,
    config::{Config, Theme},
    pcsetup::{GpuTier, classify_gpu_tier},
    settings,
};

pub const SCHEMA_VERSION: u32 = 1;
pub const MAX_IMPORT_BYTES: u64 = 512 * 1024;
pub const MAX_SLUG_LEN: usize = 64;
pub const UNDO_SNAPSHOT_ID: &str = "_last-before-switch";
pub const CHANNEL_BACKUP_ID: &str = "_last-before-channel-switch";
pub const OPTIMIZED_RTX_20_30_ID: &str = "optimized-rtx-20-30";
pub const OPTIMIZED_RTX_40_50_ID: &str = "optimized-rtx-40-50";
pub const LEGACY_OPTIMIZED_PROFILE_ID: &str = "optimized";
pub const LOCKED_PROFILE_IDS: &[&str] = &[OPTIMIZED_RTX_20_30_ID, OPTIMIZED_RTX_40_50_ID];
pub const OPTIMIZED_PROFILE_REVISION: u32 = 4;
const OPTIMIZED_DELETED_TOMBSTONE: &str = ".optimized-deleted";
const FORBIDDEN_SETTINGS_KEYS: &[&str] = &[
    "hdr_*",
    "vignette",
    "aim_vignette",
    "depth_of_field",
    "panel_scale",
    "perf_alerts",
    "first_person*",
    "display_mode",
    "hud_*",
    "language",
    "overlay_style",
    "hdr",
    "card_budget",
];
const PROFILE_OWNED_SECTIONS: &[&str] = &["picture", "untested"];

const OPTIMIZED_COMMON_PICTURE_BODY: &str = "\
motion_blur = off\n\
upscaler = dlss\n\
upscaler_sharpening = 0.2\n\
ray_reconstruction = off\n\
frame_warp = off\n";

const OPTIMIZED_BASE_PICTURE_SUFFIX_AND_UNTESTED: &str = "\
reflex = boost\n\
\n\
[untested]\n\
small_cull_threshold = 4\n\
bvh_quality = low\n";

fn optimized_rtx_20_30_settings_ini() -> String {
    format!(
        "[picture]\nframe_rate = 40\n{OPTIMIZED_COMMON_PICTURE_BODY}upscaler_mode = balanced\n\
dlss_preset = K\n\
dlss_int8 = off\n\
texture_detail = 1 level down\n\
frame_generation = 2x\n\
frame_generator = xess\n\
xess_fg = 2\n\
{OPTIMIZED_BASE_PICTURE_SUFFIX_AND_UNTESTED}async_compute_enabled = off\n"
    )
}

fn optimized_settings_ini(frame_generator: &str) -> String {
    format!(
        "[picture]\nframe_rate = unlimited\n{OPTIMIZED_COMMON_PICTURE_BODY}upscaler_mode = quality\n\
dlss_preset = K\n\
dlss_int8 = off\n\
texture_detail = default\n\
frame_generation = 2x\n\
frame_generator = {frame_generator}\n\
{OPTIMIZED_BASE_PICTURE_SUFFIX_AND_UNTESTED}async_compute_enabled = off\n"
    )
}

fn default_schema_version() -> u32 {
    SCHEMA_VERSION
}

fn default_track_hint() -> String {
    "stable".into()
}

fn default_true() -> bool {
    true
}

/// Distinguishes an absent JSON field (`None`, leave live config untouched),
/// an explicit JSON `null` (`Some(None)`, reset live config to Auto), and a
/// concrete value (`Some(Some(v))`).
fn deserialize_optional_budget<'de, D>(deserializer: D) -> Result<Option<Option<u64>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(Some(Option::<u64>::deserialize(deserializer)?))
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ProfileLauncherSettings {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub console: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolution: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upscaler: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dlss_preset: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dlss_int8: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame_generator: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub use_mfg_unlocker: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subrender_workers: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub async_compute: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lazy_pipelines: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prepare_mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_mode: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_optional_budget"
    )]
    pub kept_mips_mb: Option<Option<u64>>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_optional_budget"
    )]
    pub stream_budget: Option<Option<u64>>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_optional_budget"
    )]
    pub card_budget: Option<Option<u64>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rain_fix: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub weather_fix: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_cores_policy: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_optional_budget"
    )]
    pub dstorage_cache_gb: Option<Option<u64>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub simple_mode: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_tune_mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arabic_mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arabic_font: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub theme: Option<Theme>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

impl ProfileLauncherSettings {
    pub fn from_config(config: &Config, settings_ini: Option<&str>) -> Self {
        let upscaler = settings_ini.and_then(|text| settings::parse(text).get("upscaler").cloned());
        Self {
            console: Some(config.launch.console.clone()),
            resolution: Some(config.launch.resolution.clone()),
            upscaler,
            dlss_preset: Some(config.launch.dlss_preset.clone()),
            dlss_int8: None,
            rt: Some(config.launch.rt.clone()),
            frame_generator: Some(config.launch.frame_generator.clone()),
            use_mfg_unlocker: None,
            subrender_workers: Some(config.launch.subrender_workers),
            async_compute: Some(config.launch.async_compute),
            lazy_pipelines: Some(config.launch.lazy_pipelines),
            prepare_mode: Some(config.launch.prepare_mode.clone()),
            memory_mode: Some(config.launch.memory_mode.clone()),
            kept_mips_mb: Some(config.launch.kept_mips_mb),
            stream_budget: Some(config.launch.stream_budget),
            card_budget: Some(config.launch.card_budget),
            rain_fix: Some(config.launch.rain_fix),
            weather_fix: Some(config.launch.weather_fix),
            cpu_cores_policy: Some(config.launch.cpu_cores_policy.clone()),
            dstorage_cache_gb: Some(config.launch.dstorage_cache_gb),
            simple_mode: None,
            auto_tune_mode: Some(config.auto_tune_mode.clone()),
            arabic_mode: None,
            arabic_font: None,
            theme: None,
            extra: BTreeMap::new(),
        }
    }

    pub fn merge_into(&self, config: &mut Config) {
        if let Some(console) = &self.console
            && !console.is_empty()
        {
            config.launch.console = console.clone();
        }
        if let Some(resolution) = &self.resolution
            && !resolution.is_empty()
        {
            config.launch.resolution = resolution.clone();
        }
        if let Some(dlss_preset) = &self.dlss_preset
            && !dlss_preset.is_empty()
        {
            config.launch.dlss_preset = dlss_preset.clone();
        }
        if let Some(rt) = &self.rt
            && !rt.is_empty()
        {
            config.launch.rt = rt.clone();
        }
        if let Some(frame_generator) = &self.frame_generator
            && !frame_generator.is_empty()
        {
            config.launch.frame_generator = frame_generator.clone();
        }
        if let Some(workers) = self.subrender_workers
            && matches!(workers, 0 | 5..=8)
        {
            config.launch.subrender_workers = workers;
        }
        if let Some(async_compute) = self.async_compute {
            config.launch.async_compute = async_compute;
        }
        if let Some(lazy_pipelines) = self.lazy_pipelines {
            config.launch.lazy_pipelines = lazy_pipelines;
        }
        if let Some(prepare_mode) = &self.prepare_mode
            && !prepare_mode.is_empty()
        {
            config.launch.prepare_mode = prepare_mode.clone();
        }
        if let Some(memory_mode) = &self.memory_mode
            && !memory_mode.is_empty()
        {
            config.launch.memory_mode = memory_mode.clone();
        }
        if let Some(kept_mips_mb) = self.kept_mips_mb {
            config.launch.kept_mips_mb = kept_mips_mb;
        }
        if let Some(stream_budget) = self.stream_budget {
            config.launch.stream_budget = stream_budget;
        }
        if let Some(card_budget) = self.card_budget {
            config.launch.card_budget = card_budget;
        }
        if let Some(rain_fix) = self.rain_fix {
            config.launch.rain_fix = rain_fix;
        }
        if let Some(weather_fix) = self.weather_fix {
            config.launch.weather_fix = weather_fix;
        }
        if let Some(cpu_cores_policy) = &self.cpu_cores_policy
            && !cpu_cores_policy.is_empty()
        {
            config.launch.cpu_cores_policy = cpu_cores_policy.clone();
        }
        if let Some(dstorage_cache_gb) = self.dstorage_cache_gb {
            config.launch.dstorage_cache_gb = dstorage_cache_gb;
        }
        if let Some(auto_tune_mode) = &self.auto_tune_mode
            && !auto_tune_mode.is_empty()
        {
            config.auto_tune_mode = auto_tune_mode.clone();
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ProfileAppPrefs {
    pub language: Option<String>,
    pub audio_muted: Option<bool>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct UserProfile {
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    pub id: String,
    pub name: String,
    pub created_at: String,
    pub updated_at: String,
    #[serde(default = "default_track_hint")]
    pub track_hint: String,
    #[serde(default = "default_true")]
    pub include_keybinds: bool,
    #[serde(default)]
    pub is_built_in: bool,
    #[serde(default)]
    pub read_only: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile_revision: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_profile: Option<String>,
    pub launcher: ProfileLauncherSettings,
    pub settings_ini: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lmb_toml: Option<String>,
    pub menu_style_ini: Option<String>,
    pub bindings_ini: Option<String>,
    pub app_prefs: Option<ProfileAppPrefs>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

impl Default for UserProfile {
    fn default() -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            id: String::new(),
            name: String::new(),
            created_at: String::new(),
            updated_at: String::new(),
            track_hint: default_track_hint(),
            include_keybinds: true,
            is_built_in: false,
            read_only: false,
            profile_revision: None,
            active_profile: None,
            launcher: ProfileLauncherSettings::default(),
            settings_ini: None,
            lmb_toml: None,
            menu_style_ini: None,
            bindings_ini: None,
            app_prefs: None,
            extra: BTreeMap::new(),
        }
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProfileListResult {
    pub profiles: Vec<UserProfile>,
    pub active_profile: Option<String>,
    pub has_undo_snapshot: bool,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProfileApplyResult {
    pub profile: UserProfile,
    pub applied_keybinds: bool,
    pub warnings: Vec<String>,
}

fn profiles_dir(base: &Path) -> PathBuf {
    base.join("profiles")
}

fn profile_path(base: &Path, id: &str) -> PathBuf {
    profiles_dir(base).join(format!("{id}.json"))
}

pub fn is_locked_profile(id: &str) -> bool {
    LOCKED_PROFILE_IDS
        .iter()
        .any(|locked| id.eq_ignore_ascii_case(locked))
        || id.eq_ignore_ascii_case(LEGACY_OPTIMIZED_PROFILE_ID)
}

fn is_reserved_slug(id: &str) -> bool {
    id.eq_ignore_ascii_case(UNDO_SNAPSHOT_ID) || id.eq_ignore_ascii_case(CHANNEL_BACKUP_ID)
}

fn is_forbidden_settings_key(key: &str) -> bool {
    FORBIDDEN_SETTINGS_KEYS
        .iter()
        .any(|k| key.trim().eq_ignore_ascii_case(k))
}

fn is_profile_owned_section(section: &str) -> bool {
    PROFILE_OWNED_SECTIONS
        .iter()
        .any(|s| section.eq_ignore_ascii_case(s))
}

fn filter_settings_ini(text: &str) -> String {
    let mut kept = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if !trimmed.starts_with(';')
            && !trimmed.starts_with('#')
            && !trimmed.starts_with('[')
            && let Some((key, _)) = trimmed.split_once('=')
            && is_forbidden_settings_key(key)
        {
            continue;
        }
        kept.push(line);
    }
    if kept.is_empty() {
        String::new()
    } else {
        let mut out = kept.join("\n");
        if text.ends_with('\n') {
            out.push('\n');
        }
        out
    }
}

pub fn validate_user_slug(id: &str) -> Result<String> {
    let trimmed = id.trim();
    ensure!(!trimmed.is_empty(), "Profile ID cannot be empty");
    ensure!(trimmed.len() <= MAX_SLUG_LEN, "Profile ID is too long");
    ensure!(
        trimmed != "." && trimmed != "..",
        "Profile ID cannot be '.' or '..'"
    );
    ensure!(
        !trimmed.contains('/') && !trimmed.contains('\\'),
        "Profile ID cannot contain path separators"
    );
    ensure!(
        !is_reserved_slug(trimmed),
        "Profile ID '{trimmed}' is reserved"
    );
    ensure!(
        trimmed
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_'),
        "Profile ID may only contain lowercase ASCII letters, digits, hyphens, and underscores"
    );
    Ok(trimmed.to_owned())
}

pub fn slugify_name(name: &str) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in name.trim().chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if ch == '-' || ch == '_' || ch.is_whitespace() {
            if !out.is_empty() && !prev_dash {
                out.push('-');
                prev_dash = true;
            }
        }
        if out.len() >= MAX_SLUG_LEN {
            break;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    if out.is_empty() || out == "." || out == ".." || is_reserved_slug(&out) {
        let mut hash: u64 = 0xcbf29ce484222325;
        for b in name.as_bytes() {
            hash ^= u64::from(*b);
            hash = hash.wrapping_mul(0x100000001b3);
        }
        return format!("profile-{:08x}", (hash & 0xffff_ffff) as u32);
    }
    out
}

fn now_timestamp() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    format!("{secs}")
}

fn atomic_write_bytes(path: &Path, bytes: &[u8]) -> Result<()> {
    use std::io::Write;
    let parent = path
        .parent()
        .context("Profile path has no parent directory")?;
    fs::create_dir_all(parent).with_context(|| format!("Creating {}", parent.display()))?;
    let mut tmp = tempfile::NamedTempFile::new_in(parent)
        .with_context(|| format!("Creating temp file in {}", parent.display()))?;
    tmp.write_all(bytes)
        .with_context(|| format!("Writing temp file for {}", path.display()))?;
    tmp.as_file()
        .sync_all()
        .with_context(|| format!("Syncing temp file for {}", path.display()))?;
    tmp.persist(path)
        .map_err(|e| anyhow::anyhow!("Renaming temp file to {}: {}", path.display(), e.error))?;
    Ok(())
}

fn parse_ini_sections(text: &str) -> (Vec<String>, BTreeMap<String, Vec<(String, String)>>) {
    let mut order = Vec::new();
    let mut sections: BTreeMap<String, Vec<(String, String)>> = BTreeMap::new();
    let mut current = String::new();
    for raw in text.lines() {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.starts_with(';') || trimmed.starts_with('#') {
            continue;
        }
        if let Some(name) = trimmed.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            current = name.trim().to_ascii_lowercase();
            if !sections.contains_key(&current) {
                order.push(current.clone());
                sections.insert(current.clone(), Vec::new());
            }
            continue;
        }
        if let Some((key, val)) = trimmed.split_once('=') {
            let k = key.trim().to_owned();
            let v = val.trim().to_owned();
            if !sections.contains_key(&current) {
                order.push(current.clone());
                sections.insert(current.clone(), Vec::new());
            }
            let entries = sections.entry(current.clone()).or_default();
            if let Some(existing) = entries.iter_mut().find(|(ek, _)| ek.eq_ignore_ascii_case(&k)) {
                existing.1 = v;
            } else {
                entries.push((k, v));
            }
        }
    }
    (order, sections)
}

fn merge_settings_ini(live_text: Option<&str>, profile_text: &str) -> String {
    let sanitized_profile = filter_settings_ini(profile_text);
    let (section_order, profile_sections) = parse_ini_sections(&sanitized_profile);
    let Some(live) = live_text else {
        return sanitized_profile;
    };

    let mut applied: std::collections::BTreeSet<(String, String)> =
        std::collections::BTreeSet::new();
    let mut out_lines: Vec<String> = Vec::new();
    let mut current = String::new();

    let flush_remaining = |sec: &str,
                           lines: &mut Vec<String>,
                           applied: &mut std::collections::BTreeSet<(String, String)>| {
        if let Some(entries) = profile_sections.get(sec) {
            for (k, v) in entries {
                let marker = (sec.to_owned(), k.to_ascii_lowercase());
                if applied.insert(marker) {
                    lines.push(format!("{k} = {v}"));
                }
            }
        }
    };

    for raw in live.lines() {
        let trimmed = raw.trim();
        if let Some(name) = trimmed.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            flush_remaining(&current, &mut out_lines, &mut applied);
            current = name.trim().to_ascii_lowercase();
            out_lines.push(raw.to_owned());
            continue;
        }
        if !trimmed.starts_with(';')
            && !trimmed.starts_with('#')
            && let Some((key, _)) = raw.split_once('=')
        {
            let k_trim = key.trim();
            let k_low = k_trim.to_ascii_lowercase();
            if is_forbidden_settings_key(k_trim) {
                out_lines.push(raw.to_owned());
                continue;
            }
            if let Some(entries) = profile_sections.get(&current) {
                if let Some((_, new_val)) = entries
                    .iter()
                    .find(|(ek, _)| ek.eq_ignore_ascii_case(k_trim))
                {
                    if applied.insert((current.clone(), k_low)) {
                        out_lines.push(format!("{k_trim} = {new_val}"));
                    }
                    continue;
                }
            }
            if is_profile_owned_section(&current) {
                continue;
            }
        }
        out_lines.push(raw.to_owned());
    }
    flush_remaining(&current, &mut out_lines, &mut applied);

    for sec in section_order {
        let Some(entries) = profile_sections.get(&sec) else {
            continue;
        };
        let remaining: Vec<&(String, String)> = entries
            .iter()
            .filter(|(k, _)| !applied.contains(&(sec.clone(), k.to_ascii_lowercase())))
            .collect();
        if remaining.is_empty() {
            continue;
        }
        if !out_lines.is_empty() && !out_lines.last().is_some_and(|l| l.trim().is_empty()) {
            out_lines.push(String::new());
        }
        if !sec.is_empty() {
            out_lines.push(format!("[{sec}]"));
        }
        for (k, v) in remaining {
            applied.insert((sec.clone(), k.to_ascii_lowercase()));
            out_lines.push(format!("{k} = {v}"));
        }
    }

    let mut result = out_lines.join("\n");
    result.push('\n');
    result
}

fn canonical_optimized_profile(
    id: &str,
    name: &str,
    frame_generator: &str,
    settings_ini: String,
    created_at: String,
    updated_at: String,
) -> UserProfile {
    UserProfile {
        schema_version: SCHEMA_VERSION,
        id: id.into(),
        name: name.into(),
        created_at,
        updated_at,
        track_hint: "experimental".into(),
        include_keybinds: false,
        is_built_in: true,
        read_only: true,
        profile_revision: Some(OPTIMIZED_PROFILE_REVISION),
        active_profile: None,
        launcher: ProfileLauncherSettings {
            console: Some("series-s".into()),
            resolution: Some("1920x1080".into()),
            rt: Some("hardware".into()),
            frame_generator: Some(frame_generator.into()),
            dlss_preset: Some("default".into()),
            subrender_workers: Some(8),
            async_compute: Some(false),
            lazy_pipelines: Some(false),
            prepare_mode: Some("full".into()),
            memory_mode: Some("auto".into()),
            kept_mips_mb: Some(None),
            stream_budget: Some(None),
            card_budget: Some(None),
            rain_fix: Some(true),
            weather_fix: Some(false),
            cpu_cores_policy: Some("fast".into()),
            dstorage_cache_gb: Some(None),
            auto_tune_mode: Some("profile".into()),
            ..ProfileLauncherSettings::default()
        },
        settings_ini: Some(settings_ini),
        lmb_toml: None,
        menu_style_ini: None,
        bindings_ini: None,
        app_prefs: None,
        extra: BTreeMap::new(),
    }
}

fn matches_canonical_profile(existing: &UserProfile, canonical: &UserProfile) -> bool {
    existing.schema_version == canonical.schema_version
        && existing.id == canonical.id
        && existing.name == canonical.name
        && existing.track_hint == canonical.track_hint
        && existing.include_keybinds == canonical.include_keybinds
        && existing.is_built_in == canonical.is_built_in
        && existing.read_only == canonical.read_only
        && existing.profile_revision == canonical.profile_revision
        && existing.active_profile == canonical.active_profile
        && existing.launcher == canonical.launcher
        && existing.settings_ini == canonical.settings_ini
        && existing.lmb_toml == canonical.lmb_toml
        && existing.menu_style_ini == canonical.menu_style_ini
        && existing.bindings_ini == canonical.bindings_ini
        && existing.app_prefs == canonical.app_prefs
        && existing.extra == canonical.extra
}

pub fn ensure_optimized_profiles(base: &Path) {
    let dir = profiles_dir(base);
    let specs = [
        (
            OPTIMIZED_RTX_20_30_ID,
            "optimized (rtx 20/30)",
            "series-s",
            "xess",
            optimized_rtx_20_30_settings_ini(),
        ),
        (
            OPTIMIZED_RTX_40_50_ID,
            "optimized (rtx 40/50)",
            "series-x",
            "dlss",
            optimized_settings_ini("dlss"),
        ),
    ];

    let now = now_timestamp();
    let mut all_ready = true;
    let mut to_migrate: Vec<(&str, UserProfile)> = Vec::new();
    for (id, name, console, frame_gen, settings_ini) in specs {
        let path = profile_path(base, id);
        let existing = if path.is_file() {
            read_profile_file(&path).ok()
        } else {
            None
        };
        let created_at = existing
            .as_ref()
            .filter(|p| !p.created_at.is_empty())
            .map(|p| p.created_at.clone())
            .unwrap_or_else(|| now.clone());
        let mut canonical = canonical_optimized_profile(
            id,
            name,
            frame_gen,
            settings_ini,
            created_at,
            now.clone(),
        );
        canonical.launcher.console = Some(console.into());
        canonical.launcher.dlss_preset = Some("K".into());
        canonical.launcher.dlss_int8 = Some("off".into());
        let needs_write = match &existing {
            Some(p) => !matches_canonical_profile(p, &canonical),
            None => true,
        };
        if needs_write && write_profile_file(&path, &canonical).is_err() {
            all_ready = false;
        }
        if (id == OPTIMIZED_RTX_20_30_ID || id == OPTIMIZED_RTX_40_50_ID)
            && existing
                .as_ref()
                .is_some_and(|p| p.profile_revision.unwrap_or(0) < OPTIMIZED_PROFILE_REVISION)
        {
            to_migrate.push((id, canonical));
        }
        if !path.is_file() {
            all_ready = false;
        }
    }

    if all_ready {
        let tombstone = dir.join(OPTIMIZED_DELETED_TOMBSTONE);
        if tombstone.is_file() {
            let _ = fs::remove_file(&tombstone);
        }
        let legacy_path = profile_path(base, LEGACY_OPTIMIZED_PROFILE_ID);
        if legacy_path.is_file() {
            let _ = fs::remove_file(&legacy_path);
        }
    }

    if let Ok(live) = Config::load(base)
        && live.auto_tune_mode == "profile"
        && let Some((id, canonical)) = to_migrate
            .into_iter()
            .find(|(id, _)| live.active_profile.as_deref() == Some(*id))
    {
        let _ = apply_snapshot(
            base,
            &live,
            &canonical,
            ActiveProfileUpdate::Set(id),
        );
    }
}

pub fn seed_optimized_profile(base: &Path) {
    ensure_optimized_profiles(base);
}

pub fn remap_legacy_active_profile(config: &mut Config, gpu_name: Option<&str>) -> bool {
    let is_legacy = config
        .active_profile
        .as_deref()
        .is_some_and(|s| s.trim().eq_ignore_ascii_case(LEGACY_OPTIMIZED_PROFILE_ID));
    if !is_legacy {
        return false;
    }
    let is_rtx_40_50 = gpu_name.is_some_and(|name| {
        matches!(
            classify_gpu_tier(name),
            GpuTier::Rtx40 | GpuTier::Rtx50
        )
    });
    config.active_profile = Some(if is_rtx_40_50 {
        OPTIMIZED_RTX_40_50_ID.into()
    } else {
        OPTIMIZED_RTX_20_30_ID.into()
    });
    config.auto_tune_mode = "profile".into();
    true
}

fn write_profile_file(path: &Path, profile: &UserProfile) -> Result<()> {
    let mut bytes = serde_json::to_vec_pretty(profile)?;
    bytes.push(b'\n');
    atomic_write_bytes(path, &bytes)
}

fn read_profile_file(path: &Path) -> Result<UserProfile> {
    let meta = fs::metadata(path).with_context(|| format!("Reading {}", path.display()))?;
    ensure!(
        meta.len() <= MAX_IMPORT_BYTES,
        "Profile file exceeds 512 KB limit"
    );
    let bytes = fs::read(path).with_context(|| format!("Reading {}", path.display()))?;
    let json = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes);
    let profile: UserProfile =
        serde_json::from_slice(json).with_context(|| format!("Parsing {}", path.display()))?;
    Ok(profile)
}

fn read_optional_utf8(path: &Path) -> Option<String> {
    if !path.is_file() {
        return None;
    }
    let bytes = fs::read(path).ok()?;
    let stripped = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes);
    Some(String::from_utf8_lossy(stripped).into_owned())
}

fn capture_profile(
    base: &Path,
    config: &Config,
    id: String,
    name: String,
    created_at: String,
    include_keybinds: bool,
) -> UserProfile {
    capture_profile_with_port_root(base, config, id, name, created_at, include_keybinds, None)
}

fn capture_profile_with_port_root(
    base: &Path,
    config: &Config,
    id: String,
    name: String,
    created_at: String,
    include_keybinds: bool,
    port_root: Option<&Path>,
) -> UserProfile {
    let data_dir = &config.paths.data_dir;
    let settings_ini = if !data_dir.as_os_str().is_empty() {
        read_optional_utf8(&settings::path(data_dir)).map(|text| filter_settings_ini(&text))
    } else {
        None
    };
    let lmb_toml = port_root.and_then(|root| {
        let path = crate::lmb_settings::lmb_toml_path(root);
        read_optional_utf8(&path)
    });
    let bindings_ini = if include_keybinds {
        let bindings_path = bindings::resolve_path_with_data(
            &config.paths.bindings,
            &config.paths.game_dir,
            data_dir,
            base,
        );
        read_optional_utf8(&bindings_path)
    } else {
        None
    };
    let launcher = ProfileLauncherSettings::from_config(config, settings_ini.as_deref());
    let updated_at = now_timestamp();
    UserProfile {
        schema_version: SCHEMA_VERSION,
        id,
        name,
        created_at,
        updated_at,
        track_hint: config.update_channel.clone(),
        include_keybinds,
        is_built_in: false,
        read_only: false,
        profile_revision: None,
        active_profile: None,
        launcher,
        settings_ini,
        lmb_toml,
        menu_style_ini: None,
        bindings_ini,
        app_prefs: None,
        extra: BTreeMap::new(),
    }
}

pub fn backup_for_channel_switch(base: &Path, config: &Config) -> Result<()> {
    let snapshot = capture_profile(
        base,
        config,
        CHANNEL_BACKUP_ID.into(),
        "Backup before channel switch".into(),
        now_timestamp(),
        true,
    );
    write_profile_file(&profile_path(base, CHANNEL_BACKUP_ID), &snapshot)
}

pub fn list_profiles(base: &Path, config: &Config) -> Result<ProfileListResult> {
    ensure_optimized_profiles(base);
    let dir = profiles_dir(base);
    let mut profiles = Vec::new();
    if dir.is_dir() {
        for entry in fs::read_dir(&dir).with_context(|| format!("Reading {}", dir.display()))? {
            let entry = entry?;
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            if is_reserved_slug(stem) {
                continue;
            }
            if validate_user_slug(stem).is_err() {
                continue;
            }
            if let Ok(profile) = read_profile_file(&path) {
                profiles.push(profile);
            }
        }
    }
    profiles.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()).then_with(|| a.id.cmp(&b.id)));
    let has_undo_snapshot = profile_path(base, UNDO_SNAPSHOT_ID).is_file();
    Ok(ProfileListResult {
        profiles,
        active_profile: config.active_profile.clone(),
        has_undo_snapshot,
    })
}

fn deduplicate_slug(base: &Path, desired_id: &str) -> String {
    if !is_locked_profile(desired_id)
        && !is_reserved_slug(desired_id)
        && !profile_path(base, desired_id).is_file()
    {
        return desired_id.to_owned();
    }
    let mut suffix = 2u32;
    loop {
        let suffix_str = format!("-{suffix}");
        let max_base = MAX_SLUG_LEN.saturating_sub(suffix_str.len());
        let candidate = format!("{}{}", &desired_id[..desired_id.len().min(max_base)], suffix_str);
        if !is_locked_profile(&candidate)
            && !is_reserved_slug(&candidate)
            && !profile_path(base, &candidate).is_file()
        {
            return candidate;
        }
        suffix += 1;
    }
}

pub fn save_profile(
    base: &Path,
    config: &Config,
    name: &str,
    id_opt: Option<&str>,
    include_keybinds: bool,
) -> Result<UserProfile> {
    save_profile_with_port_root(base, config, name, id_opt, include_keybinds, None)
}

pub fn save_profile_with_port_root(
    base: &Path,
    config: &Config,
    name: &str,
    id_opt: Option<&str>,
    include_keybinds: bool,
    port_root: Option<&Path>,
) -> Result<UserProfile> {
    let trimmed_name = name.trim();
    ensure!(!trimmed_name.is_empty(), "Profile name cannot be empty");
    let id = match id_opt {
        Some(raw) if !raw.trim().is_empty() => {
            let trimmed = raw.trim();
            ensure!(
                !is_locked_profile(trimmed),
                "Built-in profile '{trimmed}' is read-only and cannot be overwritten"
            );
            validate_user_slug(trimmed)?
        }
        _ => deduplicate_slug(base, &slugify_name(trimmed_name)),
    };
    let path = profile_path(base, &id);
    let created_at = if path.is_file() {
        read_profile_file(&path)
            .map(|p| p.created_at)
            .unwrap_or_else(|_| now_timestamp())
    } else {
        now_timestamp()
    };
    let profile = capture_profile_with_port_root(
        base,
        config,
        id,
        trimmed_name.to_owned(),
        created_at,
        include_keybinds,
        port_root,
    );
    write_profile_file(&path, &profile)?;
    Ok(profile)
}

enum ActiveProfileUpdate<'a> {
    Set(&'a str),
    Restore(Option<String>),
}

fn migrate_profile_to_lmb_doc(
    existing_lmb: Option<&str>,
    profile: &UserProfile,
) -> Option<larp_settings_core::toml::LmbDoc> {
    use larp_settings_core::{
        registry::{RAW_BLOCK_REGISTRY, REGISTRY},
        toml::{LmbDoc, migrate_in_place},
    };

    if let Some(raw_toml) = &profile.lmb_toml {
        let mut doc = LmbDoc::parse(raw_toml);
        migrate_in_place(&mut doc);
        return Some(doc);
    }

    let ini_text = profile.settings_ini.as_deref()?;
    let sanitized = filter_settings_ini(ini_text);
    let (_, sections) = parse_ini_sections(&sanitized);
    let mut doc = existing_lmb.map(LmbDoc::parse).unwrap_or_default();

    for (sec, entries) in sections {
        for (raw_key, raw_val) in entries {
            let key_low = raw_key.trim().to_ascii_lowercase();
            let val = raw_val.trim();
            if key_low.is_empty() || val.is_empty() || is_forbidden_settings_key(&key_low) {
                continue;
            }
            if RAW_BLOCK_REGISTRY.iter().any(|r| r.key == key_low) {
                doc.set("raw_block", &key_low, val);
            } else if let Some(def) = REGISTRY.iter().find(|d| d.key == key_low) {
                doc.set(def.section, def.key, val);
            } else if sec == "untested" {
                doc.set("raw_block", &key_low, val);
            } else {
                doc.set("graphics", &key_low, val);
            }
        }
    }

    if let Some(console) = &profile.launcher.console
        && matches!(console.as_str(), "series-x" | "series-s")
    {
        doc.set("meta", "console", console.as_str());
    }
    if let Some(res) = &profile.launcher.resolution
        && !res.is_empty()
    {
        let mapped = if res.eq_ignore_ascii_case("default") {
            "match_monitor"
        } else {
            res.as_str()
        };
        doc.set("display", "resolution", mapped);
    }
    if let Some(preset) = &profile.launcher.dlss_preset
        && !preset.is_empty()
    {
        doc.set("graphics", "dlss_preset", preset.as_str());
    }
    if doc.get("graphics", "fg_backend").is_none()
        && doc.get("graphics", "frame_generator").is_none()
        && let Some(fg) = &profile.launcher.frame_generator
        && !fg.is_empty()
    {
        doc.set("graphics", "frame_generator", fg.as_str());
    }

    migrate_in_place(&mut doc);
    Some(doc)
}

fn apply_snapshot(
    base: &Path,
    config: &Config,
    profile: &UserProfile,
    active_update: ActiveProfileUpdate<'_>,
) -> Result<ProfileApplyResult> {
    apply_snapshot_with_port_root(base, config, profile, active_update, None)
}

fn apply_snapshot_with_port_root(
    base: &Path,
    config: &Config,
    profile: &UserProfile,
    active_update: ActiveProfileUpdate<'_>,
    port_root: Option<&Path>,
) -> Result<ProfileApplyResult> {
    let mut live = Config::load(base).unwrap_or_else(|_| config.clone());
    profile.launcher.merge_into(&mut live);
    match active_update {
        ActiveProfileUpdate::Set(id) => {
            live.auto_tune_mode = "profile".into();
            live.active_profile = Some(id.to_owned());
        }
        ActiveProfileUpdate::Restore(prev_active) => {
            live.active_profile = prev_active;
        }
    }
    live.save(base)?;

    let mut warnings = Vec::new();
    let data_dir = &live.paths.data_dir;
    if !data_dir.as_os_str().is_empty() {
        if let Some(ini) = &profile.settings_ini {
            let target = settings::path(data_dir);
            let live_ini = read_optional_utf8(&target);
            let merged = merge_settings_ini(live_ini.as_deref(), ini);
            if let Err(err) = atomic_write_bytes(&target, merged.as_bytes()) {
                warnings.push(format!("Could not write settings.ini: {err}"));
            }
        }
    } else if profile.settings_ini.is_some() {
        warnings.push("Data directory is not configured; skipped writing INI files.".into());
    }

    if let Some(root) = port_root {
        let lmb_target = crate::lmb_settings::lmb_toml_path(root);
        let existing_lmb = read_optional_utf8(&lmb_target);
        if let Some(doc) = migrate_profile_to_lmb_doc(existing_lmb.as_deref(), profile) {
            let payload = doc.to_toml();
            if let Err(err) = atomic_write_bytes(&lmb_target, payload.as_bytes()) {
                warnings.push(format!("Could not write lmb.toml: {err}"));
            }
        }
    }

    let mut applied_keybinds = false;
    if profile.include_keybinds
        && let Some(bindings_text) = &profile.bindings_ini
    {
        let bindings_target = bindings::resolve_path_with_data(
            &live.paths.bindings,
            &live.paths.game_dir,
            data_dir,
            base,
        );
        match atomic_write_bytes(&bindings_target, bindings_text.as_bytes()) {
            Ok(()) => applied_keybinds = true,
            Err(err) => warnings.push(format!("Could not write bindings.ini: {err}")),
        }
    }

    Ok(ProfileApplyResult {
        profile: profile.clone(),
        applied_keybinds,
        warnings,
    })
}

pub fn apply_profile(base: &Path, config: &Config, id: &str) -> Result<ProfileApplyResult> {
    apply_profile_with_port_root(base, config, id, None)
}

pub fn apply_profile_with_port_root(
    base: &Path,
    config: &Config,
    id: &str,
    port_root: Option<&Path>,
) -> Result<ProfileApplyResult> {
    let valid_id = validate_user_slug(id)?;
    let path = profile_path(base, &valid_id);
    ensure!(path.is_file(), "Profile '{valid_id}' was not found");
    let target = read_profile_file(&path)?;

    let live = Config::load(base).unwrap_or_else(|_| config.clone());
    let mut undo = capture_profile_with_port_root(
        base,
        &live,
        UNDO_SNAPSHOT_ID.into(),
        "Before last profile switch".into(),
        now_timestamp(),
        true,
        port_root,
    );
    undo.active_profile = live.active_profile.clone();
    write_profile_file(&profile_path(base, UNDO_SNAPSHOT_ID), &undo)?;

    apply_snapshot_with_port_root(
        base,
        &live,
        &target,
        ActiveProfileUpdate::Set(&target.id),
        port_root,
    )
}

pub fn rename_profile(base: &Path, id: &str, new_name: &str) -> Result<UserProfile> {
    let trimmed_id = id.trim();
    ensure!(
        !is_locked_profile(trimmed_id),
        "Built-in profile '{trimmed_id}' is read-only and cannot be renamed"
    );
    let valid_id = validate_user_slug(trimmed_id)?;
    let trimmed = new_name.trim();
    ensure!(!trimmed.is_empty(), "Profile name cannot be empty");
    let path = profile_path(base, &valid_id);
    ensure!(path.is_file(), "Profile '{valid_id}' was not found");
    let mut profile = read_profile_file(&path)?;
    profile.name = trimmed.to_owned();
    profile.updated_at = now_timestamp();
    write_profile_file(&path, &profile)?;
    Ok(profile)
}

pub fn delete_profile(base: &Path, config: &Config, id: &str) -> Result<()> {
    let trimmed_id = id.trim();
    ensure!(
        !is_locked_profile(trimmed_id),
        "Built-in profile '{trimmed_id}' is read-only and cannot be deleted"
    );
    let valid_id = validate_user_slug(trimmed_id)?;
    let path = profile_path(base, &valid_id);
    if path.is_file() {
        fs::remove_file(&path).with_context(|| format!("Deleting {}", path.display()))?;
    } else {
        bail!("Profile '{valid_id}' was not found");
    }
    if config.active_profile.as_deref() == Some(valid_id.as_str()) {
        let mut live = Config::load(base).unwrap_or_else(|_| config.clone());
        live.active_profile = None;
        let _ = live.save(base);
    }
    Ok(())
}

pub fn undo_last_switch(base: &Path, config: &Config) -> Result<ProfileApplyResult> {
    undo_last_switch_with_port_root(base, config, None)
}

pub fn undo_last_switch_with_port_root(
    base: &Path,
    config: &Config,
    port_root: Option<&Path>,
) -> Result<ProfileApplyResult> {
    let undo_path = profile_path(base, UNDO_SNAPSHOT_ID);
    ensure!(undo_path.is_file(), "No previous profile switch to undo");
    let snapshot = read_profile_file(&undo_path)?;
    apply_snapshot_with_port_root(
        base,
        config,
        &snapshot,
        ActiveProfileUpdate::Restore(snapshot.active_profile.clone()),
        port_root,
    )
}

pub fn export_profile(base: &Path, id: &str, dest_path: &Path) -> Result<()> {
    let valid_id = validate_user_slug(id)?;
    let src = profile_path(base, &valid_id);
    ensure!(src.is_file(), "Profile '{valid_id}' was not found");
    let profile = read_profile_file(&src)?;
    write_profile_file(dest_path, &profile)
}

pub fn import_profile(base: &Path, src_path: &Path) -> Result<UserProfile> {
    ensure!(src_path.is_file(), "Import file does not exist");
    let mut profile = read_profile_file(src_path)?;
    let trimmed_name = profile.name.trim();
    ensure!(!trimmed_name.is_empty(), "Imported profile has an empty name");
    let desired_id = if validate_user_slug(&profile.id).is_ok() {
        profile.id.clone()
    } else {
        slugify_name(trimmed_name)
    };
    let id = deduplicate_slug(base, &desired_id);
    profile.is_built_in = false;
    profile.read_only = false;
    profile.active_profile = None;
    profile.id = id.clone();
    profile.schema_version = SCHEMA_VERSION;
    if profile.created_at.is_empty() {
        profile.created_at = now_timestamp();
    }
    profile.updated_at = now_timestamp();
    write_profile_file(&profile_path(base, &id), &profile)?;
    Ok(profile)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEST_COUNTER: AtomicU64 = AtomicU64::new(0);

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(label: &str) -> Self {
            let n = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "dukkan-profiles-test-{}-{}-{}",
                std::process::id(),
                n,
                label
            ));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
        fn path(&self) -> &Path {
            &self.0
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn setup_config(base: &Path) -> Config {
        let data_dir = base.join("data");
        let game_dir = base.join("game");
        fs::create_dir_all(data_dir.join("7952987A")).unwrap();
        fs::create_dir_all(&game_dir).unwrap();
        fs::write(data_dir.join("7952987A").join("settings.ini"), "upscaler = dlss\n").unwrap();
        fs::write(data_dir.join("7952987A").join("menu_style.ini"), "style = dark\n").unwrap();
        fs::write(game_dir.join("bindings.ini"), "MoveForward = W\n").unwrap();

        let mut cfg = Config::initial(base);
        cfg.paths.data_dir = data_dir;
        cfg.paths.game_dir = game_dir;
        cfg.paths.cache_dir = base.join("cache-v08");
        cfg.update_channel = "experimental".into();
        cfg.auto_tuned_signature = "sig-original".into();
        cfg.launch.console = "series-x".into();
        cfg.launch.resolution = "2560x1440".into();
        cfg.save(base).unwrap();
        cfg
    }

    #[test]
    fn slug_validation_and_arabic_slugify() {
        assert!(validate_user_slug("my-profile_1").is_ok());
        assert!(validate_user_slug("").is_err());
        assert!(validate_user_slug(".").is_err());
        assert!(validate_user_slug("..").is_err());
        assert!(validate_user_slug("a/b").is_err());
        assert!(validate_user_slug("a\\b").is_err());
        assert!(validate_user_slug("Upper").is_err());
        assert!(validate_user_slug(UNDO_SNAPSHOT_ID).is_err());
        assert!(validate_user_slug(CHANNEL_BACKUP_ID).is_err());
        assert!(validate_user_slug(&"a".repeat(65)).is_err());

        let ar_slug = slugify_name("اعدادات الاداء العالي");
        assert!(validate_user_slug(&ar_slug).is_ok());
        assert!(ar_slug.starts_with("profile-"));
    }

    #[test]
    fn create_list_switch_undo_rename_delete_lifecycle() {
        let tmp = TempDir::new("lifecycle");
        let base = tmp.path();
        let cfg = setup_config(base);

        let p1 = save_profile(base, &cfg, "High Quality", None, true).unwrap();
        assert_eq!(p1.id, "high-quality");
        assert_eq!(p1.launcher.upscaler.as_deref(), Some("dlss"));
        assert!(p1.bindings_ini.is_some());

        let mut cfg2 = cfg.clone();
        cfg2.launch.console = "series-s".into();
        cfg2.launch.resolution = "1920x1080".into();
        cfg2.save(base).unwrap();
        fs::write(cfg2.paths.game_dir.join("bindings.ini"), "MoveForward = Up\n").unwrap();
        let p2 = save_profile(base, &cfg2, "Performance No Keys", None, false).unwrap();
        assert!(p2.bindings_ini.is_none());

        let listed = list_profiles(base, &cfg2).unwrap();
        let user_profiles: Vec<_> = listed
            .profiles
            .iter()
            .filter(|p| !is_locked_profile(&p.id))
            .collect();
        assert_eq!(user_profiles.len(), 2);
        assert!(!listed.has_undo_snapshot);

        // Apply p1 (with keybinds)
        let applied1 = apply_profile(base, &cfg2, &p1.id).unwrap();
        assert!(applied1.applied_keybinds);
        assert_eq!(
            fs::read_to_string(cfg2.paths.game_dir.join("bindings.ini")).unwrap(),
            "MoveForward = W\n"
        );
        let reloaded = Config::load(base).unwrap();
        assert_eq!(reloaded.active_profile.as_deref(), Some("high-quality"));
        assert_eq!(reloaded.auto_tune_mode, "profile");
        assert_eq!(reloaded.launch.console, "series-x");
        // Preserved protected fields
        assert_eq!(reloaded.paths.data_dir, cfg.paths.data_dir);
        assert_eq!(reloaded.update_channel, "experimental");
        assert_eq!(reloaded.auto_tuned_signature, "sig-original");

        // Undo restores series-s, Up keybind, and clears active_profile back to None
        let undone = undo_last_switch(base, &reloaded).unwrap();
        assert!(undone.applied_keybinds);
        let after_undo = Config::load(base).unwrap();
        assert_eq!(after_undo.launch.console, "series-s");
        assert!(after_undo.active_profile.is_none());
        assert_eq!(
            fs::read_to_string(cfg2.paths.game_dir.join("bindings.ini")).unwrap(),
            "MoveForward = Up\n"
        );

        // Apply p2 (without keybinds) leaves bindings untouched
        let applied2 = apply_profile(base, &after_undo, &p2.id).unwrap();
        assert!(!applied2.applied_keybinds);
        assert_eq!(
            fs::read_to_string(cfg2.paths.game_dir.join("bindings.ini")).unwrap(),
            "MoveForward = Up\n"
        );

        // Rename & delete
        let renamed = rename_profile(base, &p1.id, "Ultra Quality").unwrap();
        assert_eq!(renamed.name, "Ultra Quality");
        delete_profile(base, &after_undo, &p2.id).unwrap();
        assert_eq!(
            list_profiles(base, &after_undo)
                .unwrap()
                .profiles
                .iter()
                .filter(|p| !is_locked_profile(&p.id))
                .count(),
            1
        );
    }

    #[test]
    fn export_import_and_oversized_rejection() {
        let tmp = TempDir::new("export-import");
        let base = tmp.path();
        let cfg = setup_config(base);

        let p = save_profile(base, &cfg, "Daily", None, true).unwrap();
        let export_file = base.join("daily-export.json");
        export_profile(base, &p.id, &export_file).unwrap();

        let imported = import_profile(base, &export_file).unwrap();
        assert_eq!(imported.id, "daily-2");
        assert_eq!(imported.name, "Daily");

        // Importing a profile whose ID collides with a built-in or legacy ID deduplicates
        let _ = list_profiles(base, &cfg).unwrap();
        let colliding = base.join("colliding.json");
        let mut fake_builtin = p.clone();
        fake_builtin.id = OPTIMIZED_RTX_20_30_ID.into();
        write_profile_file(&colliding, &fake_builtin).unwrap();
        let deduped = import_profile(base, &colliding).unwrap();
        assert_eq!(deduped.id, "optimized-rtx-20-30-2");
        assert!(!deduped.is_built_in);
        assert!(!deduped.read_only);

        let legacy_colliding = base.join("legacy-colliding.json");
        fake_builtin.id = LEGACY_OPTIMIZED_PROFILE_ID.into();
        write_profile_file(&legacy_colliding, &fake_builtin).unwrap();
        let deduped_legacy = import_profile(base, &legacy_colliding).unwrap();
        assert_eq!(deduped_legacy.id, "optimized-2");

        let big_file = base.join("oversized.json");
        fs::write(&big_file, vec![b' '; (MAX_IMPORT_BYTES + 1) as usize]).unwrap();
        assert!(import_profile(base, &big_file).is_err());
    }

    #[test]
    fn channel_backup_writes_reserved_snapshot_excluded_from_list() {
        let tmp = TempDir::new("channel-backup");
        let base = tmp.path();
        let cfg = setup_config(base);
        backup_for_channel_switch(base, &cfg).unwrap();
        assert!(profile_path(base, CHANNEL_BACKUP_ID).is_file());
        let listed = list_profiles(base, &cfg).unwrap();
        assert!(listed.profiles.iter().all(|p| p.id != CHANNEL_BACKUP_ID));
        assert_eq!(listed.profiles.len(), 2);
        assert!(listed.profiles.iter().any(|p| p.id == OPTIMIZED_RTX_20_30_ID));
        assert!(listed.profiles.iter().any(|p| p.id == OPTIMIZED_RTX_40_50_ID));
    }

    #[test]
    fn dual_optimized_profiles_seed_repair_retire_legacy_and_are_read_only() {
        let tmp = TempDir::new("optimized-dual");
        let base = tmp.path();
        let cfg = setup_config(base);

        // Pre-populate legacy tombstone and legacy optimized.json
        let dir = profiles_dir(base);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join(OPTIMIZED_DELETED_TOMBSTONE), b"1").unwrap();
        fs::write(profile_path(base, LEGACY_OPTIMIZED_PROFILE_ID), b"{}").unwrap();
        // Pre-populate drifted/polluted optimized-rtx-20-30.json
        fs::write(profile_path(base, OPTIMIZED_RTX_20_30_ID), b"{bad json").unwrap();

        let listed = list_profiles(base, &cfg).unwrap();
        assert_eq!(listed.profiles.len(), 2);
        assert!(!dir.join(OPTIMIZED_DELETED_TOMBSTONE).exists());
        assert!(!profile_path(base, LEGACY_OPTIMIZED_PROFILE_ID).exists());

        let p2030 = listed
            .profiles
            .iter()
            .find(|p| p.id == OPTIMIZED_RTX_20_30_ID)
            .unwrap();
        let p4050 = listed
            .profiles
            .iter()
            .find(|p| p.id == OPTIMIZED_RTX_40_50_ID)
            .unwrap();
        assert!(p2030.is_built_in && p2030.read_only);
        assert!(p4050.is_built_in && p4050.read_only);
        assert_eq!(p2030.launcher.frame_generator.as_deref(), Some("xess"));
        assert_eq!(p4050.launcher.frame_generator.as_deref(), Some("dlss"));
        assert_eq!(p2030.launcher.auto_tune_mode.as_deref(), Some("profile"));
        assert_eq!(p4050.launcher.auto_tune_mode.as_deref(), Some("profile"));
        assert_eq!(p2030.profile_revision, Some(4));
        assert_eq!(p4050.profile_revision, Some(4));

        // Verify RTX 20/30 uses LMB v0.8.1 XeSS 2x winner and RTX 40/50 uses DLSS FG 2x
        let ini_2030 = p2030.settings_ini.as_deref().unwrap();
        let ini_4050 = p4050.settings_ini.as_deref().unwrap();
        assert!(ini_2030.contains("frame_rate = 40"));
        assert!(ini_2030.contains("texture_detail = 1 level down"));
        assert!(ini_2030.contains("frame_generation = 2x"));
        assert!(ini_2030.contains("frame_generator = xess"));
        assert!(ini_2030.contains("async_compute_enabled = off"));
        assert!(!ini_2030.contains("draw_scale"));
        assert!(ini_4050.contains("frame_rate = unlimited") || ini_4050.contains("frame_rate = 0"));
        assert!(ini_4050.contains("frame_generation = 2x"));
        assert!(ini_4050.contains("frame_generator = dlss"));
        assert!(!ini_4050.contains("draw_scale"));

        // Read-only rejection (case-insensitive)
        assert!(save_profile(base, &cfg, "Hack", Some(OPTIMIZED_RTX_20_30_ID), false).is_err());
        assert!(save_profile(base, &cfg, "Hack", Some("OPTIMIZED-RTX-40-50"), false).is_err());
        assert!(save_profile(base, &cfg, "Hack", Some("Optimized"), false).is_err());
        assert!(rename_profile(base, OPTIMIZED_RTX_20_30_ID, "New Name").is_err());
        assert!(rename_profile(base, "OPTIMIZED-RTX-40-50", "New Name").is_err());
        assert!(delete_profile(base, &cfg, OPTIMIZED_RTX_20_30_ID).is_err());
        assert!(delete_profile(base, &cfg, "OPTIMIZED-RTX-40-50").is_err());
        assert!(delete_profile(base, &cfg, "optimized").is_err());
    }

    #[test]
    fn remap_legacy_active_profile_selects_gpu_tier() {
        let mut cfg = Config::default();
        cfg.active_profile = Some("optimized".into());
        assert!(remap_legacy_active_profile(&mut cfg, Some("NVIDIA GeForce RTX 4070 Ti")));
        assert_eq!(cfg.active_profile.as_deref(), Some(OPTIMIZED_RTX_40_50_ID));
        assert_eq!(cfg.auto_tune_mode, "profile");

        cfg.active_profile = Some("Optimized".into());
        assert!(remap_legacy_active_profile(&mut cfg, Some("NVIDIA GeForce RTX 3060")));
        assert_eq!(cfg.active_profile.as_deref(), Some(OPTIMIZED_RTX_20_30_ID));
        assert_eq!(cfg.auto_tune_mode, "profile");

        cfg.active_profile = Some("custom-user".into());
        assert!(!remap_legacy_active_profile(&mut cfg, Some("NVIDIA GeForce RTX 5090")));
        assert_eq!(cfg.active_profile.as_deref(), Some("custom-user"));
    }

    #[test]
    fn apply_optimized_merges_ini_preserves_forbidden_keys_and_undoes_active_profile() {
        let tmp = TempDir::new("optimized-apply");
        let base = tmp.path();
        let mut cfg = setup_config(base);
        cfg.launch.subrender_workers = 0;
        cfg.launch.async_compute = true;
        cfg.launch.use_mfg_unlocker = true;
        cfg.launch.dlss_int8 = "auto-performance".into();
        cfg.arabic_mode = "full".into();
        cfg.arabic_font = "tahoma".into();
        cfg.simple_mode = true;
        cfg.theme.preset = "vice-dusk".into();
        cfg.auto_tune_mode = "dukkan-enhanced".into();
        cfg.active_profile = Some("previous-custom".into());
        cfg.save(base).unwrap();

        let ini_path = settings::path(&cfg.paths.data_dir);
        fs::write(
            &ini_path,
            "[picture]\nlanguage = ar\noverlay_style = mini\nhdr = on\nframe_rate = 60\n",
        )
        .unwrap();
        fs::write(cfg.paths.game_dir.join("bindings.ini"), "Jump = Space\n").unwrap();

        let _ = list_profiles(base, &cfg).unwrap();
        let applied = apply_profile(base, &cfg, OPTIMIZED_RTX_20_30_ID).unwrap();
        assert!(!applied.applied_keybinds);

        let after = Config::load(base).unwrap();
        assert_eq!(after.active_profile.as_deref(), Some(OPTIMIZED_RTX_20_30_ID));
        assert_eq!(after.auto_tune_mode, "profile");
        assert_eq!(after.launch.console, "series-s");
        assert_eq!(after.launch.resolution, "1920x1080");
        assert_eq!(after.launch.frame_generator, "xess");
        assert_eq!(after.launch.subrender_workers, 8);
        assert!(!after.launch.async_compute);
        assert!(after.launch.use_mfg_unlocker);
        assert_eq!(after.launch.dlss_int8, "auto-performance");
        assert_eq!(after.arabic_mode, "full");
        assert_eq!(after.arabic_font, "tahoma");
        assert!(after.simple_mode);
        assert_eq!(after.theme.preset, "vice-dusk");

        let merged_ini = fs::read_to_string(&ini_path).unwrap();
        assert!(merged_ini.contains("language = ar"));
        assert!(merged_ini.contains("overlay_style = mini"));
        assert!(merged_ini.contains("hdr = on"));
        assert!(merged_ini.contains("frame_rate = 40"));
        assert!(merged_ini.contains("frame_generation = 2x"));
        assert!(merged_ini.contains("frame_generator = xess"));
        assert!(merged_ini.contains("async_compute_enabled = off"));
        assert!(merged_ini.contains("[untested]"));
        assert!(merged_ini.contains("small_cull_threshold = 4"));
        assert!(merged_ini.contains("bvh_quality = low"));
        assert_eq!(
            fs::read_to_string(cfg.paths.game_dir.join("bindings.ini")).unwrap(),
            "Jump = Space\n"
        );

        let _ = undo_last_switch(base, &after).unwrap();
        let restored = Config::load(base).unwrap();
        assert_eq!(restored.active_profile.as_deref(), Some("previous-custom"));
        assert_eq!(restored.auto_tune_mode, "dukkan-enhanced");
        assert_eq!(restored.launch.console, "series-x");
        assert_eq!(restored.launch.subrender_workers, 0);
        assert!(restored.launch.async_compute);
        let restored_ini = fs::read_to_string(&ini_path).unwrap();
        assert!(restored_ini.contains("frame_rate = 60"));
        assert!(restored_ini.contains("language = ar"));
    }

    #[test]
    fn legacy_json_without_profile_revision_and_budget_fields_deserializes_cleanly() {
        let legacy_json = r#"{
            "schemaVersion": 1,
            "id": "legacy-user",
            "name": "Legacy User",
            "createdAt": "100",
            "updatedAt": "100",
            "launcher": {
                "console": "series-x",
                "resolution": "1920x1080"
            },
            "settingsIni": null
        }"#;
        let parsed: UserProfile = serde_json::from_str(legacy_json).unwrap();
        assert_eq!(parsed.profile_revision, None);
        assert_eq!(parsed.launcher.kept_mips_mb, None);
        assert_eq!(parsed.launcher.stream_budget, None);
        assert_eq!(parsed.launcher.card_budget, None);
        assert_eq!(parsed.launcher.dstorage_cache_gb, None);

        // Partial profile leaves existing numeric budgets untouched
        let mut cfg = Config::default();
        cfg.launch.kept_mips_mb = Some(512);
        cfg.launch.stream_budget = Some(1024);
        cfg.launch.card_budget = Some(2048);
        cfg.launch.dstorage_cache_gb = Some(4);
        parsed.launcher.merge_into(&mut cfg);
        assert_eq!(cfg.launch.kept_mips_mb, Some(512));
        assert_eq!(cfg.launch.stream_budget, Some(1024));
        assert_eq!(cfg.launch.card_budget, Some(2048));
        assert_eq!(cfg.launch.dstorage_cache_gb, Some(4));

        // Explicit JSON null resets live budgets back to Auto (None)
        let explicit_auto_json = r#"{
            "keptMipsMb": null,
            "streamBudget": null,
            "cardBudget": null,
            "dstorageCacheGb": null
        }"#;
        let explicit_auto: ProfileLauncherSettings =
            serde_json::from_str(explicit_auto_json).unwrap();
        assert_eq!(explicit_auto.kept_mips_mb, Some(None));
        assert_eq!(explicit_auto.stream_budget, Some(None));
        assert_eq!(explicit_auto.card_budget, Some(None));
        assert_eq!(explicit_auto.dstorage_cache_gb, Some(None));
        explicit_auto.merge_into(&mut cfg);
        assert_eq!(cfg.launch.kept_mips_mb, None);
        assert_eq!(cfg.launch.stream_budget, None);
        assert_eq!(cfg.launch.card_budget, None);
        assert_eq!(cfg.launch.dstorage_cache_gb, None);

        // Explicit 0 on dstorageCacheGb is preserved as Some(0)
        let zero_cap: ProfileLauncherSettings =
            serde_json::from_str(r#"{"dstorageCacheGb": 0}"#).unwrap();
        assert_eq!(zero_cap.dstorage_cache_gb, Some(Some(0)));
        zero_cap.merge_into(&mut cfg);
        assert_eq!(cfg.launch.dstorage_cache_gb, Some(0));
    }

    #[test]
    fn merge_settings_ini_preserves_forbidden_and_unknown_sections_and_prunes_stale_owned_keys() {
        let live = "[picture]\n\
language = ar\n\
overlay_style = mini\n\
hdr = on\n\
frame_rate = 60\n\
stale_picture_key = 999\n\
\n\
[untested]\n\
small_cull_threshold = 1\n\
stale_untested_key = true\n\
\n\
[audio]\n\
master_volume = 75\n";

        let profile = optimized_rtx_20_30_settings_ini();
        let merged = merge_settings_ini(Some(live), &profile);

        assert!(merged.contains("language = ar"));
        assert!(merged.contains("overlay_style = mini"));
        assert!(merged.contains("hdr = on"));
        assert!(merged.contains("frame_rate = 40"));
        assert!(merged.contains("frame_generation = 2x"));
        assert!(merged.contains("frame_generator = xess"));
        assert!(merged.contains("async_compute_enabled = off"));
        assert!(merged.contains("small_cull_threshold = 4"));
        assert!(merged.contains("bvh_quality = low"));
        assert!(merged.contains("[audio]"));
        assert!(merged.contains("master_volume = 75"));
        assert!(!merged.contains("stale_picture_key"));
        assert!(!merged.contains("stale_untested_key"));
    }

    #[test]
    fn ensure_optimized_profiles_scopes_revision_migration_strictly_to_rtx_20_30_profile_mode() {
        // Case 1: active_profile == optimized-rtx-20-30 && auto_tune_mode == "profile" -> migrates
        let tmp_migrate = TempDir::new("rev-migrate-2030");
        let base_m = tmp_migrate.path();
        let mut cfg_m = setup_config(base_m);
        cfg_m.active_profile = Some(OPTIMIZED_RTX_20_30_ID.into());
        cfg_m.auto_tune_mode = "profile".into();
        cfg_m.launch.lazy_pipelines = true;
        cfg_m.launch.kept_mips_mb = Some(512);
        cfg_m.save(base_m).unwrap();
        let mut old_2030 = canonical_optimized_profile(
            OPTIMIZED_RTX_20_30_ID,
            "optimized (rtx 20/30)",
            "xess",
            optimized_settings_ini("xess"),
            "1".into(),
            "1".into(),
        );
        old_2030.profile_revision = Some(1);
        write_profile_file(&profile_path(base_m, OPTIMIZED_RTX_20_30_ID), &old_2030).unwrap();

        ensure_optimized_profiles(base_m);
        let after_m = Config::load(base_m).unwrap();
        assert!(!after_m.launch.lazy_pipelines);
        assert_eq!(after_m.launch.kept_mips_mb, None);
        assert_eq!(after_m.launch.frame_generator, "xess");

        // Case 2: active_profile == optimized-rtx-40-50 -> does NOT mutate live config
        let tmp_4050 = TempDir::new("rev-skip-4050");
        let base_4050 = tmp_4050.path();
        let mut cfg_4050 = setup_config(base_4050);
        cfg_4050.active_profile = Some(OPTIMIZED_RTX_40_50_ID.into());
        cfg_4050.auto_tune_mode = "profile".into();
        cfg_4050.launch.lazy_pipelines = true;
        cfg_4050.launch.kept_mips_mb = Some(768);
        cfg_4050.save(base_4050).unwrap();
        write_profile_file(&profile_path(base_4050, OPTIMIZED_RTX_20_30_ID), &old_2030).unwrap();

        ensure_optimized_profiles(base_4050);
        let after_4050 = Config::load(base_4050).unwrap();
        assert!(after_4050.launch.lazy_pipelines);
        assert_eq!(after_4050.launch.kept_mips_mb, Some(768));

        // Case 3: active_profile == custom user profile -> does NOT mutate live config
        let tmp_custom = TempDir::new("rev-skip-custom");
        let base_c = tmp_custom.path();
        let mut cfg_c = setup_config(base_c);
        cfg_c.active_profile = Some("my-custom".into());
        cfg_c.auto_tune_mode = "profile".into();
        cfg_c.launch.lazy_pipelines = true;
        cfg_c.launch.kept_mips_mb = Some(1024);
        cfg_c.save(base_c).unwrap();
        write_profile_file(&profile_path(base_c, OPTIMIZED_RTX_20_30_ID), &old_2030).unwrap();

        ensure_optimized_profiles(base_c);
        let after_c = Config::load(base_c).unwrap();
        assert!(after_c.launch.lazy_pipelines);
        assert_eq!(after_c.launch.kept_mips_mb, Some(1024));

        // Case 4: active_profile == optimized-rtx-20-30 && auto_tune_mode != "profile" -> does NOT mutate live config
        let tmp_mode = TempDir::new("rev-skip-non-profile-mode");
        let base_mode = tmp_mode.path();
        let mut cfg_mode = setup_config(base_mode);
        cfg_mode.active_profile = Some(OPTIMIZED_RTX_20_30_ID.into());
        cfg_mode.auto_tune_mode = "dukkan-enhanced".into();
        cfg_mode.launch.lazy_pipelines = true;
        cfg_mode.launch.kept_mips_mb = Some(256);
        cfg_mode.save(base_mode).unwrap();
        write_profile_file(&profile_path(base_mode, OPTIMIZED_RTX_20_30_ID), &old_2030).unwrap();

        ensure_optimized_profiles(base_mode);
        let after_mode = Config::load(base_mode).unwrap();
        assert!(after_mode.launch.lazy_pipelines);
        assert_eq!(after_mode.launch.kept_mips_mb, Some(256));
    }

    #[test]
    fn merge_settings_ini_prunes_untested_section_and_dedupes_overwritten_keys() {
        let live = "\
[display]
frame_rate = 60
frame_rate = 120

[untested]
stale_flag = 1
another_stale = true
";
        let profile = "\
[display]
frame_rate = 90
";
        let merged = merge_settings_ini(Some(live), profile);
        assert_eq!(merged.matches("frame_rate").count(), 1);
        assert!(merged.contains("frame_rate = 90"));
        assert!(!merged.contains("stale_flag"));
        assert!(!merged.contains("another_stale"));
    }

    #[test]
    fn with_port_root_round_trips_lmb_toml_and_migrates_legacy_settings_ini() {
        let tmp = TempDir::new("lmb-toml-profiles");
        let base = tmp.path();
        let port_root = base.join("port");
        fs::create_dir_all(&port_root).unwrap();
        let cfg = setup_config(base);

        let initial_toml = "[meta]\nconsole = \"series-s\"\n\n[display]\nframe_rate = 40\n\n[graphics]\nupscaler = \"dlss\"\nupscaler_mode = \"perf\"\nstream_budget = 2304\nvram_limit = \"90\"\n\n[raw_block]\nbvh_quality = \"low\"\nasync_compute_enabled = false\n\n[ui]\nperf_overlay = \"mini\"\n";
        fs::write(port_root.join("lmb.toml"), initial_toml).unwrap();

        let saved = save_profile_with_port_root(
            base,
            &cfg,
            "6GB Profile",
            None,
            false,
            Some(&port_root),
        )
        .unwrap();
        assert!(saved.lmb_toml.is_some());

        // Overwrite lmb.toml with different settings, then apply saved profile
        let other_toml = "[meta]\nconsole = \"series-x\"\n\n[display]\nframe_rate = 60\n\n[graphics]\nupscaler_mode = \"native\"\nstream_budget = 0\n\n[ui]\nperf_overlay = \"medium\"\n";
        fs::write(port_root.join("lmb.toml"), other_toml).unwrap();

        apply_profile_with_port_root(base, &cfg, &saved.id, Some(&port_root)).unwrap();
        let restored_doc = crate::lmb_settings::load_doc(&port_root).unwrap();
        assert_eq!(
            restored_doc.get("meta", "console").and_then(|v| v.as_str()),
            Some("series-s")
        );
        assert_eq!(
            restored_doc
                .get("graphics", "stream_budget")
                .and_then(|v| v.scalar_text())
                .as_deref(),
            Some("2304")
        );
        assert_eq!(
            restored_doc
                .get("raw_block", "bvh_quality")
                .and_then(|v| v.scalar_text())
                .as_deref(),
            Some("low")
        );
        assert_eq!(
            restored_doc
                .get("ui", "perf_overlay")
                .and_then(|v| v.scalar_text())
                .as_deref(),
            Some("mini")
        );

        // Undo restores the pre-switch lmb.toml
        let after_apply_cfg = Config::load(base).unwrap();
        undo_last_switch_with_port_root(base, &after_apply_cfg, Some(&port_root)).unwrap();
        let undone_doc = crate::lmb_settings::load_doc(&port_root).unwrap();
        assert_eq!(
            undone_doc.get("meta", "console").and_then(|v| v.as_str()),
            Some("series-x")
        );
        assert_eq!(
            undone_doc
                .get("ui", "perf_overlay")
                .and_then(|v| v.scalar_text())
                .as_deref(),
            Some("medium")
        );

        // Legacy profile (lmb_toml = None, settings_ini = Some) migrates cleanly into lmb.toml
        let _ = list_profiles(base, &cfg).unwrap();
        apply_profile_with_port_root(base, &cfg, OPTIMIZED_RTX_20_30_ID, Some(&port_root)).unwrap();
        let migrated_doc = crate::lmb_settings::load_doc(&port_root).unwrap();
        assert_eq!(
            migrated_doc
                .get("graphics", "fg_backend")
                .and_then(|v| v.as_str()),
            Some("xess")
        );
        assert_eq!(
            migrated_doc
                .get("graphics", "fg_multiplier")
                .and_then(|v| v.as_str()),
            Some("2x")
        );
        assert_eq!(
            migrated_doc
                .get("graphics", "latency_mode")
                .and_then(|v| v.as_str()),
            Some("reflex_boost")
        );
        assert_eq!(
            migrated_doc
                .get("raw_block", "bvh_quality")
                .and_then(|v| v.scalar_text())
                .as_deref(),
            Some("low")
        );
        assert_eq!(
            migrated_doc
                .get("raw_block", "async_compute_enabled")
                .and_then(|v| v.as_bool()),
            Some(false)
        );
        // Existing [ui] key is preserved across legacy migration
        assert_eq!(
            migrated_doc
                .get("ui", "perf_overlay")
                .and_then(|v| v.scalar_text())
                .as_deref(),
            Some("medium")
        );
    }
}