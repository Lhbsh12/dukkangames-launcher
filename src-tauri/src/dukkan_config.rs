use std::{
    env, fs,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::settings;

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct DukkanConfig {
    pub language: String,
    pub game_path: String,
    pub audio_muted: bool,
}

impl Default for DukkanConfig {
    fn default() -> Self {
        Self {
            language: "en".to_owned(),
            game_path: String::new(),
            audio_muted: false,
        }
    }
}

pub fn normalize_language(raw: &str) -> String {
    let lower = raw.trim().to_ascii_lowercase();
    if lower.starts_with("ar") {
        "ar".to_owned()
    } else {
        "en".to_owned()
    }
}

pub fn default_config_path() -> Option<PathBuf> {
    if let Some(override_path) = env::var_os("DUKKAN_PORT_CONFIG")
        .filter(|v| !v.is_empty())
    {
        return Some(PathBuf::from(override_path));
    }
    env::var_os("LOCALAPPDATA")
        .filter(|v| !v.is_empty())
        .map(|base| {
            PathBuf::from(base)
                .join("DukkanGames")
                .join("Port")
                .join("config.json")
        })
}

pub fn load_from_path(path: &Path) -> Result<DukkanConfig> {
    match fs::read(path) {
        Ok(bytes) => {
            let mut parsed: DukkanConfig = serde_json::from_slice(&bytes)
                .with_context(|| format!("Parsing {}", path.display()))?;
            parsed.language = normalize_language(&parsed.language);
            Ok(parsed)
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(DukkanConfig::default()),
        Err(err) => Err(err).with_context(|| format!("Reading {}", path.display())),
    }
}

pub fn save_to_path(path: &Path, cfg: &DukkanConfig) -> Result<()> {
    let normalized = DukkanConfig {
        language: normalize_language(&cfg.language),
        game_path: cfg.game_path.clone(),
        audio_muted: cfg.audio_muted,
    };
    let mut bytes = serde_json::to_vec_pretty(&normalized)?;
    bytes.push(b'\n');
    settings::atomic_write(path, &bytes)
}

pub fn load_default() -> DukkanConfig {
    if let Some(path) = default_config_path()
        && path.is_file()
        && let Ok(cfg) = load_from_path(&path)
    {
        return cfg;
    }
    DukkanConfig::default()
}

pub fn saved_language_default() -> Option<String> {
    let path = default_config_path()?;
    if path.is_file()
        && let Ok(cfg) = load_from_path(&path)
    {
        return Some(cfg.language);
    }
    None
}

pub fn saved_audio_muted_default() -> bool {
    load_default().audio_muted
}

fn update_language_at(primary: Option<&Path>, lang: &str) -> Result<String> {
    let normalized = normalize_language(lang);
    if let Some(path) = primary {
        let mut cfg = if path.is_file() {
            load_from_path(path).unwrap_or_default()
        } else {
            DukkanConfig::default()
        };
        cfg.language = normalized.clone();
        save_to_path(path, &cfg)?;
    }
    Ok(normalized)
}

pub fn update_language_default(lang: &str) -> Result<String> {
    update_language_at(default_config_path().as_deref(), lang)
}

fn update_audio_muted_at(primary: Option<&Path>, muted: bool) -> Result<bool> {
    if let Some(path) = primary {
        let mut cfg = if path.is_file() {
            load_from_path(path).unwrap_or_default()
        } else {
            DukkanConfig::default()
        };
        cfg.audio_muted = muted;
        save_to_path(path, &cfg)?;
    }
    Ok(muted)
}

pub fn update_audio_muted_default(muted: bool) -> Result<bool> {
    update_audio_muted_at(default_config_path().as_deref(), muted)
}

fn sync_game_path_at(primary: Option<&Path>, game_dir: &Path) -> Result<()> {
    if game_dir.as_os_str().is_empty() {
        return Ok(());
    }
    if let Some(path) = primary {
        let mut cfg = if path.is_file() {
            load_from_path(path).unwrap_or_default()
        } else {
            DukkanConfig::default()
        };
        let next = game_dir.to_string_lossy().into_owned();
        if cfg.game_path != next || !path.is_file() {
            cfg.game_path = next;
            save_to_path(path, &cfg)?;
        }
    }
    Ok(())
}

pub fn sync_game_path_default(game_dir: &Path) -> Result<()> {
    sync_game_path_at(default_config_path().as_deref(), game_dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_dukkan_config_with_language_normalization() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("DukkanGames").join("Port").join("config.json");

        // Missing file defaults cleanly
        let initial = load_from_path(&path).unwrap();
        assert_eq!(initial.language, "en");
        assert_eq!(initial.game_path, "");
        assert!(!initial.audio_muted);

        // Setup wizard writes ar + gamePath + audioMuted
        save_to_path(
            &path,
            &DukkanConfig {
                language: "ar-JO".into(),
                game_path: r"G:\GTA 6\Game Files".into(),
                audio_muted: true,
            },
        )
        .unwrap();

        let loaded = load_from_path(&path).unwrap();
        assert_eq!(loaded.language, "ar");
        assert_eq!(loaded.game_path, r"G:\GTA 6\Game Files");
        assert!(loaded.audio_muted);
    }

    #[test]
    fn updating_language_and_mute_preserves_existing_game_path() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        save_to_path(
            &path,
            &DukkanConfig {
                language: "ar".into(),
                game_path: r"D:\GTA 6\Game Files".into(),
                audio_muted: false,
            },
        )
        .unwrap();

        update_language_at(Some(&path), "EN").unwrap();
        update_audio_muted_at(Some(&path), true).unwrap();

        let reloaded = load_from_path(&path).unwrap();
        assert_eq!(reloaded.language, "en");
        assert_eq!(reloaded.game_path, r"D:\GTA 6\Game Files");
        assert!(reloaded.audio_muted);
    }

    #[test]
    fn coexists_with_bridge_prefs_and_launcher_config_without_overwriting() {
        let dir = tempfile::tempdir().unwrap();
        let dukkan_path = dir.path().join("config.json");
        let bridge_path = dir.path().join("bridge-prefs.json");
        let launcher_path = dir.path().join("launcher-config.json");

        let bridge_raw = br#"{"theme":"dukkan","rtl":true}"#;
        let launcher_raw = br#"{"activeProfile":"custom-user","arabicMode":"on","paths":{"gameDir":"G:\\GTA 6","dataDir":"G:\\Saves"}}"#;
        fs::write(&bridge_path, bridge_raw).unwrap();
        fs::write(&launcher_path, launcher_raw).unwrap();

        update_language_at(Some(&dukkan_path), "ar").unwrap();
        update_audio_muted_at(Some(&dukkan_path), true).unwrap();
        sync_game_path_at(Some(&dukkan_path), Path::new(r"G:\GTA 6")).unwrap();

        assert_eq!(fs::read(&bridge_path).unwrap(), bridge_raw);
        assert_eq!(fs::read(&launcher_path).unwrap(), launcher_raw);
        let cfg = load_from_path(&dukkan_path).unwrap();
        assert_eq!(cfg.language, "ar");
        assert!(cfg.audio_muted);
        assert_eq!(cfg.game_path, r"G:\GTA 6");
    }
}
