use std::{
    env, fs,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};

use crate::settings::{self, DEFAULT, SETTINGS};

pub const GAME_EXE: &str = "game_scarlett_master.exe";
pub const ENGINE_SUBDIR_NAME: &str = "DukkanGames Engine";
pub const WEBVIEW_USER_DATA_DIR: &str = "webview-v3";
pub const CURRENT_PREFS_WIZARD_VERSION: u32 = 1;
pub const SUPPORTED_THEME_PRESETS: &[&str] = &["dukkan", "vice-dusk", "leonida-keys", "jason-lucia"];

/// Returns the isolated WebView2 user data directory (`<base>\webview-v3`),
/// cleanly separated from legacy `<base>\webview`.
pub fn webview_user_data_dir(base: &Path) -> PathBuf {
    base.join(WEBVIEW_USER_DATA_DIR)
}
pub const THEME_TOKENS: &[&str] = &[
    "bg",
    "bg-elevated",
    "surface",
    "surface-hover",
    "border",
    "border-strong",
    "fg",
    "fg-muted",
    "fg-subtle",
    "accent",
    "accent-fg",
    "ok",
    "warn",
    "danger",
];

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Paths {
    pub game_dir: PathBuf,
    pub larp_exe: PathBuf,
    pub data_dir: PathBuf,
    pub cache_dir: PathBuf,
    pub bindings: PathBuf,
    pub shader_replace: PathBuf,
    /// Extra mods folder (`LARP_MODS_DIR`), searched before `mods` beside DukkanGamesEngine.exe.
    pub mods_dir: PathBuf,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum PlayStationInput {
    #[default]
    Auto,
    Native,
    Sdl,
}

// Read the old checkbox only when the new selection is absent. A serde
// alias would reject configs containing both keys as a duplicate field.
mod ds_input {
    use super::PlayStationInput;
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<PlayStationInput, D::Error> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct SavedInput {
            ds_input: Option<PlayStationInput>,
            #[serde(default)]
            ds_prefer_native: bool,
        }
        let saved = SavedInput::deserialize(deserializer)?;
        Ok(saved.ds_input.unwrap_or(if saved.ds_prefer_native {
            PlayStationInput::Native
        } else {
            PlayStationInput::Auto
        }))
    }

    pub fn serialize<S: Serializer>(mode: &PlayStationInput, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_map([("dsInput", mode)])
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct LaunchOptions {
    pub console: String,
    pub resolution: String,
    pub skip_intro: bool,
    pub stream_budget: Option<u64>,
    pub card_budget: Option<u64>,
    pub kept_mips_mb: Option<u64>,
    pub ultimate_edition: bool,
    pub vice_city_pack: bool,
    pub dlss_preset: String,
    pub dlss_int8: String,
    pub rt: String,
    pub mip_bias: Option<f32>,
    /// Zero lets the runtime choose based on the available CPU threads.
    pub subrender_workers: u8,
    pub lazy_pipelines: bool,
    pub prepare_mode: String,
    #[serde(default = "default_perf_overlay", deserialize_with = "deserialize_perf_overlay")]
    pub perf_overlay: String,
    #[serde(default = "default_panel_corner")]
    pub panel_corner: String,
    pub hide_pipeline_banner: bool,
    pub auto_minimize: bool,
    pub game_language: String,
    pub ultrawide: bool,
    pub allow_tearing: bool,
    pub vsync: bool,
    pub async_compute: bool,
    pub weather_fix: bool,
    /// Restore missing rainfall during free roam.
    pub rain_fix: bool,
    pub gpu_crash_diagnostics: bool,
    #[serde(flatten, with = "ds_input")]
    pub ds_input: PlayStationInput,
    pub ds_triggers: bool,
    pub ds_trigger_strength: String,
    pub ds_lightbar: String,
    pub ds_haptics: bool,
    pub dstorage_cache_gb: Option<u64>,
    pub use_mfg_unlocker: bool,
    pub mfg_unlocker: PathBuf,
    pub shader_replace_mode: String,
    pub cpu_cores_policy: String,
    pub nvapi_cvv: bool,
    pub memory_mode: String,
    pub frame_generator: String,
    pub dualsense_speaker: bool,
    pub overlay_legacy: bool,
    #[serde(default = "default_input_mode")]
    pub input_mode: String,
    #[serde(flatten)]
    pub extra: std::collections::BTreeMap<String, serde_json::Value>,
}

impl Default for LaunchOptions {
    fn default() -> Self {
        Self {
            console: "series-s".into(),
            resolution: DEFAULT.into(),
            skip_intro: true,
            stream_budget: None,
            card_budget: None,
            kept_mips_mb: None,
            ultimate_edition: false,
            vice_city_pack: false,
            dlss_preset: DEFAULT.into(),
            dlss_int8: "off".into(),
            rt: "hardware".into(),
            mip_bias: None,
            subrender_workers: 0,
            lazy_pipelines: false,
            prepare_mode: "full".into(),
            perf_overlay: default_perf_overlay(),
            panel_corner: default_panel_corner(),
            hide_pipeline_banner: false,
            auto_minimize: true,
            game_language: "auto".into(),
            ultrawide: false,
            allow_tearing: true,
            vsync: false,
            async_compute: true,
            weather_fix: false,
            rain_fix: true,
            gpu_crash_diagnostics: false,
            ds_input: PlayStationInput::Auto,
            ds_triggers: true,
            ds_trigger_strength: "strong".into(),
            ds_lightbar: "dynamic".into(),
            ds_haptics: true,
            dstorage_cache_gb: None,
            use_mfg_unlocker: false,
            mfg_unlocker: PathBuf::new(),
            shader_replace_mode: "auto".into(),
            cpu_cores_policy: "fast".into(),
            nvapi_cvv: false,
            memory_mode: "auto".into(),
            frame_generator: "auto".into(),
            dualsense_speaker: false,
            overlay_legacy: false,
            input_mode: default_input_mode(),
            extra: std::collections::BTreeMap::new(),
        }
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(default)]
pub struct Theme {
    pub preset: String,
    pub colors: settings::Values,
}

impl Default for Theme {
    fn default() -> Self {
        Self {
            preset: "dukkan".into(),
            colors: Default::default(),
        }
    }
}

fn default_true() -> bool {
    true
}

fn default_tune_mode() -> String {
    "dukkan-enhanced".into()
}

fn default_input_mode() -> String {
    "mnk".into()
}

pub fn normalize_input_mode(raw: &str) -> &'static str {
    match raw.trim().to_ascii_lowercase().as_str() {
        "auto" => "auto",
        "playstation" | "ps" | "ps5" | "ps4" | "dualsense" => "playstation",
        "xbox" | "pad" | "xinput" => "xbox",
        _ => "mnk",
    }
}

fn default_arabic_mode() -> String {
    "off".into()
}

fn default_arabic_font() -> String {
    "ibm_plex".into()
}

fn default_update_channel() -> String {
    "stable".into()
}

fn default_perf_overlay() -> String {
    "mini".into()
}

pub fn normalize_perf_overlay(raw: &str) -> &'static str {
    match raw.trim().to_ascii_lowercase().as_str() {
        "mini" | "compact" | "small" => "mini",
        "1" | "medium" | "detail" | "detailed" | "full" | "2" | "true" | "on" => "detail",
        _ => "off",
    }
}

fn deserialize_perf_overlay<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum PerfOverlayInput {
        Bool(bool),
        Int(i64),
        Str(String),
    }

    match Option::<PerfOverlayInput>::deserialize(deserializer)? {
        Some(PerfOverlayInput::Bool(true)) => Ok("detail".into()),
        Some(PerfOverlayInput::Bool(false)) | None => Ok("off".into()),
        Some(PerfOverlayInput::Int(1 | 2)) => Ok("detail".into()),
        Some(PerfOverlayInput::Int(_)) => Ok("off".into()),
        Some(PerfOverlayInput::Str(s)) => Ok(normalize_perf_overlay(&s).into()),
    }
}

fn default_panel_corner() -> String {
    "top-left".into()
}

pub fn normalize_panel_corner(raw: &str) -> &'static str {
    match raw.trim().to_ascii_lowercase().replace('_', "-").as_str() {
        "top-right" | "topright" | "tr" => "top-right",
        "bottom-left" | "bottomleft" | "bl" => "bottom-left",
        "bottom-right" | "bottomright" | "br" => "bottom-right",
        _ => "top-left",
    }
}

pub const SUPPORTED_GAME_LANGUAGES: &[&str] = &[
    "auto", "en-US", "fr-FR", "de-DE", "it-IT", "es-ES", "es-MX", "pt-BR", "pt-PT", "ru-RU",
    "pl-PL", "ko-KR", "zh-CN", "zh-TW",
];

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Config {
    pub paths: Paths,
    pub launch: LaunchOptions,
    pub theme: Theme,
    #[serde(default = "default_true")]
    pub simple_mode: bool,
    #[serde(default = "default_tune_mode")]
    pub auto_tune_mode: String,
    #[serde(default)]
    pub auto_tuned_signature: String,
    #[serde(default = "default_arabic_mode")]
    pub arabic_mode: String,
    #[serde(default = "default_arabic_font")]
    pub arabic_font: String,
    #[serde(default = "default_update_channel")]
    pub update_channel: String,
    #[serde(default)]
    pub active_profile: Option<String>,
    #[serde(default)]
    pub onboarding_completed: bool,
    #[serde(default)]
    pub hardware_tier: String,
    #[serde(default)]
    pub prefs_wizard_version: u32,
    #[serde(flatten)]
    pub extra: std::collections::BTreeMap<String, serde_json::Value>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            paths: Paths::default(),
            launch: LaunchOptions::default(),
            theme: Theme::default(),
            simple_mode: true,
            auto_tune_mode: default_tune_mode(),
            auto_tuned_signature: String::new(),
            arabic_mode: default_arabic_mode(),
            arabic_font: default_arabic_font(),
            update_channel: default_update_channel(),
            active_profile: None,
            onboarding_completed: false,
            hardware_tier: String::new(),
            prefs_wizard_version: 0,
            extra: std::collections::BTreeMap::new(),
        }
    }
}

impl Config {
    pub fn initial(base: &Path) -> Self {
        let from_env = |key| {
            env::var_os(key)
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
        };
        let cwd = env::current_dir().ok();
        let launcher = env::current_exe().ok();
        let beside = launcher.as_deref().and_then(Path::parent);
        let beside_game = beside.map(|d| d.join("Game Files"));
        let parent_game = beside.and_then(Path::parent).map(|p| p.join("Game Files"));
        let game_dir = from_env("LARP_GAME_DIR")
            .or_else(|| {
                [
                    cwd.as_deref(),
                    beside,
                    beside_game.as_deref(),
                    beside.and_then(Path::parent),
                    parent_game.as_deref(),
                ]
                .into_iter()
                .flatten()
                .find(|dir| dir.join(GAME_EXE).is_file())
                .map(Path::to_owned)
            })
            .or_else(|| {
                if cfg!(test) {
                    None
                } else {
                    let found = crate::pcsetup::auto_find_game_dir(Some(base))?;
                    let _ = crate::dukkan_config::sync_game_path_default(&found);
                    Some(found)
                }
            })
            .unwrap_or_default();
        let base_engine_dir = base.join("engine");
        let sibling_engine = sibling_engine_dir_for_game(&game_dir);
        let larp_exe = [
            sibling_engine.as_deref(),
            Some(base_engine_dir.as_path()),
            Some(base),
            beside,
            cwd.as_deref(),
            Some(game_dir.as_path()),
        ]
            .into_iter()
            .flatten()
            .filter(|dir| !dir.as_os_str().is_empty() && !is_legacy_port_dir(dir))
            .flat_map(|dir| {
                [
                    dir.join("DukkanGamesEngine.exe"),
                    dir.join("bin").join("DukkanGamesEngine.exe"),
                    dir.join("larp.exe"),
                    dir.join("bin").join("larp.exe"),
                ]
            })
            .find(|file| file.is_file())
            .unwrap_or_default();
        let bindings = from_env("LARP_MNK_BINDINGS").unwrap_or_else(|| {
            let file = game_dir.join("bindings.ini");
            if file.is_absolute() && file.is_file() {
                file
            } else {
                PathBuf::new()
            }
        });
        let data_dir = from_env("LARP_DATA_DIR").unwrap_or_else(|| {
            if cfg!(test) {
                Self::default_data_dir_with_appdata(base, &game_dir, None)
            } else {
                let appdata = from_env("APPDATA");
                let local_appdata = from_env("LOCALAPPDATA");
                Self::resolve_data_dir_with_env(
                    base,
                    &game_dir,
                    appdata.as_deref(),
                    local_appdata.as_deref(),
                )
            }
        });
        Self {
            paths: Paths {
                game_dir,
                larp_exe,
                data_dir,
                bindings,
                cache_dir: from_env("LARP_CACHE_DIR")
                    .map(|p| resolve_v07_cache_dir(&p))
                    .unwrap_or_else(|| base.join("cache-v08")),
                shader_replace: from_env("LARP_SHADER_REPLACE").unwrap_or_default(),
                mods_dir: from_env("LARP_MODS_DIR").unwrap_or_default(),
            },
            ..Self::default()
        }
    }

    /// Ordered candidate save/data directories for dual-AppData discovery:
    /// 1. `%APPDATA%\com.dukkangames.port\data`
    /// 2. `%APPDATA%\com.dukkangames.launcher\data`
    /// 3. `<port_install_dir>\data`
    /// 4. `<game_dir>\data`
    /// 5. `%LOCALAPPDATA%\DukkanGames\Port\data`
    pub fn dual_appdata_data_candidates(
        base: &Path,
        game_dir: &Path,
        appdata: Option<&Path>,
        local_appdata: Option<&Path>,
    ) -> Vec<PathBuf> {
        let mut out = Vec::with_capacity(5);
        if let Some(roaming) = appdata.filter(|p| !p.as_os_str().is_empty()) {
            out.push(roaming.join("com.dukkangames.port").join("data"));
            out.push(roaming.join("com.dukkangames.launcher").join("data"));
        }
        out.push(base.join("data"));
        if !game_dir.as_os_str().is_empty() {
            out.push(game_dir.join("data"));
        }
        if let Some(local) = local_appdata.filter(|p| !p.as_os_str().is_empty()) {
            let port_root = local.join("DukkanGames").join("Port");
            out.push(port_root.join("data"));
        }
        out
    }

    /// Probes all user data locations in priority order and returns the first
    /// containing real saved game data, never shadowing existing saves with an
    /// empty directory. Falls back to `%LOCALAPPDATA%\DukkanGames\Port\data`
    /// when available, otherwise `<base>\data`.
    pub fn resolve_data_dir_with_env(
        base: &Path,
        game_dir: &Path,
        appdata: Option<&Path>,
        local_appdata: Option<&Path>,
    ) -> PathBuf {
        for candidate in Self::dual_appdata_data_candidates(base, game_dir, appdata, local_appdata)
        {
            if candidate.is_dir() && crate::pcsetup::has_saved_game_data(&candidate) {
                return candidate;
            }
        }
        if let Some(local) = local_appdata.filter(|p| !p.as_os_str().is_empty()) {
            return local.join("DukkanGames").join("Port").join("data");
        }
        base.join("data")
    }

    pub fn default_data_dir_with_appdata(
        base: &Path,
        game_dir: &Path,
        appdata_data: Option<PathBuf>,
    ) -> PathBuf {
        let portable = base.join("data");
        let packaged = game_dir.join("data");
        if crate::pcsetup::has_saved_game_data(&portable) {
            portable
        } else if packaged.is_absolute()
            && packaged.is_dir()
            && crate::pcsetup::has_saved_game_data(&packaged)
        {
            packaged
        } else if let Some(vault_data) = appdata_data
            && !vault_data.as_os_str().is_empty()
        {
            vault_data
        } else {
            portable
        }
    }

    /// Read saved settings without migrating anything. Updates use this while they
    /// own settings, and window restoration uses it before bootstrap takes the lock.
    pub fn read_saved(base: &Path) -> Result<Option<Self>> {
        let path = base.join("launcher-config.json");
        match fs::read(&path) {
            Ok(bytes) => {
                // serde_json rejects a UTF-8 byte order mark, which Windows editors add.
                let json = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes);
                serde_json::from_slice(json)
                    .map(Some)
                    .with_context(|| format!("Reading {}", path.display()))
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error).with_context(|| format!("Opening {}", path.display())),
        }
    }

    pub fn load(base: &Path) -> Result<Self> {
        match Self::read_saved(base)? {
            Some(mut config) => {
                let beside = env::current_exe()
                    .ok()
                    .and_then(|exe| exe.parent().map(Path::to_owned));
                let mut dirty = migrate_core_exe(&mut config.paths, beside.as_deref());
                let resolved_cache = resolve_v07_cache_dir(&config.paths.cache_dir);
                if resolved_cache != config.paths.cache_dir {
                    config.paths.cache_dir = resolved_cache;
                    dirty = true;
                }
                let workers = config.launch.subrender_workers;
                if workers != 0 && !(5..=8).contains(&workers) {
                    config.launch.subrender_workers = workers.clamp(5, 8);
                    dirty = true;
                }
                if config.launch.rt != "hardware" {
                    config.launch.rt = "hardware".into();
                    dirty = true;
                }
                if !SUPPORTED_THEME_PRESETS.contains(&config.theme.preset.as_str()) {
                    config.theme.preset = "dukkan".into();
                    dirty = true;
                }
                if !config.theme.colors.is_empty() {
                    config.theme.colors.clear();
                    dirty = true;
                }
                if sanitize_launch_options(&mut config.launch) {
                    dirty = true;
                }
                let trimmed_tune_mode = config.auto_tune_mode.trim();
                let normalized_tune_mode = if trimmed_tune_mode.eq_ignore_ascii_case("custom") {
                    "custom"
                } else if trimmed_tune_mode.eq_ignore_ascii_case("profile") {
                    "profile"
                } else if trimmed_tune_mode.eq_ignore_ascii_case("dukkan-enhanced") {
                    "dukkan-enhanced"
                } else {
                    crate::pcsetup::normalize_tune_mode(&config.auto_tune_mode)
                };
                if config.auto_tune_mode != normalized_tune_mode {
                    config.auto_tune_mode = normalized_tune_mode.into();
                    dirty = true;
                }
                if !SUPPORTED_GAME_LANGUAGES.contains(&config.launch.game_language.as_str()) {
                    config.launch.game_language = "auto".into();
                    dirty = true;
                }
                let normalized_ar_mode = crate::arabic_mod::normalize_mode(&config.arabic_mode);
                if normalized_ar_mode != config.arabic_mode {
                    config.arabic_mode = normalized_ar_mode;
                    dirty = true;
                }
                let normalized_ar_font = crate::arabic_mod::normalize_font(&config.arabic_font);
                if normalized_ar_font != config.arabic_font {
                    config.arabic_font = normalized_ar_font;
                    dirty = true;
                }
                if let Some(engine_root) = v3_engine_root_for_exe(&config.paths.larp_exe)
                    && crate::mods::is_legacy_port_mods_or_vault_path(
                        &config.paths.mods_dir,
                        &engine_root,
                    )
                {
                    config.paths.mods_dir = PathBuf::new();
                    dirty = true;
                }
                if dirty {
                    if let Err(err) = config.save(base) {
                        eprintln!("config::load: failed to save normalized config: {err}");
                    }
                }
                Ok(config)
            }
            None => Ok(Self::initial(base)),
        }
    }

    pub fn save(&self, base: &Path) -> Result<()> {
        self.validate()?;
        let mut bytes = serde_json::to_vec_pretty(self)?;
        bytes.push(b'\n');
        settings::atomic_write(&base.join("launcher-config.json"), &bytes)
    }

    pub fn validate(&self) -> Result<()> {
        let options = &self.launch;
        ensure!(
            matches!(options.console.as_str(), "series-x" | "series-s"),
            "Choose a console"
        );
        ensure!(
            options.resolution == DEFAULT
                || SETTINGS.iter().any(|def| {
                    def.key == "resolution"
                        && def
                            .choices
                            .iter()
                            .any(|choice| choice.text == options.resolution)
                }),
            "Choose a supported resolution"
        );
        ensure!(
            matches!(
                options.dlss_preset.as_str(),
                "default" | "M" | "L" | "K" | "J" | "E" | "D" | "C" | "B" | "A"
            ),
            "Choose a supported DLSS preset"
        );
        ensure!(
            matches!(
                options.dlss_int8.as_str(),
                "off"
                    | "auto-precision"
                    | "auto-performance"
                    | "m-int8"
                    | "m-perf"
                    | "l-int8"
                    | "l-perf"
            ),
            "Choose a supported DLSS INT8 mode"
        );
        ensure!(
            matches!(options.rt.as_str(), "hardware" | "off"),
            "Choose a ray tracing mode"
        );
        ensure!(
            SUPPORTED_GAME_LANGUAGES.contains(&options.game_language.as_str()),
            "Choose a supported game language"
        );
        ensure!(
            matches!(
                options.ds_trigger_strength.as_str(),
                "strong" | "medium" | "weak" | "off"
            ),
            "Choose a supported DualSense trigger strength"
        );
        ensure!(
            matches!(
                options.ds_lightbar.as_str(),
                "dynamic" | "off" | "blue" | "red" | "amber" | "magenta" | "white"
            ),
            "Choose a supported DualSense lightbar mode"
        );
        ensure!(
            options.mip_bias.is_none_or(f32::is_finite),
            "Mip bias must be a finite number"
        );
        ensure!(
            matches!(options.prepare_mode.as_str(), "full" | "balanced" | "fast"),
            "Choose a supported shader preparation mode"
        );
        ensure!(
            matches!(options.perf_overlay.as_str(), "off" | "mini" | "detail"),
            "Choose a supported performance overlay mode"
        );
        ensure!(
            matches!(
                options.panel_corner.as_str(),
                "top-left" | "top-right" | "bottom-left" | "bottom-right"
            ),
            "Choose a supported performance overlay corner"
        );
        ensure!(
            matches!(
                options.shader_replace_mode.as_str(),
                "auto" | "native" | "pack"
            ),
            "Choose a supported shader replacement mode"
        );
        ensure!(
            matches!(
                options.cpu_cores_policy.as_str(),
                "fast" | "tiers" | "title" | "spread" | "free"
            ),
            "Choose a supported CPU thread placement policy"
        );
        ensure!(
            matches!(options.memory_mode.as_str(), "auto" | "low_ram"),
            "Choose a supported pipeline memory mode"
        );
        ensure!(
            matches!(
                options.frame_generator.as_str(),
                "auto" | "dlss" | "fsr" | "mvfg" | "ditto" | "xess" | "skodar"
            ),
            "Choose a supported frame generator"
        );
        ensure!(
            matches!(options.subrender_workers, 0 | 5..=8),
            "Choose Auto to match your CPU or select 5 to 8 rendering threads."
        );
        for (label, value) in [
            ("Stream budget", options.stream_budget),
            ("Card budget", options.card_budget),
            ("Kept mip budget", options.kept_mips_mb),
        ] {
            ensure!(
                value.is_none_or(|amount| (1..=(u64::MAX >> 20)).contains(&amount)),
                "{label} must be a positive number of MB"
            );
        }
        ensure!(
            options
                .dstorage_cache_gb
                .is_none_or(|amount| amount <= (u64::MAX >> 30)),
            "DirectStorage cache cap is too large"
        );
        ensure!(
            SUPPORTED_THEME_PRESETS.contains(&self.theme.preset.as_str()),
            "Unknown theme"
        );
        for (key, value) in &self.theme.colors {
            let digits = value.strip_prefix('#').unwrap_or("");
            ensure!(
                THEME_TOKENS.contains(&key.as_str())
                    && digits.len() == 6
                    && digits.bytes().all(|digit| digit.is_ascii_hexdigit()),
                "Invalid theme color {key}"
            );
        }
        Ok(())
    }
}

/// Resolves the v0.8.0+ shader & pipeline cache folder idempotently:
/// - empty stays empty
/// - `<dir>\cache`, `<dir>\cache-v06`, and `<dir>\cache-v07` map to `<dir>\cache-v08`
/// - `<dir>\cache-v08` stays `<dir>\cache-v08` verbatim (zero double-nesting)
/// - any other non-empty path `<dir>` maps to `<dir>\cache-v08`
pub fn resolve_v07_cache_dir(raw: &Path) -> PathBuf {
    if raw.as_os_str().is_empty() {
        return PathBuf::new();
    }
    if let Some(name) = raw.file_name().and_then(|n| n.to_str()) {
        if name.eq_ignore_ascii_case("cache-v08") {
            return raw.to_path_buf();
        }
        if name.eq_ignore_ascii_case("cache")
            || name.eq_ignore_ascii_case("cache-v06")
            || name.eq_ignore_ascii_case("cache-v07")
        {
            if let Some(parent) = raw.parent()
                && !parent.as_os_str().is_empty()
            {
                return parent.join("cache-v08");
            }
            return PathBuf::from("cache-v08");
        }
    }
    raw.join("cache-v08")
}

/// Compatibility alias until remaining callers switch to `resolve_v07_cache_dir`.
pub fn resolve_v06_cache_dir(raw: &Path) -> PathBuf {
    resolve_v07_cache_dir(raw)
}

/// Returns `true` when `dir` is a legacy `DukkanGames Port` installation containing
/// `DukkanGamesPort.exe` (or legacy launcher binaries), which v3 leaves intact for safe rollback.
pub fn is_legacy_port_dir(dir: &Path) -> bool {
    ["DukkanGamesPort.exe", "larp-launcher.exe", "DukkanPort.exe"]
        .iter()
        .any(|name| dir.join(name).is_file())
}

/// Resolves the v3 engine runtime root for `larp_exe` when it points to a v3 engine installation
/// (e.g. `DukkanGames Engine\DukkanGamesEngine.exe`), returning `None` for legacy Port paths.
pub fn v3_engine_root_for_exe(larp_exe: &Path) -> Option<PathBuf> {
    if larp_exe.as_os_str().is_empty() {
        return None;
    }
    let parent = larp_exe.parent().filter(|p| !p.as_os_str().is_empty())?;
    let named_engine_dir = parent
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.eq_ignore_ascii_case(ENGINE_SUBDIR_NAME));
    let named_engine_exe = larp_exe
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.eq_ignore_ascii_case(crate::engine_mgr::ENGINE_EXE_NAME));
    if is_legacy_port_dir(parent) {
        if larp_exe.is_file() && crate::engine_mgr::is_v3_compatible_engine(larp_exe) {
            return Some(parent.to_path_buf());
        }
        return None;
    }
    if named_engine_dir
        || (larp_exe.is_file()
            && (named_engine_exe || crate::engine_mgr::is_v3_compatible_engine(larp_exe)))
    {
        return Some(parent.to_path_buf());
    }
    None
}

/// Derives `<GTA 6 Main Folder>\DukkanGames Engine` outside `Game Files` from `game_dir`.
pub fn sibling_engine_dir_for_game(game_dir: &Path) -> Option<PathBuf> {
    if game_dir.as_os_str().is_empty() || !game_dir.is_absolute() {
        return None;
    }
    let parent = game_dir.parent()?;
    if parent.as_os_str().is_empty() {
        return None;
    }
    Some(parent.join(ENGINE_SUBDIR_NAME))
}

pub fn is_ntfs_volume(path: &Path) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows::Win32::Storage::FileSystem::GetVolumeInformationW;
        use windows::core::PCWSTR;

        let Some(std::path::Component::Prefix(prefix)) = path.components().next() else {
            return false;
        };
        let mut root = prefix.as_os_str().to_os_string();
        root.push("\\");
        let wide: Vec<u16> = root.encode_wide().chain(Some(0)).collect();
        let mut fs_buf = vec![0u16; 64];
        if unsafe {
            GetVolumeInformationW(
                PCWSTR(wide.as_ptr()),
                None,
                None,
                None,
                None,
                Some(&mut fs_buf),
            )
        }
        .is_err()
        {
            return false;
        }
        let fs_name = String::from_utf16_lossy(&fs_buf);
        fs_name.trim_end_matches('\0').trim().eq_ignore_ascii_case("NTFS")
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        false
    }
}

/// Testable helper selecting `<GTA 6 Main Folder>\DukkanGames Engine` whenever the sibling folder
/// passes reparse and volume/writability checks, falling back to `<base>\engine`.
pub fn preferred_engine_dir_with_probe<F>(base: &Path, game_dir: &Path, is_eligible: F) -> PathBuf
where
    F: FnOnce(&Path) -> bool,
{
    if let Some(sibling) = sibling_engine_dir_for_game(game_dir)
        && !crate::storage::has_reparse_component(&sibling)
        && (sibling.join(crate::engine_mgr::ENGINE_EXE_NAME).is_file() || is_eligible(&sibling))
    {
        return sibling;
    }
    base.join("engine")
}

/// Selects the recommended install location for `DukkanGamesEngine.exe`, its graphics runtimes,
/// mods vault, and shader cache: `<GTA 6 Main Folder>\DukkanGames Engine` (outside `Game Files`,
/// on the customer's game NTFS SSD), falling back to `<base>\engine` if unavailable.
pub fn preferred_engine_dir(base: &Path, game_dir: &Path) -> PathBuf {
    use crate::preflight::DriveMediaProvider;
    preferred_engine_dir_with_probe(base, game_dir, |sibling| {
        let Some(parent) = sibling.parent() else {
            return false;
        };
        if !is_ntfs_volume(parent) {
            return false;
        }
        if crate::preflight::OsSystemProvider.drive_media_kind(parent)
            == crate::preflight::DriveMediaKind::Hdd
        {
            return false;
        }
        if fs::create_dir_all(sibling).is_err() {
            return false;
        }
        crate::installer::probe_dir_writable(sibling)
    })
}

/// Normalizes a filesystem path into a case-insensitive Windows comparison key.
pub fn norm_path_key(path: &Path) -> String {
    let raw = path.to_string_lossy();
    let clean = raw.strip_prefix(r"\\?\").unwrap_or(&raw);
    clean
        .replace('/', "\\")
        .trim_end_matches('\\')
        .to_ascii_lowercase()
}

/// Resolves the active runtime root (`lmb.toml`, runtimes, mods vault) consistently across all
/// read-only commands, keeping legacy `DukkanGames Port\` folders untouched for rollback.
pub fn resolve_runtime_root(base: &Path, config: &Config) -> PathBuf {
    if !config.paths.larp_exe.as_os_str().is_empty()
        && let Ok(dir) = crate::process::runtime_dir(&config.paths.larp_exe)
        && (!is_legacy_port_dir(&dir)
            || crate::engine_mgr::is_v3_compatible_engine(&config.paths.larp_exe))
    {
        return dir;
    }
    if let Some(sibling) = sibling_engine_dir_for_game(&config.paths.game_dir)
        && sibling.is_dir()
        && !crate::storage::has_reparse_component(&sibling)
    {
        return sibling;
    }
    let base_engine = base.join("engine");
    if base_engine.join(crate::engine_mgr::ENGINE_EXE_NAME).is_file() {
        return base_engine;
    }
    base.to_path_buf()
}

/// Resolves the authoritative v3 runtime root for mutating/install operations (runtimes,
/// `lmb.toml`, Arabic mod, onboarding). Before `DukkanGamesEngine.exe` is downloaded, this
/// proactively selects `<GTA 6 Main Folder>\DukkanGames Engine` when eligible so runtimes and
/// settings are never split across `%LOCALAPPDATA%\DukkanGames\Port` and `DukkanGames Engine`.
pub fn resolve_runtime_root_for_write(base: &Path, config: &Config) -> PathBuf {
    if !config.paths.larp_exe.as_os_str().is_empty()
        && let Ok(dir) = crate::process::runtime_dir(&config.paths.larp_exe)
        && (!is_legacy_port_dir(&dir)
            || crate::engine_mgr::is_v3_compatible_engine(&config.paths.larp_exe))
    {
        return dir;
    }
    if !config.paths.game_dir.as_os_str().is_empty() {
        let preferred = preferred_engine_dir(base, &config.paths.game_dir);
        if preferred != base.join("engine") {
            return preferred;
        }
    }
    resolve_runtime_root(base, config)
}

/// Testable helper for [`resolve_runtime_root_for_write`] using a caller-supplied eligibility probe.
pub fn resolve_runtime_root_for_write_with_probe<F>(
    base: &Path,
    config: &Config,
    is_eligible: F,
) -> PathBuf
where
    F: FnOnce(&Path) -> bool,
{
    if !config.paths.larp_exe.as_os_str().is_empty()
        && let Ok(dir) = crate::process::runtime_dir(&config.paths.larp_exe)
        && (!is_legacy_port_dir(&dir)
            || crate::engine_mgr::is_v3_compatible_engine(&config.paths.larp_exe))
    {
        return dir;
    }
    if !config.paths.game_dir.as_os_str().is_empty() {
        let preferred = preferred_engine_dir_with_probe(base, &config.paths.game_dir, is_eligible);
        if preferred != base.join("engine") {
            return preferred;
        }
    }
    resolve_runtime_root(base, config)
}

pub fn absolute(path: &Path) -> Result<PathBuf> {
    ensure!(path.is_absolute(), "Choose an absolute path");
    // Keep the user-facing Windows path syntax for arguments and environment variables.
    Ok(path.to_owned())
}

fn is_in_source_tree(path: &Path) -> bool {
    path.ancestors().any(|dir| dir.join(".larp-root").is_file())
}

pub fn writable_dir(path: &Path) -> Result<PathBuf> {
    let path = absolute(path)?;
    let parent = path
        .ancestors()
        .find(|dir| dir.exists())
        .context("This drive does not exist")?;
    let resolved = parent.canonicalize()?;
    ensure!(resolved.is_dir(), "{} is a file", parent.display());
    ensure!(
        !is_in_source_tree(&resolved),
        "Choose a folder outside the source tree"
    );
    Ok(path)
}

pub fn data_dir(path: &Path) -> Result<PathBuf> {
    ensure!(
        !path.as_os_str().is_empty(),
        "Choose the data directory in Settings → Folders first."
    );
    let dir = writable_dir(path)?;
    writable_dir(&dir.join("7952987A"))?;
    Ok(dir)
}

pub fn validate_runner_target(path: &Path) -> Result<()> {
    let resolved = path.canonicalize().ok();
    check_runner_names(path, resolved.as_deref())
}

fn check_runner_names(path: &Path, resolved: Option<&Path>) -> Result<()> {
    const LAUNCHER: &str =
        "That is the launcher itself. Select the engine file (DukkanGamesEngine.exe) in Settings → Folders.";
    for candidate in std::iter::once(path).chain(resolved) {
        if let Some(name) = candidate.file_name() {
            ensure!(
                !name.eq_ignore_ascii_case(GAME_EXE),
                "Select DukkanGamesEngine.exe in Settings → Folders."
            );
            ensure!(
                !name.eq_ignore_ascii_case("DukkanGamesPort.exe")
                    && !name.eq_ignore_ascii_case("DukkanGamesLauncher.exe")
                    && !name.eq_ignore_ascii_case("vodka-launcher.exe")
                    && !name.eq_ignore_ascii_case("larp-launcher.exe"),
                LAUNCHER
            );
        }
    }
    if let Some(given) = resolved
        && let Ok(current) = env::current_exe().and_then(|p| p.canonicalize())
    {
        ensure!(given != current, LAUNCHER);
    }
    Ok(())
}

pub fn validate_path(key: &str, path: &Path) -> Result<()> {
    match key {
        "gameDir" => {
            ensure!(
                absolute(path)?.join(GAME_EXE).is_file(),
                "Select the folder containing {GAME_EXE}"
            );
        }
        "larpExe" => {
            ensure!(
                absolute(path)?.is_file()
                    && path
                        .extension()
                        .is_some_and(|ext| ext.eq_ignore_ascii_case("exe")),
                "Select the DukkanGames Port engine executable (DukkanGamesEngine.exe)"
            );
            validate_runner_target(path)?;
        }
        "dataDir" => {
            data_dir(path)?;
        }
        "cacheDir" => {
            writable_dir(path)?;
        }
        "modsDir" => {
            ensure!(
                path.as_os_str().is_empty() || absolute(path)?.is_dir(),
                "Select a mods folder"
            );
        }
        "shaderReplace" => {
            ensure!(
                path.as_os_str().is_empty() || absolute(path)?.is_dir(),
                "Select a shader replacement folder"
            );
        }
        "bindings" | "mfgUnlocker" => {
            let ext = if key == "bindings" { "ini" } else { "dll" };
            ensure!(
                path.as_os_str().is_empty()
                    || (absolute(path)?.is_file()
                        && path
                            .extension()
                            .is_some_and(|given| given.eq_ignore_ascii_case(ext))),
                "Select an existing .{ext} file"
            );
        }
        _ => anyhow::bail!("Unknown path field"),
    }
    Ok(())
}

pub fn migrate_core_exe(paths: &mut Paths, beside: Option<&Path>) -> bool {
    let is_legacy_name = paths
        .larp_exe
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.eq_ignore_ascii_case("larp.exe"));
    if is_legacy_name
        && let Some(parent) = paths.larp_exe.parent()
    {
        let sibling = parent.join("DukkanGamesEngine.exe");
        if sibling.is_file() {
            paths.larp_exe = sibling;
            return true;
        }
    }
    if (paths.larp_exe.as_os_str().is_empty() || !paths.larp_exe.is_file())
        && let Some(dir) = beside
    {
        for candidate in [
            dir.join("DukkanGamesEngine.exe"),
            dir.join("bin").join("DukkanGamesEngine.exe"),
        ] {
            if candidate.is_file() {
                paths.larp_exe = candidate;
                return true;
            }
        }
    }
    false
}

fn sanitize_launch_options(options: &mut LaunchOptions) -> bool {
    let defaults = LaunchOptions::default();
    let mut changed = false;
    if !matches!(options.console.as_str(), "series-x" | "series-s") {
        options.console = defaults.console;
        changed = true;
    }
    let resolution_valid = options.resolution == DEFAULT
        || SETTINGS.iter().any(|def| {
            def.key == "resolution"
                && def.choices.iter().any(|choice| choice.text == options.resolution)
        });
    if !resolution_valid {
        options.resolution = defaults.resolution;
        changed = true;
    }
    if !matches!(
        options.dlss_preset.as_str(),
        "default" | "M" | "L" | "K" | "J" | "E" | "D" | "C" | "B" | "A"
    ) {
        options.dlss_preset = defaults.dlss_preset;
        changed = true;
    }
    if !matches!(
        options.dlss_int8.as_str(),
        "off"
            | "auto-precision"
            | "auto-performance"
            | "m-int8"
            | "m-perf"
            | "l-int8"
            | "l-perf"
    ) {
        options.dlss_int8 = defaults.dlss_int8;
        changed = true;
    }
    if !matches!(
        options.ds_trigger_strength.as_str(),
        "strong" | "medium" | "weak" | "off"
    ) {
        options.ds_trigger_strength = defaults.ds_trigger_strength;
        changed = true;
    }
    if !matches!(
        options.ds_lightbar.as_str(),
        "dynamic" | "off" | "blue" | "red" | "amber" | "magenta" | "white"
    ) {
        options.ds_lightbar = defaults.ds_lightbar;
        changed = true;
    }
    if options.mip_bias.is_some_and(|v| !v.is_finite()) {
        options.mip_bias = None;
        changed = true;
    }
    if options
        .stream_budget
        .is_some_and(|amount| !(1..=(u64::MAX >> 20)).contains(&amount))
    {
        options.stream_budget = None;
        changed = true;
    }
    if options
        .card_budget
        .is_some_and(|amount| !(1..=(u64::MAX >> 20)).contains(&amount))
    {
        options.card_budget = None;
        changed = true;
    }
    if options
        .kept_mips_mb
        .is_some_and(|amount| !(1..=(u64::MAX >> 20)).contains(&amount))
    {
        options.kept_mips_mb = None;
        changed = true;
    }
    if !matches!(options.prepare_mode.as_str(), "full" | "balanced" | "fast") {
        options.prepare_mode = defaults.prepare_mode;
        changed = true;
    }
    let normalized_perf = normalize_perf_overlay(&options.perf_overlay);
    if options.perf_overlay != normalized_perf {
        options.perf_overlay = normalized_perf.into();
        changed = true;
    }
    let normalized_corner = normalize_panel_corner(&options.panel_corner);
    if options.panel_corner != normalized_corner {
        options.panel_corner = normalized_corner.into();
        changed = true;
    }
    if !matches!(
        options.shader_replace_mode.as_str(),
        "auto" | "native" | "pack"
    ) {
        options.shader_replace_mode = defaults.shader_replace_mode;
        changed = true;
    }
    if !matches!(
        options.cpu_cores_policy.as_str(),
        "fast" | "tiers" | "title" | "spread" | "free"
    ) {
        options.cpu_cores_policy = defaults.cpu_cores_policy;
        changed = true;
    }
    if !matches!(options.memory_mode.as_str(), "auto" | "low_ram") {
        options.memory_mode = defaults.memory_mode;
        changed = true;
    }
    if !matches!(
        options.frame_generator.as_str(),
        "auto" | "dlss" | "fsr" | "mvfg" | "ditto" | "xess" | "skodar"
    ) {
        options.frame_generator = defaults.frame_generator;
        changed = true;
    }
    if options
        .dstorage_cache_gb
        .is_some_and(|amount| amount > (u64::MAX >> 30))
    {
        options.dstorage_cache_gb = None;
        changed = true;
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dlss_int8_defaults_to_off_and_validates_modes() {
        let mut config: Config =
            serde_json::from_str(r#"{"launch": {"dlssPreset": "K"}}"#).unwrap();
        assert_eq!(config.launch.dlss_int8, "off");
        for mode in [
            "off",
            "auto-precision",
            "auto-performance",
            "m-int8",
            "m-perf",
            "l-int8",
            "l-perf",
        ] {
            config.launch.dlss_int8 = mode.into();
            config.validate().unwrap();
        }
        config.launch.dlss_int8 = "unsupported".into();
        assert_eq!(
            config.validate().unwrap_err().to_string(),
            "Choose a supported DLSS INT8 mode"
        );
    }

    #[test]
    fn migrates_legacy_rt_off_to_hardware() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(
            dir.path().join("launcher-config.json"),
            r#"{"launch": {"rt": "off"}}"#,
        )
        .unwrap();
        let loaded = Config::load(dir.path()).unwrap();
        assert_eq!(loaded.launch.rt, "hardware");
    }

    #[test]
    fn migrates_legacy_larp_exe_to_engine_exe() {
        let dir = tempfile::tempdir().unwrap();
        let legacy = dir.path().join("larp.exe");
        let engine = dir.path().join("DukkanGamesEngine.exe");
        fs::write(&legacy, b"old").unwrap();
        fs::write(&engine, b"new").unwrap();
        let mut paths = Paths {
            larp_exe: legacy,
            ..Paths::default()
        };
        assert!(migrate_core_exe(&mut paths, None));
        assert_eq!(paths.larp_exe, engine);
    }

    #[test]
    fn migrates_legacy_theme_preset_to_dukkan() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(
            dir.path().join("launcher-config.json"),
            r##"{"theme": {"preset": "ember", "colors": {"accent": "#f2ae50"}}}"##,
        )
        .unwrap();
        let loaded = Config::load(dir.path()).unwrap();
        assert_eq!(loaded.theme.preset, "dukkan");
        assert!(loaded.theme.colors.is_empty());
    }

    #[test]
    fn supports_all_four_theme_presets_and_preserves_profile_tune_mode() {
        let dir = tempfile::tempdir().unwrap();
        for preset in SUPPORTED_THEME_PRESETS {
            let mut config = Config::default();
            config.theme.preset = (*preset).into();
            config.auto_tune_mode = "profile".into();
            config.save(dir.path()).unwrap();
            let loaded = Config::load(dir.path()).unwrap();
            assert_eq!(loaded.theme.preset, *preset);
            assert_eq!(loaded.auto_tune_mode, "profile");
        }
        let mut bad = Config::default();
        bad.theme.preset = "ember".into();
        assert_eq!(bad.validate().unwrap_err().to_string(), "Unknown theme");
    }

    #[test]
    fn config_round_trips_paths_launch_and_theme() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = Config::initial(dir.path());
        config.launch.resolution = "2560x1440".into();
        config.launch.card_budget = Some(6144);
        config.theme.preset = "dukkan".into();
        config.save(dir.path()).unwrap();
        assert_eq!(Config::load(dir.path()).unwrap(), config);
        config
            .theme
            .colors
            .insert("accent".into(), "#xyzxyz".into());
        assert!(config.save(dir.path()).is_err());
        assert_eq!(
            Config::load(dir.path()).unwrap().theme.preset,
            "dukkan"
        );
    }

    #[test]
    fn load_sanitizes_corrupt_launch_fields_to_saveable_defaults() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(
            dir.path().join("launcher-config.json"),
            r#"{"launch": {"console": "ps4", "resolution": "999x999", "streamBudget": 0, "dsLightbar": "neon", "subrenderWorkers": 99}}"#,
        )
        .unwrap();
        let loaded = Config::load(dir.path()).unwrap();
        assert_eq!(loaded.launch.console, "series-s");
        assert_eq!(loaded.launch.resolution, "default");
        assert_eq!(loaded.launch.stream_budget, None);
        assert_eq!(loaded.launch.ds_lightbar, "dynamic");
        assert_eq!(loaded.launch.subrender_workers, 8);
        loaded.validate().unwrap();
    }

    #[test]
    fn migrate_core_exe_checks_beside_bin_engine() {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("bin");
        fs::create_dir_all(&bin).unwrap();
        let exe = bin.join("DukkanGamesEngine.exe");
        fs::write(&exe, b"ok").unwrap();
        let mut paths = Paths::default();
        assert!(migrate_core_exe(&mut paths, Some(dir.path())));
        assert_eq!(paths.larp_exe, exe);
    }

    #[test]
    fn runner_check_uses_both_selected_and_resolved_names() {
        let alias = Path::new("custom-runner.exe");
        let game = Path::new(GAME_EXE);
        let launcher = Path::new("DukkanGamesPort.exe");
        assert!(check_runner_names(alias, Some(game)).is_err());
        assert!(check_runner_names(game, Some(alias)).is_err());
        assert!(check_runner_names(alias, Some(launcher)).is_err());
        assert!(check_runner_names(launcher, None).is_err());
        assert!(check_runner_names(alias, Some(Path::new("DukkanGamesEngine.exe"))).is_ok());
    }

    #[test]
    fn playstation_input_migrates_the_checkbox_and_round_trips_one_choice() {
        use PlayStationInput::{Auto, Native, Sdl};
        for (json, expected) in [
            (r#"{}"#, Auto),
            (r#"{"launch":{}}"#, Auto),
            (r#"{"launch":{"dsPreferNative":false}}"#, Auto),
            (r#"{"launch":{"dsPreferNative":true}}"#, Native),
            (r#"{"launch":{"dsPreferNative":true,"dsInput":"sdl"}}"#, Sdl),
            (r#"{"launch":{"dsInput":"auto","dsPreferNative":true}}"#, Auto),
        ] {
            let config: Config = serde_json::from_str(json).unwrap();
            assert_eq!(config.launch.ds_input, expected);
        }
        let config = Config::default();
        assert!(config.launch.auto_minimize);
        assert!(config.launch.rain_fix);
        assert_eq!(config.launch.subrender_workers, 0);
        let mut config = Config::default();
        for (mode, value) in [(Native, "native"), (Sdl, "sdl"), (Auto, "auto")] {
            config.launch.ds_input = mode;
            config.validate().unwrap();
            let saved = serde_json::to_value(&config).unwrap();
            assert_eq!(saved["launch"]["dsInput"], value);
            assert!(saved["launch"].get("dsPreferNative").is_none());
            assert_eq!(serde_json::from_value::<Config>(saved).unwrap(), config);
        }
    }

    #[test]
    fn old_configs_keep_full_preparation_and_migrate_optimized_tune_mode() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(
            dir.path().join("launcher-config.json"),
            "\u{feff}{\"autoTuneMode\":\"optimized\",\"launch\":{\"lazyPipelines\":true,\"console\":\"series-x\"}}",
        )
        .unwrap();
        let loaded = Config::load(dir.path()).unwrap();
        assert_eq!(loaded.auto_tune_mode, "8-12gb-power-cpu");
        assert_eq!(loaded.launch.prepare_mode, "full");
        assert_eq!(loaded.launch.console, "series-x");
        assert!(loaded.launch.lazy_pipelines);

        for (legacy, expected) in [
            ("smooth", "8-12gb-power-cpu"),
            ("dukkan-special", "8-12gb-power-cpu"),
            ("balanced", "8-12gb-power-cpu"),
            ("auto", "8-12gb-power-cpu"),
            ("quality", "ps5-pro"),
            ("custom", "custom"),
            ("profile", "profile"),
        ] {
            fs::write(
                dir.path().join("launcher-config.json"),
                format!("{{\"autoTuneMode\":\"{legacy}\"}}"),
            )
            .unwrap();
            let migrated = Config::load(dir.path()).unwrap();
            assert_eq!(migrated.auto_tune_mode, expected, "legacy={legacy}");
            assert!(migrated.launch.auto_minimize);
        }
    }

    #[test]
    fn initial_config_never_redirects_away_from_existing_portable_saves() {
        let dir = tempfile::tempdir().unwrap();
        let portable_saves = dir.path().join("data").join("7952987A").join("saves").join("0009000000000001");
        fs::create_dir_all(&portable_saves).unwrap();
        fs::write(portable_saves.join("save.dat"), b"player-progress").unwrap();

        let game_data = dir.path().join("GameDataEmpty");
        fs::create_dir_all(game_data.join("data")).unwrap();

        // When no saves exist in game_dir/data but saves exist in base/data, keep base/data
        let cfg = Config::initial(dir.path());
        assert_eq!(cfg.paths.data_dir, dir.path().join("data"));

        // When no portable or packaged saves exist yet, new installs store saves in persistent AppData
        let fresh = tempfile::tempdir().unwrap();
        let fresh_empty_game = fresh.path().join("Game Files");
        fs::create_dir_all(fresh_empty_game.join("data")).unwrap();
        let appdata = fresh.path().join("LocalAppData").join("DukkanGames").join("Port").join("data");
        assert_eq!(
            Config::default_data_dir_with_appdata(fresh.path(), &fresh_empty_game, Some(appdata.clone())),
            appdata
        );
    }

    #[test]
    fn resolve_v07_cache_dir_maps_legacy_custom_and_preserves_idempotency() {
        assert_eq!(resolve_v07_cache_dir(Path::new("")), PathBuf::new());
        assert_eq!(
            resolve_v07_cache_dir(Path::new("cache")),
            PathBuf::from("cache-v08")
        );
        assert_eq!(
            resolve_v07_cache_dir(Path::new("cache-v06")),
            PathBuf::from("cache-v08")
        );
        assert_eq!(
            resolve_v07_cache_dir(Path::new("cache-v07")),
            PathBuf::from("cache-v08")
        );
        let legacy = Path::new(r"C:\DukkanGames\cache");
        let resolved_legacy = resolve_v07_cache_dir(legacy);
        assert_eq!(resolved_legacy, PathBuf::from(r"C:\DukkanGames\cache-v08"));
        assert_eq!(resolve_v07_cache_dir(&resolved_legacy), resolved_legacy);

        let legacy_v06 = Path::new(r"C:\DukkanGames\cache-v06");
        assert_eq!(
            resolve_v07_cache_dir(legacy_v06),
            PathBuf::from(r"C:\DukkanGames\cache-v08")
        );

        let legacy_v07 = Path::new(r"C:\DukkanGames\cache-v07");
        assert_eq!(
            resolve_v07_cache_dir(legacy_v07),
            PathBuf::from(r"C:\DukkanGames\cache-v08")
        );

        let already = Path::new(r"C:\DukkanGames\cache-v08");
        assert_eq!(resolve_v07_cache_dir(already), already.to_path_buf());

        let custom = Path::new(r"D:\MyCache");
        let resolved_custom = resolve_v07_cache_dir(custom);
        assert_eq!(resolved_custom, PathBuf::from(r"D:\MyCache\cache-v08"));
        assert_eq!(resolve_v07_cache_dir(&resolved_custom), resolved_custom);

        let dir = tempfile::tempdir().unwrap();
        for legacy_name in ["cache", "cache-v06", "cache-v07"] {
            let legacy_dir = dir.path().join(legacy_name);
            let raw_json = serde_json::json!({
                "paths": { "cacheDir": legacy_dir },
                "launch": { "disableNativeMods": true }
            });
            fs::write(
                dir.path().join("launcher-config.json"),
                serde_json::to_vec(&raw_json).unwrap(),
            )
            .unwrap();
            let loaded = Config::load(dir.path()).unwrap();
            assert_eq!(loaded.paths.cache_dir, dir.path().join("cache-v08"));
            assert_eq!(loaded.launch.shader_replace_mode, "auto");
            assert_eq!(loaded.launch.cpu_cores_policy, "fast");
            assert!(!loaded.launch.nvapi_cvv);
            assert_eq!(loaded.launch.memory_mode, "auto");
            assert_eq!(loaded.launch.frame_generator, "auto");
            assert!(!loaded.launch.dualsense_speaker);
            assert!(!loaded.launch.overlay_legacy);
            assert!(!loaded.launch.use_mfg_unlocker);
        }
    }

    #[test]
    fn perf_overlay_and_panel_corner_migrate_and_normalize() {
        let def = Config::default();
        assert_eq!(def.launch.perf_overlay, "mini");
        assert_eq!(def.launch.panel_corner, "top-left");

        for (raw, expected) in [
            (r#"{"launch":{"perfOverlay":false}}"#, "off"),
            (r#"{"launch":{"perfOverlay":true}}"#, "detail"),
            (r#"{"launch":{"perfOverlay":"compact"}}"#, "mini"),
            (r#"{"launch":{"perfOverlay":"small"}}"#, "mini"),
            (r#"{"launch":{"perfOverlay":"mini"}}"#, "mini"),
            (r#"{"launch":{"perfOverlay":"1"}}"#, "detail"),
            (r#"{"launch":{"perfOverlay":"medium"}}"#, "detail"),
            (r#"{"launch":{"perfOverlay":"detail"}}"#, "detail"),
            (r#"{"launch":{"perfOverlay":"detailed"}}"#, "detail"),
            (r#"{"launch":{"perfOverlay":"full"}}"#, "detail"),
            (r#"{"launch":{"perfOverlay":"2"}}"#, "detail"),
            (r#"{"launch":{"perfOverlay":"off"}}"#, "off"),
        ] {
            let cfg: Config = serde_json::from_str(raw).unwrap();
            assert_eq!(cfg.launch.perf_overlay, expected, "raw={raw}");
            cfg.validate().unwrap();
        }

        let dir = tempfile::tempdir().unwrap();
        fs::write(
            dir.path().join("launcher-config.json"),
            r#"{"launch":{"perfOverlay":"COMPACT","panelCorner":"bottom_right"}}"#,
        )
        .unwrap();
        let loaded = Config::load(dir.path()).unwrap();
        assert_eq!(loaded.launch.perf_overlay, "mini");
        assert_eq!(loaded.launch.panel_corner, "bottom-right");
        loaded.validate().unwrap();

        for corner in ["top-left", "top-right", "bottom-left", "bottom-right"] {
            let mut cfg = Config::default();
            cfg.launch.panel_corner = corner.into();
            cfg.validate().unwrap();
        }
        let mut invalid = Config::default();
        invalid.launch.panel_corner = "center".into();
        assert_eq!(
            invalid.validate().unwrap_err().to_string(),
            "Choose a supported performance overlay corner"
        );
    }

    #[test]
    fn initial_config_honors_larp_game_dir_and_skips_system_scan_in_tests() {
        let dir = tempfile::tempdir().unwrap();
        let override_dir = dir.path().join("OverrideGame");
        fs::create_dir_all(&override_dir).unwrap();
        let prev = env::var_os("LARP_GAME_DIR");
        // Safety: single-threaded unit test check for env override precedence.
        unsafe { env::set_var("LARP_GAME_DIR", &override_dir) };
        let cfg = Config::initial(dir.path());
        match prev {
            Some(v) => unsafe { env::set_var("LARP_GAME_DIR", v) },
            None => unsafe { env::remove_var("LARP_GAME_DIR") },
        }
        assert_eq!(cfg.paths.game_dir, override_dir);

        // Without LARP_GAME_DIR and no local game exe, unit tests never scan fixed drives.
        let prev_empty = env::var_os("LARP_GAME_DIR");
        unsafe { env::remove_var("LARP_GAME_DIR") };
        let empty = tempfile::tempdir().unwrap();
        let cfg_empty = Config::initial(empty.path());
        if let Some(v) = prev_empty {
            unsafe { env::set_var("LARP_GAME_DIR", v) };
        }
        assert_eq!(cfg_empty.paths.game_dir, PathBuf::new());
    }

    #[test]
    fn unknown_fields_survive_load_save_load_round_trip_with_ds_input() {
        let dir = tempfile::tempdir().unwrap();
        let initial_json = serde_json::json!({
            "futureRootFlag": true,
            "updateChannel": "stable",
            "activeProfile": "daily",
            "launch": {
                "dsInput": "native",
                "futureLaunchOption": "exp-value",
                "futureLaunchCount": 42
            }
        });
        fs::write(
            dir.path().join("launcher-config.json"),
            serde_json::to_vec(&initial_json).unwrap(),
        )
        .unwrap();

        let loaded = Config::load(dir.path()).unwrap();
        assert_eq!(loaded.launch.ds_input, PlayStationInput::Native);
        assert_eq!(loaded.update_channel, "stable");
        assert_eq!(loaded.active_profile.as_deref(), Some("daily"));
        assert_eq!(
            loaded.extra.get("futureRootFlag"),
            Some(&serde_json::json!(true))
        );
        assert_eq!(
            loaded.launch.extra.get("futureLaunchOption"),
            Some(&serde_json::json!("exp-value"))
        );
        assert_eq!(
            loaded.launch.extra.get("futureLaunchCount"),
            Some(&serde_json::json!(42))
        );

        loaded.save(dir.path()).unwrap();
        let reloaded = Config::load(dir.path()).unwrap();
        assert_eq!(reloaded.launch.ds_input, PlayStationInput::Native);
        assert_eq!(
            reloaded.extra.get("futureRootFlag"),
            Some(&serde_json::json!(true))
        );
        assert_eq!(
            reloaded.launch.extra.get("futureLaunchOption"),
            Some(&serde_json::json!("exp-value"))
        );
        assert_eq!(
            reloaded.launch.extra.get("futureLaunchCount"),
            Some(&serde_json::json!(42))
        );
    }

    #[test]
    fn webview_user_data_dir_uses_isolated_v3_folder() {
        let base = Path::new(r"C:\DukkanGames\Port");
        assert_eq!(
            webview_user_data_dir(base),
            base.join("webview-v3")
        );
    }

    #[test]
    fn dual_appdata_discovery_respects_priority_and_never_shadows_real_saves() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().join("port");
        let game = dir.path().join("game");
        let roaming = dir.path().join("Roaming");
        let local = dir.path().join("Local");

        let candidates = Config::dual_appdata_data_candidates(
            &base,
            &game,
            Some(&roaming),
            Some(&local),
        );
        let expected_order = vec![
            roaming.join("com.dukkangames.port").join("data"),
            roaming.join("com.dukkangames.launcher").join("data"),
            base.join("data"),
            game.join("data"),
            local.join("DukkanGames").join("Port").join("data"),
        ];
        assert_eq!(candidates, expected_order);

        let write_save = |root: &Path| {
            let p = root.join("7952987A").join("saves").join("0009000000000001");
            fs::create_dir_all(&p).unwrap();
            fs::write(p.join("save.dat"), b"save-bytes").unwrap();
        };

        // Empty dirs -> falls back to %LOCALAPPDATA%\DukkanGames\Port\data
        assert_eq!(
            Config::resolve_data_dir_with_env(&base, &game, Some(&roaming), Some(&local)),
            expected_order[4]
        );

        // %LOCALAPPDATA%\DukkanGames\Port\data found when higher-priority dirs are empty
        write_save(&expected_order[4]);
        assert_eq!(
            Config::resolve_data_dir_with_env(&base, &game, Some(&roaming), Some(&local)),
            expected_order[4]
        );

        // <game_dir>\data beats %LOCALAPPDATA%
        write_save(&expected_order[3]);
        assert_eq!(
            Config::resolve_data_dir_with_env(&base, &game, Some(&roaming), Some(&local)),
            expected_order[3]
        );

        // <port_install_dir>\data beats <game_dir>\data
        write_save(&expected_order[2]);
        assert_eq!(
            Config::resolve_data_dir_with_env(&base, &game, Some(&roaming), Some(&local)),
            expected_order[2]
        );

        // %APPDATA%\com.dukkangames.launcher\data beats portable data
        write_save(&expected_order[1]);
        assert_eq!(
            Config::resolve_data_dir_with_env(&base, &game, Some(&roaming), Some(&local)),
            expected_order[1]
        );

        // %APPDATA%\com.dukkangames.port\data has highest priority
        write_save(&expected_order[0]);
        assert_eq!(
            Config::resolve_data_dir_with_env(&base, &game, Some(&roaming), Some(&local)),
            expected_order[0]
        );
    }

    #[test]
    fn old_json_defaults_input_mode_onboarding_and_hardware_tier() {
        let cfg: Config = serde_json::from_str(r#"{"launch":{}}"#).unwrap();
        assert_eq!(cfg.launch.input_mode, "mnk");
        assert!(!cfg.onboarding_completed);
        assert_eq!(cfg.hardware_tier, "");

        for (raw, expected) in [
            ("playstation", "playstation"),
            ("PS5", "playstation"),
            ("ps4", "playstation"),
            ("ps", "playstation"),
            ("dualsense", "playstation"),
            ("xbox", "xbox"),
            ("pad", "xbox"),
            ("XInput", "xbox"),
            ("mnk", "mnk"),
            ("keyboard", "mnk"),
            ("", "mnk"),
        ] {
            assert_eq!(normalize_input_mode(raw), expected, "raw={raw}");
        }
    }

    #[test]
    fn custom_auto_tune_mode_persists_across_load() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = Config::initial(dir.path());
        cfg.auto_tune_mode = "custom".into();
        cfg.hardware_tier = String::new();
        cfg.save(dir.path()).unwrap();
        let loaded = Config::load(dir.path()).unwrap();
        assert_eq!(loaded.auto_tune_mode, "custom");
        assert_eq!(loaded.hardware_tier, "");
    }

    #[test]
    fn sibling_engine_dir_places_engine_outside_game_files_and_skips_legacy_port() {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path().join("appdata-port");
        let gta = tmp.path().join("GTA 6");
        let game = gta.join("Game Files");
        let legacy = gta.join("DukkanGames Port");
        let engine_dir = gta.join(ENGINE_SUBDIR_NAME);
        fs::create_dir_all(&base).unwrap();
        fs::create_dir_all(&game).unwrap();
        fs::create_dir_all(&legacy).unwrap();
        fs::write(legacy.join("DukkanGamesPort.exe"), b"MZ-legacy").unwrap();
        fs::write(legacy.join("DukkanGamesEngine.exe"), b"MZ-legacy-eng").unwrap();

        assert_eq!(sibling_engine_dir_for_game(&game), Some(engine_dir.clone()));
        assert!(is_legacy_port_dir(&legacy));
        assert!(!is_legacy_port_dir(&engine_dir));

        // Eligible game SSD picks <GTA 6>\DukkanGames Engine; ineligible falls back to <base>\engine.
        assert_eq!(
            preferred_engine_dir_with_probe(&base, &game, |_| true),
            engine_dir
        );
        assert_eq!(
            preferred_engine_dir_with_probe(&base, &game, |_| false),
            base.join("engine")
        );

        // Runtime root refuses legacy non-v3 engine inside DukkanGames Port and prefers DukkanGames Engine.
        let mut cfg = Config::initial(&base);
        cfg.paths.game_dir = game;
        cfg.paths.larp_exe = legacy.join("DukkanGamesEngine.exe");
        // Even before DukkanGames Engine exists on disk, write operations target the sibling engine dir.
        assert_eq!(
            resolve_runtime_root_for_write_with_probe(&base, &cfg, |_| true),
            engine_dir
        );
        // Empty larp_exe on a fresh install also targets sibling engine dir before engine download.
        let mut fresh_cfg = Config::initial(&base);
        fresh_cfg.paths.game_dir = cfg.paths.game_dir.clone();
        fresh_cfg.paths.larp_exe = PathBuf::new();
        assert_eq!(
            resolve_runtime_root_for_write_with_probe(&base, &fresh_cfg, |_| true),
            engine_dir
        );
        assert_eq!(
            resolve_runtime_root_for_write_with_probe(&base, &fresh_cfg, |_| false),
            base
        );

        fs::create_dir_all(&engine_dir).unwrap();
        assert_eq!(resolve_runtime_root(&base, &cfg), engine_dir);
    }
}
