use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs,
    path::Path,
};

use anyhow::{Context, Result, ensure};
use serde::Serialize;

#[allow(dead_code, clippy::approx_constant)]
#[path = "vendor_title_settings.rs"]
mod title;
pub use title::{Page, SETTINGS};

pub type Values = BTreeMap<String, String>;
pub const DEFAULT: &str = "default";

struct VirtualChoice {
    text: &'static str,
    value: f64,
}

const fn vc(text: &'static str, value: f64) -> VirtualChoice {
    VirtualChoice { text, value }
}

const VIRTUAL_SWITCH: &[VirtualChoice] = &[vc("off", 0.0), vc("on", 1.0)];

struct VirtualSetting {
    key: &'static str,
    label: &'static str,
    description: &'static str,
    choices: &'static [VirtualChoice],
    default_detail: Option<&'static str>,
}

/// Verified LMB v0.8.1 launcher settings mapped via `upscaler = dlss-rr`
/// (`ray_reconstruction`) or via `LARP_*` environment variables at launch (`process.rs`).
const VIRTUAL_SETTINGS: &[VirtualSetting] = &[
    VirtualSetting {
        key: "rr_raw",
        label: "Ray Reconstruction Raw",
        description: "Emits LARP_RR_RAW=1 and LARP_RR_RAW_TITLE=beer for Beer RR.",
        choices: VIRTUAL_SWITCH,
        default_detail: Some("off"),
    },
    VirtualSetting {
        key: "rt_ultra",
        label: "RT Ultra",
        description: "Ray-tracing quality preset (off or crisp).",
        choices: &[vc("off", 0.0), vc("crisp", 1.0)],
        default_detail: Some("off"),
    },
    VirtualSetting {
        key: "fg_camera",
        label: "FG Camera",
        description: "Frame-generation camera mode (projection, synced, or real).",
        choices: &[vc("projection", 0.0), vc("synced", 1.0), vc("real", 2.0)],
        default_detail: Some("projection"),
    },
    VirtualSetting {
        key: "sharpen_mode",
        label: "Sharpen mode",
        description: "CAS (default in v0.8.1) or NIS sharpening.",
        choices: &[vc("cas", 0.0), vc("nis", 1.0)],
        default_detail: Some("cas"),
    },
    VirtualSetting {
        key: "ds_ps5_feel",
        label: "DualSense PS5 feel",
        description: "DualSense haptic feel mode (auto, on, or off).",
        choices: &[vc("auto", 0.0), vc("on", 1.0), vc("off", 2.0)],
        default_detail: Some("auto"),
    },
    VirtualSetting {
        key: "pad_first_person",
        label: "Gamepad first-person toggle",
        description: "Defaults to off in v0.8.1.",
        choices: VIRTUAL_SWITCH,
        default_detail: Some("off"),
    },
    VirtualSetting {
        key: "display_mode",
        label: "Window mode",
        description: "Borderless: fills the whole monitor with Direct Flip and instant Alt+Tab (default). Fullscreen: exclusive fullscreen output. Windowed: standard movable window with a frame. Alt+Enter toggles while playing.",
        choices: &[vc("borderless", 1.0), vc("fullscreen", 2.0), vc("windowed", 0.0)],
        default_detail: Some("borderless"),
    },
    VirtualSetting {
        key: "hdr",
        label: "HDR10",
        description: "HDR10 output (BT.2020 PQ). Requires Windows HDR turned on for your display; falls back cleanly to SDR otherwise.",
        choices: VIRTUAL_SWITCH,
        default_detail: Some("off"),
    },
    VirtualSetting {
        key: "hdr_peak_brightness",
        label: "HDR peak brightness",
        description: "Brightest highlights in HDR, in nits. Set it to your display's peak brightness. The game's default is 1000.",
        choices: &[
            vc("400", 400.0), vc("500", 500.0), vc("600", 600.0), vc("700", 700.0),
            vc("800", 800.0), vc("900", 900.0), vc("1000", 1000.0), vc("1100", 1100.0),
            vc("1200", 1200.0), vc("1300", 1300.0), vc("1400", 1400.0), vc("1500", 1500.0),
            vc("1600", 1600.0), vc("1700", 1700.0), vc("1800", 1800.0), vc("1900", 1900.0),
            vc("2000", 2000.0), vc("2500", 2500.0), vc("3000", 3000.0), vc("4000", 4000.0),
        ],
        default_detail: None,
    },
    VirtualSetting {
        key: "hdr_black_level",
        label: "HDR black level",
        description: "How dark the shadows get in HDR. Lower gives deeper blacks. The game's default is 50.",
        choices: &[
            vc("0", 0.0), vc("5", 5.0), vc("10", 10.0), vc("15", 15.0), vc("20", 20.0),
            vc("25", 25.0), vc("30", 30.0), vc("35", 35.0), vc("40", 40.0), vc("45", 45.0),
            vc("50", 50.0), vc("55", 55.0), vc("60", 60.0), vc("65", 65.0), vc("70", 70.0),
            vc("75", 75.0), vc("80", 80.0), vc("85", 85.0), vc("90", 90.0), vc("95", 95.0),
            vc("100", 100.0),
        ],
        default_detail: None,
    },
    VirtualSetting {
        key: "hdr_brightness",
        label: "HDR brightness",
        description: "Overall brightness of the picture in HDR. Highlights stay under the peak brightness. The game's default is 50.",
        choices: &[
            vc("0", 0.0), vc("5", 5.0), vc("10", 10.0), vc("15", 15.0), vc("20", 20.0),
            vc("25", 25.0), vc("30", 30.0), vc("35", 35.0), vc("40", 40.0), vc("45", 45.0),
            vc("50", 50.0), vc("55", 55.0), vc("60", 60.0), vc("65", 65.0), vc("70", 70.0),
            vc("75", 75.0), vc("80", 80.0), vc("85", 85.0), vc("90", 90.0), vc("95", 95.0),
            vc("100", 100.0),
        ],
        default_detail: None,
    },
    VirtualSetting {
        key: "hdr_paper_white",
        label: "HDR HUD brightness",
        description: "Brightness of the HUD, the game's menus and the F9 and F10 overlays in HDR, in nits. The default is 150.",
        choices: &[
            vc("80", 80.0), vc("100", 100.0), vc("120", 120.0), vc("150", 150.0), vc("180", 180.0),
            vc("203", 203.0), vc("250", 250.0), vc("300", 300.0), vc("400", 400.0), vc("500", 500.0),
        ],
        default_detail: Some("150"),
    },
    VirtualSetting {
        key: "ray_reconstruction",
        label: "Ray Reconstruction",
        description: "Use DLSS to denoise ray-traced reflections and shadows. Requires nvngx_dlssd.dll. The title's spatial filters are configured at startup.",
        choices: VIRTUAL_SWITCH,
        default_detail: Some("off"),
    },
    VirtualSetting {
        key: "frame_warp",
        label: "Reflex 2 Frame Warp",
        description: "Experimental. Warps the 3D view to your aim. RTX, nvngx_latewarp.dll and an upscaler. Alone or with DLSS FG, not FSR/XeSS FG. Off by default.",
        choices: VIRTUAL_SWITCH,
        default_detail: Some("off"),
    },
    VirtualSetting {
        key: "frame_warp_reach",
        label: "Frame Warp reach",
        description: "Degrees Frame Warp may turn a frame (less in 3rd person, vehicles, low FPS). Above 1.9 leaves NGX's cleanest kernel: more edge smear.",
        choices: &[
            vc("1.0", 1.0), vc("1.5", 1.5), vc("1.9", 1.9),
            vc("2.5", 2.5), vc("3.0", 3.0), vc("4.0", 4.0),
        ],
        default_detail: Some("1.9"),
    },
    VirtualSetting {
        key: "depth_of_field",
        label: "Depth of field",
        description: "Experimental. Off: no depth-of-field blur, everything stays in focus.",
        choices: VIRTUAL_SWITCH,
        default_detail: Some("on"),
    },
    VirtualSetting {
        key: "vignette",
        label: "Vignette",
        description: "Experimental. Off: the corners of the picture are not darkened (the final pass runs a little slower).",
        choices: VIRTUAL_SWITCH,
        default_detail: Some("on"),
    },
    VirtualSetting {
        key: "aim_vignette",
        label: "Aim vignette",
        description: "Darker edge vignette when aiming or moving fast.",
        choices: VIRTUAL_SWITCH,
        default_detail: Some("on"),
    },
    VirtualSetting {
        key: "rain_fix",
        label: "Rain fix",
        description: "Fixes rain rendering artifacts on PC.",
        choices: VIRTUAL_SWITCH,
        default_detail: Some("on"),
    },
    VirtualSetting {
        key: "panel_scale",
        label: "Performance overlay size",
        description: "Resize the F9 performance overlay and its text. Large sizes shrink to fit the screen.",
        choices: &[
            vc("75%", 0.75), vc("100%", 1.0), vc("125%", 1.25),
            vc("150%", 1.50), vc("200%", 2.0),
        ],
        default_detail: Some("100%"),
    },
    VirtualSetting {
        key: "perf_alerts",
        label: "Perf Alerts",
        description: "Auto warns only when VRAM, memory or shader compiling hurts FPS (F11 hides it). Always shows what limits FPS at the top. Off: none.",
        choices: &[vc("auto", 1.0), vc("always", 2.0), vc("off", 0.0)],
        default_detail: Some("auto"),
    },
];

#[derive(Clone, Copy)]
enum SettingEntry {
    Title(&'static title::Setting),
    Virtual(&'static VirtualSetting),
}

impl SettingEntry {
    fn key(self) -> &'static str {
        match self {
            Self::Title(s) => s.key,
            Self::Virtual(v) => v.key,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Title(s) => s.label,
            Self::Virtual(v) => v.label,
        }
    }

    fn description(self) -> &'static str {
        match self {
            Self::Title(s) => s.about,
            Self::Virtual(v) => v.description,
        }
    }

    fn choices(self) -> Vec<&'static str> {
        match self {
            Self::Title(s) => s.choices.iter().map(|c| c.text).collect(),
            Self::Virtual(v) => v.choices.iter().map(|c| c.text).collect(),
        }
    }

    fn has_choice(self, text: &str) -> bool {
        match self {
            Self::Title(s) => s.choices.iter().any(|c| c.text == text),
            Self::Virtual(v) => v.choices.iter().any(|c| c.text == text),
        }
    }

    fn default_detail(self) -> Option<&'static str> {
        match self {
            Self::Title(s) => s.target.layer_default(),
            Self::Virtual(v) => v.default_detail,
        }
    }

    fn page(self) -> Page {
        match self {
            Self::Title(s) => s.page,
            Self::Virtual(_) => Page::Picture,
        }
    }

    fn launch_only(self) -> bool {
        match self {
            Self::Title(s) => matches!(s.when, title::When::Start(_)),
            Self::Virtual(_) => false,
        }
    }

    fn is_default_value(self, value: &str) -> bool {
        match self {
            Self::Title(s) => {
                value.eq_ignore_ascii_case(DEFAULT)
                    || (value.eq_ignore_ascii_case("auto")
                        && !s.choices.iter().any(|c| c.text.eq_ignore_ascii_case("auto")))
            }
            Self::Virtual(_) => value.eq_ignore_ascii_case(DEFAULT),
        }
    }

    fn parse_value(self, value: &str) -> Option<&'static str> {
        if self.is_default_value(value) {
            return Some(DEFAULT);
        }
        match self {
            Self::Title(s) => s
                .choices
                .iter()
                .find(|choice| choice.text.eq_ignore_ascii_case(value))
                .or_else(|| {
                    let number = value.parse::<f64>().ok()?;
                    s.choices
                        .iter()
                        .find(|choice| (choice.value - number).abs() < 1e-4)
                })
                .map(|choice| choice.text),
            Self::Virtual(v) => v
                .choices
                .iter()
                .find(|choice| choice.text.eq_ignore_ascii_case(value))
                .or_else(|| {
                    let number = value.parse::<f64>().ok()?;
                    v.choices
                        .iter()
                        .find(|choice| (choice.value - number).abs() < 1e-4)
                })
                .map(|choice| choice.text),
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Definition {
    key: &'static str,
    label: &'static str,
    description: &'static str,
    choices: Vec<&'static str>,
    default_detail: Option<&'static str>,
    advanced: bool,
    launch_only: bool,
}

fn launcher_settings() -> impl Iterator<Item = SettingEntry> {
    SETTINGS
        .iter()
        .map(SettingEntry::Title)
        .chain(VIRTUAL_SETTINGS.iter().map(SettingEntry::Virtual))
}

pub fn definitions() -> Vec<Definition> {
    launcher_settings()
        .map(|def| {
            let mut choices = def.choices();
            if def.key() == "upscaler" {
                choices.retain(|c| *c != "dlss-rr");
            }
            Definition {
                key: def.key(),
                label: def.label(),
                description: def.description(),
                choices,
                default_detail: if def.key() == "motion_blur" {
                    Some("off")
                } else {
                    def.default_detail()
                },
                advanced: def.page() == Page::Untested,
                launch_only: def.launch_only(),
            }
        })
        .collect()
}

pub fn parse(text: &str) -> Values {
    let mut values = Values::new();
    let mut raw_upscaler: Option<&'static str> = None;
    let mut raw_rr: Option<&'static str> = None;
    let mut raw_dark_edges: Option<&'static str> = None;
    let mut raw_vignette: Option<&'static str> = None;
    for (key, value) in text
        .trim_start_matches('\u{feff}')
        .lines()
        .filter_map(entry)
    {
        if key == "dark_edges" {
            let norm = value.trim().to_ascii_lowercase();
            if norm == "off" || norm == "0" || norm == "false" {
                raw_dark_edges = Some("off");
            } else if norm == "on" || norm == "1" || norm == "true" {
                raw_dark_edges = Some("on");
            }
            continue;
        }
        if let Some(def) = launcher_settings()
            .find(|def| !def.launch_only() && def.key() == key)
            && let Some(parsed) = def.parse_value(value)
        {
            if key == "upscaler" {
                raw_upscaler = Some(parsed);
            } else if key == "ray_reconstruction" {
                raw_rr = Some(parsed);
            } else if key == "dark_edges" {
                raw_dark_edges = Some(parsed);
            } else if key == "vignette" {
                raw_vignette = Some(parsed);
            }
            if parsed == DEFAULT {
                values.remove(key);
            } else {
                values.insert(key.into(), parsed.into());
            }
        }
    }
    if raw_upscaler == Some("dlss-rr") {
        values.insert("upscaler".into(), "dlss".into());
        if raw_rr != Some("off") {
            values.insert("ray_reconstruction".into(), "on".into());
        }
    }
    if raw_vignette.is_none() && raw_dark_edges == Some("off") {
        values.insert("vignette".into(), "off".into());
    }
    values
}

pub fn read_optional(path: &Path) -> Result<String> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(text),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(error) => Err(error).with_context(|| format!("Reading {}", path.display())),
    }
}

pub fn atomic_write(path: &Path, data: &[u8]) -> Result<()> {
    persist_staged(stage_write(path, data)?, path, || Ok(()))
}

// Adapted from readmet3xt-lab/Beer-by-Foxhound 7cfbd14 (GPL-3.0-or-later).
// A scanner can briefly hold the destination open after a read. Keep the
// synced file and recheck any concurrent edits before each replacement.
pub(crate) fn persist_staged(
    file: tempfile::NamedTempFile,
    path: &Path,
    check: impl FnMut() -> Result<()>,
) -> Result<()> {
    retry_persist(file, path, check, |file| file.persist(path), std::thread::sleep)
}

fn retry_persist(
    mut file: tempfile::NamedTempFile,
    path: &Path,
    mut check: impl FnMut() -> Result<()>,
    mut persist: impl FnMut(tempfile::NamedTempFile) -> Result<fs::File, tempfile::PersistError>,
    mut sleep: impl FnMut(std::time::Duration),
) -> Result<()> {
    let mut retries = 20;
    loop {
        check()?;
        match persist(file) {
            Ok(_) => return Ok(()),
            Err(e) if e.error.kind() == std::io::ErrorKind::PermissionDenied && retries > 0 => {
                file = e.file;
                retries -= 1;
                sleep(std::time::Duration::from_millis(25));
            }
            Err(e) => return Err(e.error).with_context(|| format!("Replacing {}", path.display())),
        }
    }
}

pub fn stage_write(path: &Path, data: &[u8]) -> Result<tempfile::NamedTempFile> {
    use std::io::Write;
    let parent = path
        .parent()
        .context("Destination has no parent directory")?;
    fs::create_dir_all(parent).with_context(|| format!("Creating {}", parent.display()))?;
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    file.write_all(data)?;
    file.as_file().sync_all()?;
    Ok(file)
}

pub fn path(data_dir: &Path) -> std::path::PathBuf {
    data_dir.join("7952987A").join("settings.ini")
}

pub fn load(data_dir: &Path) -> Result<Values> {
    Ok(parse(&read_optional(&path(data_dir))?))
}

fn comment_only(line: &str) -> Option<String> {
    let (_, value) = line.split_once('=')?;
    let i = value.find([';', '#'])?;
    let leading = &line[..line.len() - line.trim_start().len()];
    Some(format!("{leading}{}", &value[i..]))
}

fn entry(line: &str) -> Option<(&str, &str)> {
    let line = line.trim();
    if line.starts_with([';', '#', '[']) {
        return None;
    }
    let (key, value) = line.split_once('=')?;
    Some((key.trim(), value.split([';', '#']).next()?.trim()))
}

fn rewrite(text: &str, changes: &Values) -> Result<String> {
    let defs: HashMap<_, _> = launcher_settings().map(|def| (def.key(), def)).collect();
    for (key, value) in changes {
        let def = defs
            .get(key.as_str())
            .with_context(|| format!("Unknown setting {key}"))?;
        ensure!(!def.launch_only(), "{key} is a launch setting");
        ensure!(
            value == DEFAULT || def.has_choice(value),
            "Invalid value for {}",
            def.label()
        );
    }

    // Bridge `ray_reconstruction = on` + DLSS <-> LMB `upscaler = dlss-rr`.
    let current = parse(text);
    let mut effective_changes = changes.clone();
    if changes.contains_key("ray_reconstruction") || changes.contains_key("upscaler") {
        let next_up = changes
            .get("upscaler")
            .or_else(|| current.get("upscaler"))
            .map_or(DEFAULT, String::as_str);
        let next_rr = changes
            .get("ray_reconstruction")
            .or_else(|| current.get("ray_reconstruction"))
            .map_or(DEFAULT, String::as_str);
        let had_dlss_rr = text
            .trim_start_matches('\u{feff}')
            .lines()
            .filter_map(entry)
            .rfind(|(k, _)| *k == "upscaler")
            .is_some_and(|(_, v)| v.eq_ignore_ascii_case("dlss-rr"));

        if next_rr == "on" && matches!(next_up, "dlss" | "default") {
            effective_changes.insert("upscaler".into(), "dlss-rr".into());
            effective_changes.insert("ray_reconstruction".into(), DEFAULT.into());
        } else if had_dlss_rr && !changes.contains_key("upscaler") {
            effective_changes.insert("upscaler".into(), "dlss".into());
        }
    }
    let changes = &effective_changes;

    let (bom, source) = text
        .strip_prefix('\u{feff}')
        .map_or(("", text), |source| ("\u{feff}", source));
    let newline = if source.contains("\r\n") || source.is_empty() {
        "\r\n"
    } else {
        "\n"
    };
    let lines: Vec<_> = source.lines().collect();
    let last: HashMap<_, _> = lines
        .iter()
        .enumerate()
        .filter_map(|(i, line)| entry(line).map(|(key, _)| (key, i)))
        .collect();
    let mut explicit_defaults = HashSet::new();
    for (key, value) in lines.iter().filter_map(|line| entry(line)) {
        if let Some(def) = defs.get(key)
            && let Some(value) = def.parse_value(value)
        {
            if value == DEFAULT {
                explicit_defaults.insert(key);
            } else {
                explicit_defaults.remove(key);
            }
        }
    }
    let mut written = HashSet::new();
    let mut out = Vec::with_capacity(lines.len() + changes.len());
    for (i, line) in lines.into_iter().enumerate() {
        let Some((key, value)) = entry(line) else {
            out.push(line.to_owned());
            continue;
        };
        let Some(def) = defs.get(key) else {
            out.push(line.to_owned());
            continue;
        };

        if let Some(new) = changes.get(key) {
            if new != DEFAULT && last.get(key) == Some(&i) {
                let (prefix, value) = line
                    .split_once('=')
                    .context("Missing '=' while updating setting line")?;
                let after_indent = value.trim_start();
                let whitespace = &value[..value.len() - after_indent.len()];
                let suffix = after_indent.find([';', '#']).map_or("", |pos| {
                    let start = after_indent[..pos].trim_end().len();
                    &after_indent[start..]
                });
                let suffix = if suffix.starts_with([';', '#']) {
                    format!(" {suffix}")
                } else {
                    suffix.to_owned()
                };
                out.push(format!("{prefix}={whitespace}{new}{suffix}"));
                written.insert(key);
            } else if let Some(comment) = comment_only(line) {
                out.push(comment);
            }
        } else if def.launch_only()
            || explicit_defaults.contains(key)
            || def.is_default_value(value)
        {
            if let Some(comment) = comment_only(line) {
                out.push(comment);
            }
        } else {
            out.push(line.to_owned());
        }
    }

    for (page, section) in [(Page::Picture, "picture"), (Page::Untested, "untested")] {
        let additions: Vec<_> = launcher_settings()
            .filter_map(|def| {
                let value = changes.get(def.key())?;
                (def.page() == page && value != DEFAULT && !written.contains(def.key()))
                    .then(|| format!("{} = {value}", def.key()))
            })
            .collect();
        if additions.is_empty() {
            continue;
        }
        let header = format!("[{section}]");
        if let Some(start) = out
            .iter()
            .rposition(|line| line.trim().eq_ignore_ascii_case(&header))
        {
            let end = out[start + 1..]
                .iter()
                .position(|line| line.trim_start().starts_with('['))
                .map_or(out.len(), |next| start + 1 + next);
            let after = (start + 1..end)
                .rev()
                .find(|i| entry(&out[*i]).is_some())
                .unwrap_or(start);
            out.splice(after + 1..after + 1, additions);
        } else {
            if out.last().is_some_and(|line| !line.is_empty()) {
                out.push(String::new());
            }
            out.push(header);
            out.extend(additions);
        }
    }

    if out.is_empty() {
        return Ok(bom.to_owned());
    }
    Ok(format!("{bom}{}{newline}", out.join(newline)))
}

pub fn save(data_dir: &Path, changes: &Values) -> Result<Values> {
    let path = path(data_dir);
    let before = read_optional(&path)?;
    let after = rewrite(&before, changes)?;
    if before != after || !path.exists() {
        atomic_write(&path, after.as_bytes())?;
    }
    Ok(parse(&after))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn upscaler_auto_is_unpinned_and_performance_remains_explicit() {
        let key = "upscaler_mode";
        assert_eq!(
            definitions().iter().find(|d| d.key == key).unwrap().default_detail,
            Some("performance")
        );
        let text = "upscaler = off\nupscaler_mode = performance\nupscaler_mode = Auto\n";
        assert!(!parse(text).contains_key(key));
        let explicit = rewrite(text, &Values::from([(key.into(), "performance".into())])).unwrap();
        assert_eq!(parse(&explicit)[key], "performance");
        let reset = rewrite(&explicit, &Values::from([(key.into(), DEFAULT.into())])).unwrap();
        assert!(!reset.contains(key));
        assert_eq!(parse(&reset)["upscaler"], "off");
    }

    #[test]
    fn upscaler_mode_native_loads_by_text_and_number() {
        for line in ["upscaler_mode = native\r\n", "upscaler_mode = 1.0\r\n"] {
            let temp = tempfile::tempdir().unwrap();
            let text = format!("[picture]\r\n{line}");
            atomic_write(&path(temp.path()), text.as_bytes()).unwrap();
            assert_eq!(load(temp.path()).unwrap()["upscaler_mode"], "native", "{line}");
        }
    }

    #[test]
    fn round_trip_preserves_comments_sections_and_f10_edits() {
        let temp = tempfile::tempdir().unwrap();
        let original = concat!(
            "\u{feff}; header\r\n[picture]\r\n",
            "frame_rate = 40 ; cap\r\n",
            "frame_rate = 60 # active\r\n",
            "resolution = 1280x720 ; launch only\r\n",
            "taa = default ; existing note\r\n",
            "upscaler_mode = 0.5\r\n",
            "newer_key = setting\r\n",
            "[untested]\r\n",
            "water_quality = high\r\n",
        );
        atomic_write(&path(temp.path()), original.as_bytes()).unwrap();
        assert_eq!(load(temp.path()).unwrap()["upscaler_mode"], "performance");
        let edits = Values::from([
            ("frame_rate".into(), "30".into()),
            ("motion_blur".into(), "off".into()),
            ("vehicle_hd_count".into(), "4".into()),
        ]);
        let loaded = save(temp.path(), &edits).unwrap();
        let updated = fs::read_to_string(path(temp.path())).unwrap();
        assert!(updated.starts_with("\u{feff}; header\r\n[picture]"));
        for comment in ["; cap", "# active", "; launch only", "; existing note"] {
            assert!(updated.contains(comment));
        }
        assert!(updated.contains("newer_key = setting"));
        assert_eq!(loaded["water_quality"], "high");
        assert_eq!(loaded["frame_rate"], "30");
        assert_eq!(loaded, load(temp.path()).unwrap());
        assert!(!updated.contains("resolution ="));
        assert!(!updated.contains(" = default"));
        assert_eq!(rewrite(&updated, &edits).unwrap(), updated);
    }

    #[test]
    fn removing_a_default_override_does_not_reactivate_a_duplicate() {
        let text = "taa = 1\ntaa = default\n";
        let cleaned = rewrite(text, &Values::new()).unwrap();
        assert!(parse(&cleaned).is_empty());
    }

    #[test]
    fn persist_retries_only_permission_denied_and_keeps_the_staged_file() {
        use std::io::ErrorKind;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.ini");
        for (kind, failures, retries) in [
            (ErrorKind::PermissionDenied, 20, 20),
            (ErrorKind::PermissionDenied, 21, 20),
            (ErrorKind::InvalidInput, 1, 0),
        ] {
            let (mut checks, mut attempts, mut waits) = (0, 0, 0);
            let result = retry_persist(
                stage_write(&path, b"saved").unwrap(),
                &path,
                || {
                    checks += 1;
                    Ok(())
                },
                |file| {
                    attempts += 1;
                    if attempts <= failures {
                        Err(tempfile::PersistError { file, error: kind.into() })
                    } else {
                        file.persist(&path)
                    }
                },
                |delay| {
                    assert_eq!(delay, std::time::Duration::from_millis(25));
                    waits += 1;
                },
            );
            assert_eq!((checks, attempts, waits), (retries + 1, retries + 1, retries));
            if failures == retries {
                result.unwrap();
                assert_eq!(fs::read(&path).unwrap(), b"saved");
            } else {
                assert_eq!(result.unwrap_err().downcast::<std::io::Error>().unwrap().kind(), kind);
            }
        }
    }

    #[test]
    fn concurrent_edit_stops_a_pending_persist_retry() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("bindings.ini");
        fs::write(&path, b"original").unwrap();
        let result = retry_persist(
            stage_write(&path, b"staged").unwrap(),
            &path,
            || {
                ensure!(fs::read(&path)? == b"original", "bindings-changed");
                Ok(())
            },
            |file| Err(tempfile::PersistError { file, error: std::io::ErrorKind::PermissionDenied.into() }),
            |_| fs::write(&path, b"edited").unwrap(),
        );
        assert_eq!(result.unwrap_err().to_string(), "bindings-changed");
        assert_eq!(fs::read(&path).unwrap(), b"edited");
    }

    #[test]
    fn first_person_fov_has_a_distinct_default_and_preserves_camera_mode() {
        let key = "first_person_fov";
        let def = definitions().into_iter().find(|d| d.key == key).unwrap();
        assert_eq!(def.choices, (60..=120).map(|v| v.to_string()).collect::<Vec<_>>());
        let change = |value: &str| Values::from([(key.into(), value.into())]);
        let text = "[picture]\nfirst_person = off\n";
        for value in ["60", "91", "120"] {
            let saved = rewrite(text, &change(value)).unwrap();
            assert_eq!(parse(&saved)[key], value);
            assert_eq!(parse(&saved)["first_person"], "off");
            assert!(!parse(&rewrite(&saved, &change("default")).unwrap()).contains_key(key));
        }
        for invalid in ["59", "121", "90.5", "NaN"] {
            assert!(rewrite(text, &change(invalid)).is_err());
        }
    }

    #[test]
    fn frame_warp_and_ray_reconstruction_round_trip_in_picture_settings() {
        let warp = "frame_warp";
        let rr = "ray_reconstruction";
        let def = definitions().into_iter().find(|d| d.key == warp).unwrap();
        assert_eq!(def.default_detail, Some("off"));
        assert_eq!(def.choices, ["off", "on"]);
        let changes = Values::from([(warp.into(), "on".into()), (rr.into(), "on".into())]);
        let text = rewrite("", &changes).unwrap();
        assert!(text.starts_with("[picture]"));
        assert!(text.contains("upscaler = dlss-rr"), "{text}");
        assert!(!text.contains("ray_reconstruction ="), "{text}");
        assert_eq!(
            parse(&text),
            Values::from([
                ("upscaler".into(), "dlss".into()),
                (warp.into(), "on".into()),
                (rr.into(), "on".into()),
            ])
        );
        let text = text.replace("frame_warp = on", "frame_warp = on ; local experiment");
        let reset = Values::from([(warp.into(), "off".into()), (rr.into(), "off".into())]);
        let saved = rewrite(&text, &reset).unwrap();
        assert!(saved.contains("frame_warp = off ; local experiment"));
        assert!(saved.contains("upscaler = dlss\r\n") || saved.contains("upscaler = dlss\n"));
        assert_eq!(
            parse(&saved),
            Values::from([
                ("upscaler".into(), "dlss".into()),
                (warp.into(), "off".into()),
                (rr.into(), "off".into()),
            ])
        );
        assert!(rewrite("", &Values::from([(warp.into(), "boost".into())])).is_err());

        // Virtual definitions never expose internal dlss-rr choice on upscaler
        let upscaler_def = definitions().into_iter().find(|d| d.key == "upscaler").unwrap();
        assert!(!upscaler_def.choices.contains(&"dlss-rr"));
    }

    #[test]
    fn screen_effect_and_lmb_bridge_settings_round_trip_through_settings_ini() {
        let temp = tempfile::tempdir().unwrap();
        let edits = Values::from([
            ("depth_of_field".into(), "off".into()),
            ("vignette".into(), "off".into()),
            ("aim_vignette".into(), "off".into()),
            ("hdr".into(), "on".into()),
            ("hdr_peak_brightness".into(), "1200".into()),
            ("hdr_paper_white".into(), "203".into()),
            ("display_mode".into(), "windowed".into()),
            ("panel_scale".into(), "125%".into()),
            ("perf_alerts".into(), "off".into()),
            ("rain_fix".into(), "off".into()),
        ]);
        let loaded = save(temp.path(), &edits).unwrap();
        for (key, expected) in &edits {
            assert_eq!(loaded.get(key), Some(expected), "{key}");
        }
        assert!(rewrite("", &Values::from([("resolution".into(), "1920x1080".into())])).is_err());
    }

    #[test]
    fn xess_frame_generator_round_trips_in_picture_settings() {
        let temp = tempfile::tempdir().unwrap();
        let edits = Values::from([
            ("frame_generator".into(), "xess".into()),
            ("frame_generation".into(), "2x".into()),
        ]);
        let loaded = save(temp.path(), &edits).unwrap();
        assert_eq!(loaded.get("frame_generator").map(String::as_str), Some("xess"));
        assert_eq!(loaded.get("frame_generation").map(String::as_str), Some("2x"));
        let raw = fs::read_to_string(path(temp.path())).unwrap();
        assert!(raw.contains("frame_generator = xess"), "{raw}");
    }

    #[test]
    fn legacy_dark_edges_migrates_to_vignette_and_display_mode_supports_fullscreen() {
        let migrated = parse("[picture]\ndark_edges = off\n");
        assert_eq!(migrated.get("vignette").map(String::as_str), Some("off"));

        let preserved = parse("[picture]\ndark_edges = off\nvignette = on\n");
        assert_eq!(preserved.get("vignette").map(String::as_str), Some("on"));

        let explicit_default = parse("[picture]\nvignette = default\ndark_edges = off\n");
        assert!(!explicit_default.contains_key("vignette"));

        let temp = tempfile::tempdir().unwrap();
        let edits = Values::from([("display_mode".into(), "fullscreen".into())]);
        let loaded = save(temp.path(), &edits).unwrap();
        assert_eq!(
            loaded.get("display_mode").map(String::as_str),
            Some("fullscreen")
        );

        let defs = definitions();
        let display_def = defs.iter().find(|d| d.key == "display_mode").unwrap();
        assert_eq!(
            display_def.choices,
            vec!["borderless", "fullscreen", "windowed"]
        );
        let motion_blur_def = defs.iter().find(|d| d.key == "motion_blur").unwrap();
        assert_eq!(motion_blur_def.default_detail, Some("off"));
    }
}
