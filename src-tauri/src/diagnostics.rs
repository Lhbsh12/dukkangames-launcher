//! Local scrubbed diagnostics summary for troubleshooting & Dukkan Support.

use std::{fmt::Write, path::Path};

use tauri::{State, async_runtime};

use crate::{
    Config, Launcher, Reply, budget,
    config::{LaunchOptions, Paths},
    hardware, process, settings, updater,
};

const UNKNOWN: &str = "unknown";

fn scrub_line(paths: &Paths, launch: &LaunchOptions, base: &Path, line: &str) -> String {
    let mut out = line.to_owned();
    let pairs = [
        (&paths.game_dir, "<game>"),
        (&paths.larp_exe, "<engine>"),
        (&paths.data_dir, "<data>"),
        (&paths.cache_dir, "<cache>"),
        (&paths.bindings, "<bindings>"),
        (&paths.shader_replace, "<shader-replace>"),
        (&paths.mods_dir, "<mods>"),
        (&launch.mfg_unlocker, "<mfg-unlocker>"),
    ];
    for (path, label) in pairs {
        if !path.as_os_str().is_empty() {
            let text = path.to_string_lossy();
            if !text.is_empty() {
                out = out.replace(text.as_ref(), label);
            }
        }
    }
    let base_text = base.to_string_lossy();
    if !base_text.is_empty() {
        out = out.replace(base_text.as_ref(), "<port>");
    }
    for key in ["USERPROFILE", "USERNAME", "LOCALAPPDATA", "APPDATA"] {
        if let Some(val) = std::env::var_os(key) {
            let s = val.to_string_lossy();
            if s.len() >= 3 {
                out = out.replace(s.as_ref(), &format!("<{key}>"));
            }
        }
    }
    out
}

pub(crate) fn build_report(
    config: &Config,
    base: &Path,
    logs: &[process::Line],
    hw: &hardware::Hardware,
) -> String {
    let exe = &config.paths.larp_exe;
    let engine_build = updater::installed_build_id(exe);
    let launcher_build = env!("DUKKAN_PORT_BUILD_ID");
    let version = updater::CURRENT_VERSION;
    let mut text = format!(
        "DukkanGames Port diagnostics\n\
         Launcher {version} (build {launcher_build})\n\
         Engine build: {}\n\
         OS: {}\n\
         GPU: {} (arch: {})\n\
         VRAM (MiB): {}\n\
         Driver: {}\n\
         CPU: {}\n\
         Logical cores: {}\n",
        engine_build.as_deref().unwrap_or(UNKNOWN),
        scrub_line(&config.paths, &config.launch, base, &hw.os),
        scrub_line(&config.paths, &config.launch, base, hw.gpu.as_deref().unwrap_or(UNKNOWN)),
        hw.arch,
        hw.vram_bytes
            .map(|v| (v >> 20).to_string())
            .as_deref()
            .unwrap_or(UNKNOWN),
        hw.driver.as_deref().unwrap_or(UNKNOWN),
        scrub_line(&config.paths, &config.launch, base, hw.cpu.as_deref().unwrap_or(UNKNOWN)),
        hw.logical_cores,
    );

    let port_root = crate::config::resolve_runtime_root(base, config);
    let lmb_toml_path = port_root.join("lmb.toml");

    let data = &config.paths.data_dir;
    let saved = data
        .is_absolute()
        .then(|| settings::load(data).ok())
        .flatten();
    if config.validate().is_ok() {
        let opt = &config.launch;
        if lmb_toml_path.is_file()
            && let Ok(doc) = crate::lmb_settings::load_doc(&port_root)
        {
            let triage = budget::format_diagnostics_triage_from_lmb(hw, config, &doc);
            let _ = writeln!(text, "{}", scrub_line(&config.paths, &config.launch, base, &triage));
        } else if let Some(triage) = budget::format_diagnostics_triage(hw, config, saved.as_ref()) {
            let _ = writeln!(text, "{triage}");
        }
        let _ = writeln!(
            text,
            "Auto-tune: {} | Console: {} | Resolution: {} | DLSS preset: {} | INT8: {} | RT: {} | AsyncCompute: {} | MFG-Unlocker: {} | RainFix: {} | PerfOverlay: {} | OverlayCorner: {}",
            config.auto_tune_mode,
            opt.console,
            opt.resolution,
            opt.dlss_preset,
            opt.dlss_int8,
            opt.rt,
            opt.async_compute,
            opt.use_mfg_unlocker,
            opt.rain_fix,
            opt.perf_overlay,
            opt.panel_corner,
        );
    } else {
        text.push_str("Current launch settings: incomplete paths\n");
    }

    let scrubbed_saved = saved
        .as_ref()
        .map(|map| {
            map.iter()
                .map(|(k, v)| {
                    (
                        k.clone(),
                        scrub_line(&config.paths, &config.launch, base, v),
                    )
                })
                .collect::<std::collections::BTreeMap<_, _>>()
        })
        .and_then(|v| serde_json::to_string(&v).ok())
        .unwrap_or_else(|| "{}".to_owned());
    let scrubbed_saved = scrub_line(&config.paths, &config.launch, base, &scrubbed_saved);
    let _ = writeln!(text, "Saved settings.ini overrides: {scrubbed_saved}");

    if let Ok(raw) = std::fs::read_to_string(&lmb_toml_path) {
        let _ = writeln!(text, "\nlmb.toml:");
        for line in raw.lines() {
            let _ = writeln!(text, "{}", scrub_line(&config.paths, &config.launch, base, line));
        }
    }

    let stderr_log_path = base.join("logs").join("engine-stderr.log");
    if let Ok(raw) = std::fs::read_to_string(&stderr_log_path) {
        let tail: Vec<&str> = raw.lines().rev().take(80).collect();
        if !tail.is_empty() {
            let _ = writeln!(text, "\nengine-stderr.log ({} lines):", tail.len());
            for line in tail.into_iter().rev() {
                let _ = writeln!(text, "{}", scrub_line(&config.paths, &config.launch, base, line));
            }
        }
    }

    if !logs.is_empty() {
        let _ = writeln!(text, "\nRecent session logs ({} lines):", logs.len().min(80));
        for line in logs.iter().rev().take(80).rev() {
            let _ = writeln!(
                text,
                "[{}] {}",
                line.source,
                scrub_line(&config.paths, &config.launch, base, &line.text)
            );
        }
    }

    text
}

#[tauri::command]
pub async fn build_diagnostics(
    state: State<'_, Launcher>,
    config: Config,
) -> Reply<String> {
    let base = state.base.clone();
    let logs = state.runner.recent_logs();
    async_runtime::spawn_blocking(move || {
        let hw = hardware::detect();
        build_report(&config, &base, &logs, &hw)
    })
    .await
    .map_err(|_| "Could not build diagnostics.".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn report_includes_config_fit_triage_line_when_tight_or_over() {
        let temp = tempfile::tempdir().unwrap();
        let game = temp.path().join("Game Files");
        let root = temp.path().join("Port");
        let data = root.join("data");
        let cache = root.join("cache");
        fs_setup(&game, &root, &data, &cache);

        let mut config = Config::default();
        config.paths.game_dir = game;
        config.paths.larp_exe = root.join("DukkanGamesEngine.exe");
        config.paths.data_dir = data;
        config.paths.cache_dir = cache;
        config.launch.console = "series-x".into();
        config.launch.resolution = "2560x1440".into();
        config.launch.dlss_preset = "M".into();

        let hw = hardware::Hardware {
            gpu: Some("NVIDIA GeForce RTX 3070".into()),
            arch: "ampere".into(),
            vendor_id: Some(0x10de),
            vram_bytes: Some(8 * 1024 * 1024 * 1024),
            vram_budget_bytes: None,
            vram_current_usage_bytes: None,
            logical_cores: 12,
            cpu: Some("13th Gen Intel(R) Core(TM) i5-13400F".into()),
            os: "Windows 11".into(),
            driver: Some("572.16".into()),
            monitor_max_width: None,
            monitor_max_height: None,
        };

        let report = build_report(&config, &root, &[], &hw);
        assert!(
            report.contains("Config fit: tight (est. 6.04 / 7.04 GB usable on 8 GB ampere;"),
            "{report}"
        );
        assert!(report.contains("dlss_preset=M"), "{report}");
        assert!(report.contains("Driver: 572.16"), "{report}");
        assert!(
            report.contains("PerfOverlay: mini | OverlayCorner: top-left"),
            "{report}"
        );
    }

    #[test]
    fn report_scrubs_paths_and_tokens_inside_saved_settings_json() {
        let temp = tempfile::tempdir().unwrap();
        let game = temp.path().join("SecretUserGame");
        let root = temp.path().join("Port");
        let data = root.join("data");
        let cache = root.join("cache");
        fs_setup(&game, &root, &data, &cache);
        std::fs::write(
            data.join("settings.ini"),
            format!("pipeline_cache_dir = {}\n", cache.display()),
        )
        .unwrap();

        let mut config = Config::default();
        config.paths.game_dir = game.clone();
        config.paths.larp_exe = root.join("DukkanGamesEngine.exe");
        config.paths.data_dir = data;
        config.paths.cache_dir = cache.clone();

        let hw = hardware::Hardware {
            gpu: Some("NVIDIA GeForce RTX 3070".into()),
            arch: "ampere".into(),
            vendor_id: Some(0x10de),
            vram_bytes: Some(8 * 1024 * 1024 * 1024),
            vram_budget_bytes: None,
            vram_current_usage_bytes: None,
            logical_cores: 12,
            cpu: Some("AMD Ryzen 5 5600".into()),
            os: "Windows 11".into(),
            driver: Some("572.16".into()),
            monitor_max_width: None,
            monitor_max_height: None,
        };

        let report = build_report(&config, &root, &[], &hw);
        let cache_str = cache.to_string_lossy().into_owned();
        let cache_escaped = cache_str.replace('\\', "\\\\");
        assert!(!report.contains(&cache_str), "raw path leaked: {report}");
        assert!(!report.contains(&cache_escaped), "escaped path leaked: {report}");
        assert!(report.contains("Saved settings.ini overrides:"), "{report}");
    }

    fn fs_setup(game: &Path, root: &Path, data: &Path, cache: &Path) {
        std::fs::create_dir_all(game).unwrap();
        std::fs::create_dir_all(root).unwrap();
        std::fs::create_dir_all(data).unwrap();
        std::fs::create_dir_all(cache).unwrap();
        std::fs::write(game.join(crate::config::GAME_EXE), b"exe").unwrap();
        std::fs::write(root.join("DukkanGamesEngine.exe"), b"MZ\0DUKKAN-PORT-BUILD-ID:7ad29128b712-20261215201426;").unwrap();
    }

    #[test]
    fn report_uses_lmb_toml_for_config_fit_triage_and_scrubs_paths() {
        let temp = tempfile::tempdir().unwrap();
        let game = temp.path().join("Game Files");
        let root = temp.path().join("SecretPortRoot");
        let data = root.join("data");
        let cache = root.join("cache");
        fs_setup(&game, &root, &data, &cache);

        let mut config = Config::default();
        config.paths.game_dir = game;
        config.paths.larp_exe = root.join("DukkanGamesEngine.exe");
        config.paths.data_dir = data;
        config.paths.cache_dir = cache;

        let hw = hardware::Hardware {
            gpu: Some("NVIDIA GeForce RTX 2060".into()),
            arch: "turing".into(),
            vendor_id: Some(0x10de),
            vram_bytes: Some(6 * 1024 * 1024 * 1024),
            vram_budget_bytes: None,
            vram_current_usage_bytes: None,
            logical_cores: 12,
            cpu: Some("Intel Core i5-12400F".into()),
            os: "Windows 11".into(),
            driver: Some("572.16".into()),
            monitor_max_width: Some(1920),
            monitor_max_height: Some(1080),
        };

        crate::lmb_settings::apply_preset(&root, "ultra_low_6gb", &hw, false).unwrap();
        let report = build_report(&config, &root, &[], &hw);
        assert!(
            report.contains("Config fit: tight (est. 4.54 / 5.1 GB usable on 6 GB turing;"),
            "{report}"
        );
        assert!(report.contains("vram_limit=85"), "{report}");
        assert!(report.contains("bvh_quality=low"), "{report}");
        assert!(report.contains("dlss_preset=m"), "{report}");
        assert!(!report.contains("SecretPortRoot"), "{report}");
    }
}
