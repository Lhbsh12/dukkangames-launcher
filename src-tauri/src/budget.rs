//! Approximate graphics memory in hundredths of a GB, matching src/budget.ts.
//! Unlike the overlay advisor's output steps, the launcher interpolates by pixel
//! count for ultrawides and adds 0.15/0.30/0.45 GB for DLSS Quality/Ultra Quality/Native.
//! This is advice only. Never change launch behavior or the player's FPS cap.
use crate::{Config, hardware::Hardware, settings::Values};
use serde::Serialize;

const TIGHT_MARGIN: u64 = 55;

// Frame generation local memory costs (hundredths of a GB). Keep in sync with src/budget.ts.
const FG_DLSS_2X: i64 = 45;
const FG_DLSS_3X: i64 = 60;
const FG_DLSS_4X: i64 = 75;
const FG_DLSS_5X: i64 = 90;
const FG_DLSS_6X: i64 = 105;
// XeSS FG allocates explicit interpolation/optical-flow surfaces alongside the frame queue.
const FG_XESS_2X: i64 = 45;
const FG_XESS_3X: i64 = 60;
const FG_XESS_4X: i64 = 75;
const FG_XESS_5X: i64 = 90;
const FG_XESS_6X: i64 = 105;

// Calibrated D3D12 local runtime overhead (hundredths of a GB), measured on
// RTX 3070 8 GB A0 zero-mods baseline (local_usage_mib peak 5,443 MiB,
// nonlocal_usage_mib peak 981 MiB). Keep in sync with src/budget.ts so Phase 1.2
// tuning updates one place per side.
const ALIAS_POOL_OVERHEAD: i64 = 69; // 0.69 GB (~690 MiB pool.alias_pool; fixed baseline, LARP_ALIAS_SHARE)
const TITLE_COPIES_FED_HEAP_OVERHEAD: i64 = 84; // 0.84 GB (~654 MiB title copies + ~182 MiB fed heap)
const RT_BVH_POOL_OVERHEAD: i64 = 16; // 0.16 GB (~162 MiB hardware RT BVH/pools when bvh_quality != "off")

#[derive(Debug, PartialEq, Serialize)]
pub struct Segment {
    pub id: &'static str,
    #[serde(rename = "labelKey")]
    label_key: &'static str,
    gb: f32,
    kind: &'static str,
}

#[derive(Debug, PartialEq, Serialize)]
pub struct Reason {
    key: &'static str,
    params: Vec<String>,
}

#[derive(Debug, PartialEq, Serialize)]
pub struct TrimAction {
    pub key: &'static str,
    pub value: &'static str,
}

#[derive(Debug, PartialEq, Serialize)]
pub struct ConfigFit {
    pub verdict: &'static str,
    pub estimated_gb: f32,
    pub budget_gb: f32,
    pub static_budget_gb: f32,
    pub dxgi_pressure_gb: f32,
    #[serde(default)]
    pub nonlocal_spill_gb: f32,
    pub total_vram_gb: f32,
    pub arch: String,
    pub segments: Vec<Segment>,
    pub flagged_controls: Vec<&'static str>,
    pub reasons: Vec<Reason>,
    pub trim_actions: Vec<TrimAction>,
}

fn gb(units: u64) -> f32 {
    units as f32 / 100.0
}

/// Resolves the effective frame generator matching `process.rs` precedence.
fn effective_frame_generator<'a>(config: &'a Config, values: &'a Values) -> &'a str {
    let launch_fg = match config.launch.frame_generator.trim() {
        "" | "auto" | "default" => None,
        fg => Some(fg),
    };
    let saved_fg = values
        .get("frame_generator")
        .map(String::as_str)
        .filter(|v| !v.is_empty() && *v != "default");
    let chosen = if config.auto_tune_mode == "profile" {
        launch_fg.or(saved_fg)
    } else {
        saved_fg.or(launch_fg)
    };
    chosen.unwrap_or("default")
}

// Interpolate by pixel count between 1080p, 1440p and 4K, including wide outputs.
fn output_cost(output: &str) -> u64 {
    let Some((w, h)) = output.split_once('x') else {
        return 0;
    };
    let (Ok(w), Ok(h)) = (w.parse::<u16>(), h.parse::<u16>()) else {
        return 0;
    };
    let pixels = u64::from(w) * u64::from(h);
    let linear = |pixels: u64, cost: u64, span: u64| (pixels * cost + span / 2) / span;
    if pixels <= 3_686_400 {
        linear(pixels.saturating_sub(2_073_600), 50, 1_612_800)
    } else {
        50 + linear(pixels - 3_686_400, 60, 4_608_000)
    }
}

fn measure(hw: &Hardware, config: &Config, values: &Values) -> ConfigFit {
    measure_with_lmb_overrides(hw, config, values, None, None)
}

fn measure_with_lmb_overrides(
    hw: &Hardware,
    config: &Config,
    values: &Values,
    stream_budget_mib: Option<u64>,
    vram_limit_pct: Option<u64>,
) -> ConfigFit {
    let opt = &config.launch;
    let value = |key: &str| values.get(key).map_or("default", String::as_str);
    let x = opt.console == "series-x";
    let output = match opt.resolution.as_str() {
        "default" if x => "3840x2160",
        "default" => "1920x1080",
        other => other,
    };
    let nvidia = hw.vendor_id == Some(0x10de)
        || matches!(hw.arch.as_str(), "turing" | "ampere" | "ada" | "blackwell");
    let dlss = nvidia && matches!(value("upscaler"), "dlss" | "dlss-rr" | "default");
    let rr = dlss && (value("upscaler") == "dlss-rr" || value("ray_reconstruction") == "on");
    let mode = match value("upscaler_mode") {
        "default" | "auto" if !x => "quality",
        "native"
            if !x
                && !(matches!(value("upscaler"), "dlss" | "default")
                    && matches!(
                        output,
                        "1280x720"
                            | "1280x800"
                            | "1664x936"
                            | "1680x1050"
                            | "1920x1080"
                            | "1920x1200"
                            | "2560x1440"
                    )) =>
        {
            "quality"
        }
        other => other,
    };
    let frame_generator = effective_frame_generator(config, values);
    let fg = if frame_generator == "xess" {
        match value("frame_generation") {
            "2x" => FG_XESS_2X,
            "3x" => FG_XESS_3X,
            "4x" => FG_XESS_4X,
            "5x" => FG_XESS_5X,
            "6x" => FG_XESS_6X,
            _ => 0,
        }
    } else {
        match value("frame_generation") {
            "2x" => FG_DLSS_2X,
            "3x" => FG_DLSS_3X,
            "4x" => FG_DLSS_4X,
            "5x" => FG_DLSS_5X,
            "6x" => FG_DLSS_6X,
            _ => 0,
        }
    };
    let mut segments = Vec::new();
    let mut estimate: i64 = 0;
    let mut add = |id, label_key, cost: i64, kind| {
        if cost != 0 {
            estimate = (estimate + cost).max(0);
            segments.push(Segment {
                id,
                label_key,
                gb: cost as f32 / 100.0,
                kind,
            });
        }
    };
    add(
        "console",
        if x { "Series X" } else { "Series S" },
        if x { 385 } else { 355 },
        "base",
    );
    add("resolution", "Resolution", output_cost(output) as i64, "base");
    add("alias_pool", "Alias pool", ALIAS_POOL_OVERHEAD, "base");
    add(
        "title_copies",
        "Title copies / fed heap",
        TITLE_COPIES_FED_HEAP_OVERHEAD,
        "base",
    );
    if value("bvh_quality") != "off" {
        add("rt_bvh", "Hardware RT BVH", RT_BVH_POOL_OVERHEAD, "base");
    }
    if rr {
        add(
            "ray_reconstruction",
            "Ray Reconstruction",
            90,
            "experimental",
        );
    }
    add("frame_generation", "Frame generation", fg, "feature");
    if nvidia
        && value("upscaler") != "off"
        && value("frame_warp") == "on"
        && (fg == 0 || matches!(frame_generator, "default" | "dlss" | "auto"))
    {
        add("frame_warp", "Reflex 2 Frame Warp", 25, "experimental");
    }
    if dlss {
        add(
            "upscaler_mode",
            "Upscaler mode",
            match mode {
                "quality" => 15,
                "ultra-quality" | "ultra quality" => 30,
                "native" => 45,
                _ => 0,
            },
            "feature",
        );
    }
    let tex_saving = match value("texture_detail") {
        "1 level down" | "-1" => -70,
        "2 levels down" | "-2" => -120,
        _ => 0,
    };
    add("texture_detail", "Texture detail", tex_saving, "feature");
    if let Some(sb_mib) = stream_budget_mib
        && sb_mib > 2_880
    {
        let excess = (((sb_mib - 2_880) * 100) + 512) / 1_024;
        add(
            "stream_budget",
            "Texture streaming budget",
            excess as i64,
            "feature",
        );
    }

    let estimate = estimate as u64;
    let total = (hw.vram_bytes.unwrap_or_default() * 100 + 536_870_912) / 1_073_741_824;
    let budget_pct = vram_limit_pct.unwrap_or(88);
    let static_budget = (total * budget_pct + 50) / 100;
    let (budget, dxgi_pressure) = match hw.vram_budget_bytes {
        Some(dxgi_bytes) if dxgi_bytes > 0 => {
            let dxgi_budget = (dxgi_bytes * 100 + 536_870_912) / 1_073_741_824;
            (dxgi_budget, static_budget.saturating_sub(dxgi_budget))
        }
        _ => (static_budget, 0),
    };
    let nonlocal_spill = if budget > 0 {
        estimate.saturating_sub(budget)
    } else {
        0
    };
    let over = budget > 0 && estimate >= budget;
    let tight = budget > 0 && estimate + TIGHT_MARGIN >= budget;
    let mut flagged_controls = Vec::new();
    let mut reasons = Vec::new();
    if tight {
        flagged_controls.extend(
            segments
                .iter()
                .filter(|s| s.gb > 0.0)
                .map(|s| s.id)
                .filter(|&id| {
                    (id != "console" || x)
                        && !matches!(id, "alias_pool" | "title_copies" | "rt_bvh")
                }),
        );
        reasons.push(Reason {
            key: if over {
                "Estimated VRAM use meets or exceeds the usable budget of {0} GB."
            } else {
                "At most {0} GB of VRAM headroom."
            },
            params: vec![if over {
                gb(budget).to_string()
            } else {
                gb(TIGHT_MARGIN).to_string()
            }],
        });
    }
    // RR uses its own model. A forced INT8 model takes precedence over the SR preset.
    let (control, preset) = match opt.dlss_int8.as_str() {
        "m-int8" | "m-perf" => ("dlssInt8", "M"),
        "l-int8" | "l-perf" => ("dlssInt8", "L"),
        _ => ("dlssPreset", opt.dlss_preset.as_str()),
    };
    let compute = budget > 0
        && dlss
        && !rr
        && matches!(hw.arch.as_str(), "turing" | "ampere")
        && matches!(preset.to_ascii_lowercase().as_str(), "l" | "m");
    if compute {
        flagged_controls.push(control);
        reasons.push(Reason {
            key: "DLSS preset {0} is demanding on this GPU. Try preset K.",
            params: vec![preset.into()],
        });
    }
    ConfigFit {
        verdict: if over {
            "over"
        } else if tight || compute {
            "tight"
        } else {
            "fits"
        },
        estimated_gb: gb(estimate),
        budget_gb: gb(budget),
        static_budget_gb: gb(static_budget),
        dxgi_pressure_gb: gb(dxgi_pressure),
        nonlocal_spill_gb: gb(nonlocal_spill),
        total_vram_gb: gb(total),
        arch: hw.arch.clone(),
        segments,
        flagged_controls,
        reasons,
        trim_actions: Vec::new(),
    }
}

pub(crate) fn evaluate_config_fit(hw: &Hardware, config: &Config, settings: &Values) -> ConfigFit {
    let fit = measure(hw, config, settings);
    if fit.verdict == "fits" {
        return fit;
    }
    let mut next = config.clone();
    let mut values = settings.clone();
    let mut actions = Vec::new();
    let mut updated = None;
    for (key, value) in [
        ("ray_reconstruction", "off"),
        ("frame_warp", "off"),
        ("dlssInt8", "off"),
        ("dlssPreset", "default"),
        ("frame_generation", "off"),
        ("upscaler_mode", "performance"),
        ("console", "series-s"),
    ] {
        let current = updated.as_ref().unwrap_or(&fit);
        if current.verdict == "fits" {
            break;
        }
        // Stop reducing memory as soon as we're below budget. Only a remaining
        // compute advisory can still require clearing a preset (including after RR).
        if current.verdict != "over" && !matches!(key, "dlssInt8" | "dlssPreset") {
            continue;
        }
        if !current.flagged_controls.contains(&key) {
            continue;
        }
        match key {
            "console" => next.launch.console = value.into(),
            "dlssInt8" => next.launch.dlss_int8 = value.into(),
            "dlssPreset" => next.launch.dlss_preset = value.into(),
            "ray_reconstruction" => {
                if values.get("upscaler").map(String::as_str) == Some("dlss-rr") {
                    values.insert("upscaler".into(), "dlss".into());
                }
                values.insert(key.into(), value.into());
            }
            _ => {
                values.insert(key.into(), value.into());
            }
        }
        actions.push(TrimAction { key, value });
        updated = Some(measure(hw, &next, &values));
    }
    ConfigFit {
        trim_actions: actions,
        ..fit
    }
}

fn lmb_to_eval_inputs(
    config: &Config,
    doc: &larp_settings_core::toml::LmbDoc,
) -> (Config, Values, Option<u64>, Option<u64>) {
    use larp_settings_core::toml::{LmbValue, migrate_in_place};

    let mut migrated = doc.clone();
    migrate_in_place(&mut migrated);

    let mut effective = config.clone();
    if let Some(console) = migrated
        .get("meta", "console")
        .and_then(LmbValue::as_str)
        .filter(|s| matches!(*s, "series-x" | "series-s"))
    {
        effective.launch.console = console.to_owned();
    }
    if let Some(res) = migrated
        .get("display", "resolution")
        .and_then(LmbValue::scalar_text)
        .filter(|s| !s.is_empty() && !matches!(s.as_str(), "match_monitor" | "default"))
    {
        effective.launch.resolution = res;
    }
    if let Some(preset) = migrated
        .get("graphics", "dlss_preset")
        .and_then(LmbValue::scalar_text)
        .filter(|s| !s.is_empty() && s != "default")
    {
        effective.launch.dlss_preset = preset;
    }

    let mut values = Values::new();
    if let Some(up) = migrated
        .get("graphics", "upscaler")
        .and_then(LmbValue::scalar_text)
    {
        let rr_on = migrated
            .get("graphics", "ray_reconstruction")
            .and_then(LmbValue::as_bool)
            .unwrap_or(false);
        if up == "dlss" && rr_on {
            values.insert("upscaler".into(), "dlss-rr".into());
        } else {
            values.insert("upscaler".into(), up);
        }
    }
    if let Some(rr) = migrated
        .get("graphics", "ray_reconstruction")
        .and_then(LmbValue::as_bool)
    {
        values.insert("ray_reconstruction".into(), if rr { "on" } else { "off" }.into());
    }
    if let Some(mode) = migrated
        .get("graphics", "upscaler_mode")
        .and_then(LmbValue::scalar_text)
    {
        values.insert("upscaler_mode".into(), mode);
    }
    let fg_backend = migrated
        .get("graphics", "fg_backend")
        .and_then(LmbValue::scalar_text)
        .unwrap_or_else(|| "auto".into());
    let fg_gen_mapped = match fg_backend.trim().to_ascii_lowercase().as_str() {
        "dlss_streamline" | "dlss_ngx" => "dlss",
        "xess" => "xess",
        "fsr" => "fsr",
        "mvfg" => "mvfg",
        "off" => "off",
        _ => "auto",
    };
    effective.launch.frame_generator = fg_gen_mapped.into();
    values.insert("frame_generator".into(), fg_gen_mapped.into());
    let fg_mult = if fg_gen_mapped == "off" {
        "off".to_owned()
    } else {
        migrated
            .get("graphics", "fg_multiplier")
            .and_then(LmbValue::scalar_text)
            .unwrap_or_else(|| "off".into())
    };
    values.insert("frame_generation".into(), fg_mult);
    if let Some(latency) = migrated
        .get("graphics", "latency_mode")
        .and_then(LmbValue::scalar_text)
    {
        values.insert(
            "frame_warp".into(),
            if latency.eq_ignore_ascii_case("frame_warp") {
                "on"
            } else {
                "off"
            }
            .into(),
        );
    }
    if let Some(tex) = migrated
        .get("graphics", "texture_detail")
        .and_then(LmbValue::scalar_text)
    {
        values.insert("texture_detail".into(), tex);
    }
    if let Some(bvh) = migrated
        .get("raw_block", "bvh_quality")
        .and_then(LmbValue::scalar_text)
    {
        values.insert("bvh_quality".into(), bvh);
    }

    let stream_budget_mib = migrated
        .get("graphics", "stream_budget")
        .and_then(LmbValue::scalar_text)
        .and_then(|s| s.trim().parse::<u64>().ok())
        .or(config.launch.stream_budget);
    let vram_limit_pct = migrated
        .get("graphics", "vram_limit")
        .and_then(LmbValue::scalar_text)
        .and_then(|s| s.trim().trim_end_matches('%').parse::<u64>().ok())
        .filter(|pct| (50..=95).contains(pct));

    (effective, values, stream_budget_mib, vram_limit_pct)
}

pub fn evaluate_config_fit_from_lmb(
    config: &Config,
    hw: &Hardware,
    doc: &larp_settings_core::toml::LmbDoc,
) -> ConfigFit {
    let (effective, values, stream_budget_mib, vram_limit_pct) = lmb_to_eval_inputs(config, doc);
    let fit = measure_with_lmb_overrides(hw, &effective, &values, stream_budget_mib, vram_limit_pct);
    if fit.verdict == "fits" {
        return fit;
    }
    let mut next = effective.clone();
    let mut next_values = values.clone();
    let mut actions = Vec::new();
    let mut updated = None;
    for (key, value) in [
        ("ray_reconstruction", "off"),
        ("frame_warp", "off"),
        ("dlssInt8", "off"),
        ("dlssPreset", "default"),
        ("frame_generation", "off"),
        ("upscaler_mode", "performance"),
        ("console", "series-s"),
    ] {
        let current = updated.as_ref().unwrap_or(&fit);
        if current.verdict == "fits" {
            break;
        }
        if current.verdict != "over" && !matches!(key, "dlssInt8" | "dlssPreset") {
            continue;
        }
        if !current.flagged_controls.contains(&key) {
            continue;
        }
        match key {
            "console" => next.launch.console = value.into(),
            "dlssInt8" => next.launch.dlss_int8 = value.into(),
            "dlssPreset" => next.launch.dlss_preset = value.into(),
            "ray_reconstruction" => {
                if next_values.get("upscaler").map(String::as_str) == Some("dlss-rr") {
                    next_values.insert("upscaler".into(), "dlss".into());
                }
                next_values.insert(key.into(), value.into());
            }
            _ => {
                next_values.insert(key.into(), value.into());
            }
        }
        actions.push(TrimAction { key, value });
        updated = Some(measure_with_lmb_overrides(
            hw,
            &next,
            &next_values,
            stream_budget_mib,
            vram_limit_pct,
        ));
    }
    ConfigFit {
        trim_actions: actions,
        ..fit
    }
}

pub(crate) fn format_diagnostics_triage_from_lmb(
    hw: &Hardware,
    config: &Config,
    doc: &larp_settings_core::toml::LmbDoc,
) -> String {
    let (effective, values, stream_budget_mib, vram_limit_pct) = lmb_to_eval_inputs(config, doc);
    let fit = evaluate_config_fit_from_lmb(config, hw, doc);
    let opt = &effective.launch;
    let mut active = Vec::new();
    for segment in &fit.segments {
        let key = segment.id;
        let val_str = match key {
            "console" => opt.console.as_str(),
            "resolution" => opt.resolution.as_str(),
            "stream_budget" => {
                if let Some(sb) = stream_budget_mib {
                    active.push(format!("stream_budget={sb}"));
                }
                continue;
            }
            _ => values.get(key).map_or("default", String::as_str),
        };
        active.push(match val_str {
            "on" => key.to_owned(),
            value => format!("{key}={value}"),
        });
    }
    if let Some(pct) = vram_limit_pct {
        active.push(format!("vram_limit={pct}"));
    }
    if let Some(bvh) = values.get("bvh_quality") {
        active.push(format!("bvh_quality={bvh}"));
    }
    if fit.flagged_controls.contains(&"dlssPreset") || opt.dlss_preset != "default" {
        active.push(format!("dlss_preset={}", opt.dlss_preset));
    }
    if fit.flagged_controls.contains(&"dlssInt8") {
        active.push(format!("dlss_int8={}", opt.dlss_int8));
    }
    format!(
        "Config fit: {} (est. {} / {} GB usable on {} GB {}; active: {})",
        fit.verdict,
        fit.estimated_gb,
        fit.budget_gb,
        fit.total_vram_gb,
        fit.arch,
        active.join(", ")
    )
}

/// Builds the neutral `Config fit:` triage line appended to copied diagnostics.
pub(crate) fn format_diagnostics_triage(
    hw: &Hardware,
    config: &Config,
    saved: Option<&Values>,
) -> Option<String> {
    let empty = Values::new();
    let values = saved.unwrap_or(&empty);
    let fit = evaluate_config_fit(hw, config, values);
    if fit.verdict == "fits" {
        return None;
    }
    let opt = &config.launch;
    let mut active = Vec::new();
    for segment in &fit.segments {
        let key = segment.id;
        let value = match key {
            "console" => Some(&opt.console),
            "resolution" => Some(&opt.resolution),
            _ => values.get(key),
        };
        active.push(match value.map_or("default", String::as_str) {
            "on" => key.to_owned(),
            value => format!("{key}={value}"),
        });
    }
    if fit.flagged_controls.contains(&"dlssPreset") {
        active.push(format!("dlss_preset={}", opt.dlss_preset));
    }
    if fit.flagged_controls.contains(&"dlssInt8") {
        active.push(format!("dlss_int8={}", opt.dlss_int8));
    }
    Some(format!(
        "Config fit: {} (est. {} / {} GB usable on {} GB {}; active: {})",
        fit.verdict,
        fit.estimated_gb,
        fit.budget_gb,
        fit.total_vram_gb,
        fit.arch,
        active.join(", ")
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{hardware::architecture, settings};

    fn adapter(name: &str, memory: f64) -> Hardware {
        Hardware {
            arch: architecture(Some(name)),
            gpu: Some(name.into()),
            vendor_id: None,
            vram_bytes: (memory > 0.0).then_some((memory * 1_073_741_824.0) as u64),
            vram_budget_bytes: None,
            vram_current_usage_bytes: None,
            logical_cores: 8,
            cpu: None,
            os: String::new(),
            driver: None,
            monitor_max_width: None,
            monitor_max_height: None,
        }
    }

    #[test]
    fn shared_launcher_cases() {
        let cases: Vec<serde_json::Value> =
            serde_json::from_str(include_str!("../../tests/budget-cases.json")).unwrap();
        for case in cases {
            let name = case["name"].as_str().unwrap();
            let mut hw = adapter(case["gpu"].as_str().unwrap(), case["gb"].as_f64().unwrap());
            if let Some(budget_gb) = case.get("dxgiBudgetGb").and_then(|v| v.as_f64()) {
                hw.vram_budget_bytes = Some((budget_gb * 1_073_741_824.0) as u64);
            }
            let mut config = Config::default();
            config.launch = serde_json::from_value(case["launch"].clone()).unwrap();
            let settings = serde_json::from_value(case["settings"].clone()).unwrap();
            let fit = evaluate_config_fit(&hw, &config, &settings);
            assert_eq!(fit, evaluate_config_fit(&hw, &config, &settings));
            assert_eq!(fit.arch, case["arch"], "{name}");
            assert_eq!(fit.verdict, case["verdict"], "{name}");
            assert_eq!(fit.reasons.is_empty(), fit.verdict == "fits", "{name}");
            assert_eq!(
                fit.estimated_gb,
                case["estimate"].as_f64().unwrap() as f32,
                "{name}"
            );
            assert_eq!(
                fit.budget_gb,
                case["budget"].as_f64().unwrap() as f32,
                "{name}"
            );
            if let Some(spill) = case.get("nonlocalSpill").and_then(|v| v.as_f64()) {
                assert_eq!(fit.nonlocal_spill_gb, spill as f32, "{name}");
            }
            assert_eq!(
                serde_json::json!(fit.flagged_controls),
                case["flagged"],
                "{name}"
            );
            let keys: Vec<_> = fit.trim_actions.iter().map(|a| a.key).collect();
            assert_eq!(serde_json::json!(keys), case["trim"], "{name}");
            assert!(fit.reasons.len() <= 3);
        }
    }

    #[test]
    fn trim_order_round_trips_through_the_real_settings_writer() {
        let hw = adapter("GeForce RTX 3070", 8.0);
        let mut config = Config::default();
        config.launch.console = "series-x".into();
        config.launch.dlss_int8 = "m-perf".into();
        config.launch.dlss_preset = "M".into();
        let data = tempfile::tempdir().unwrap();
        let values = Values::from([
            ("ray_reconstruction".into(), "on".into()),
            ("frame_warp".into(), "on".into()),
            ("frame_generation".into(), "4x".into()),
            ("upscaler_mode".into(), "native".into()),
            ("frame_rate".into(), "60".into()),
        ]);
        let original = settings::save(data.path(), &values).unwrap();
        let fit = evaluate_config_fit(&hw, &config, &original);
        let keys: Vec<_> = fit.trim_actions.iter().map(|a| a.key).collect();
        assert_eq!(
            keys,
            [
                "ray_reconstruction",
                "frame_warp",
                "dlssInt8",
                "dlssPreset",
                "frame_generation",
                "upscaler_mode",
            ]
        );
        let mut changes = Values::new();
        for action in fit.trim_actions {
            match action.key {
                "console" => config.launch.console = action.value.into(),
                "dlssInt8" => config.launch.dlss_int8 = action.value.into(),
                "dlssPreset" => config.launch.dlss_preset = action.value.into(),
                key => {
                    changes.insert(key.into(), action.value.into());
                }
            }
        }
        let saved = settings::save(data.path(), &changes).unwrap();
        assert_eq!(saved.get("frame_rate"), original.get("frame_rate"));
        for (key, value) in &changes {
            assert_eq!(saved.get(key), Some(value), "{key}");
        }
        let after = evaluate_config_fit(&hw, &config, &saved);
        assert_eq!(config.launch.dlss_int8, "off");
        assert_eq!(config.launch.dlss_preset, "default");
        assert_eq!(config.launch.console, "series-x");
        assert_eq!(after.verdict, "tight");
        assert_eq!(after.nonlocal_spill_gb, 0.0);
        assert!(after.trim_actions.is_empty());
    }

    #[test]
    fn ultra_low_6gb_lmb_fits_on_6144_mib_card_and_honors_lmb_knobs() {
        let mut hw = adapter("NVIDIA GeForce RTX 2060", 6.0);
        hw.vendor_id = Some(0x10DE);
        let config = Config::default();

        let dir = tempfile::tempdir().unwrap();
        crate::lmb_settings::apply_preset(dir.path(), "ultra_low_6gb", &hw, false).unwrap();
        let doc = crate::lmb_settings::load_doc(dir.path()).unwrap();

        let fit = evaluate_config_fit_from_lmb(&config, &hw, &doc);
        assert_eq!(fit.verdict, "tight", "{fit:?}");
        assert_eq!(fit.budget_gb, 5.1, "vram_limit=85 on 6 GB -> 5.10 GB");
        assert_eq!(fit.estimated_gb, 4.54);
        assert!(fit.flagged_controls.contains(&"dlssPreset"));

        // Lowering vram_limit to 80% + raising stream_budget to 3600 pushes 6 GB card over/tight
        let mut tight_doc = doc.clone();
        tight_doc.set("graphics", "vram_limit", "80");
        tight_doc.set("graphics", "stream_budget", larp_settings_core::toml::LmbValue::Int(3600));
        let tight_fit = evaluate_config_fit_from_lmb(&config, &hw, &tight_doc);
        assert_eq!(tight_fit.budget_gb, 4.8);
        assert_eq!(tight_fit.verdict, "over", "{tight_fit:?}");

        // Turning off bvh_quality removes rt_bvh (0.16 GB)
        let mut no_bvh = doc.clone();
        no_bvh.set("raw_block", "bvh_quality", "off");
        let no_bvh_fit = evaluate_config_fit_from_lmb(&config, &hw, &no_bvh);
        assert!(!no_bvh_fit.segments.iter().any(|s| s.id == "rt_bvh"));
        assert!((no_bvh_fit.estimated_gb - 4.38).abs() < 0.01);

        // Switching dlss_preset to "k" clears the Turing compute warning
        let mut preset_k = doc;
        preset_k.set("graphics", "dlss_preset", "k");
        let preset_k_fit = evaluate_config_fit_from_lmb(&config, &hw, &preset_k);
        assert_eq!(preset_k_fit.verdict, "fits", "{preset_k_fit:?}");
        assert!(!preset_k_fit.flagged_controls.contains(&"dlssPreset"));
    }
}
