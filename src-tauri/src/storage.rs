use std::{
    fs,
    path::{Component, Path, PathBuf},
    time::{Duration, SystemTime},
};

use serde::{Deserialize, Serialize};

pub const SHOW_BANNER_THRESHOLD_BYTES: u64 = 100 * 1024 * 1024;
const STALE_DOWNLOAD_AGE: Duration = Duration::from_secs(24 * 60 * 60);
const ACTIVE_CACHE_DIR: &str = "cache-v08";
const ACTIVE_CACHE_RECEIPT: &str = "shader-prep-receipt-v08.json";

/// `(cache_dir_name, optional_paired_receipt_filename)` allowlist for superseded caches.
const SUPERSEDED_CACHES: &[(&str, Option<&str>)] = &[
    ("cache-v06", Some("shader-prep-receipt.json")),
    ("cache-v07", Some("shader-prep-receipt-v07.json")),
    ("cache", None),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum StorageItemKind {
    SupersededCache,
    TempDir,
    StaleDownload,
    RotatedLog,
    Quarantine,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StorageItem {
    pub id: String,
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub paired_receipt: Option<String>,
    pub kind: StorageItemKind,
    pub bytes: u64,
    pub rollback_protected: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StorageScanResult {
    pub items: Vec<StorageItem>,
    pub total_reclaimable_bytes: u64,
    pub show_banner: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StorageCleanResult {
    pub deleted_ids: Vec<String>,
    pub reclaimed_bytes: u64,
    pub skipped_rollback_protected: usize,
    pub errors: Vec<String>,
}

/// Checks `FILE_ATTRIBUTE_REPARSE_POINT` (Windows) or symlink bit (non-Windows).
pub fn is_reparse_point(path: &Path) -> bool {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return false;
    };
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
    }
    #[cfg(not(windows))]
    {
        meta.file_type().is_symlink()
    }
}

/// Component-level reparse-point guard: returns `true` if ANY prefix component
/// from root down to `path` is a reparse point / NTFS junction / symlink.
pub fn has_reparse_component(path: &Path) -> bool {
    let mut cur = PathBuf::new();
    for comp in path.components() {
        cur.push(comp);
        if matches!(comp, Component::Prefix(_) | Component::RootDir) {
            continue;
        }
        if is_reparse_point(&cur) {
            return true;
        }
    }
    false
}

fn dir_size_no_reparse(dir: &Path) -> u64 {
    if has_reparse_component(dir) {
        return 0;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };
    let mut total = 0u64;
    for entry in entries.flatten() {
        let p = entry.path();
        if is_reparse_point(&p) {
            continue;
        }
        let Ok(meta) = fs::symlink_metadata(&p) else {
            continue;
        };
        if meta.is_dir() {
            total = total.saturating_add(dir_size_no_reparse(&p));
        } else if meta.is_file() {
            total = total.saturating_add(meta.len());
        }
    }
    total
}

fn is_cache_v08_healthy(install_dir: &Path, active_cache_dir: Option<&Path>) -> bool {
    let cache_dir = active_cache_dir
        .map(Path::to_path_buf)
        .unwrap_or_else(|| install_dir.join(ACTIVE_CACHE_DIR));
    let receipt = install_dir.join(ACTIVE_CACHE_RECEIPT);
    if has_reparse_component(&cache_dir) || has_reparse_component(&receipt) {
        return false;
    }
    if !cache_dir.is_dir() || !receipt.is_file() {
        return false;
    }
    crate::shader_prep::has_valid_v08_receipt(install_dir)
        && crate::shader_prep::shader_cache_has_entries(&cache_dir)
}

fn backup_dir_references_name(dir: &Path, name: &str) -> bool {
    if !dir.is_dir() || has_reparse_component(dir) {
        return false;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return false;
    };
    for entry in entries.flatten() {
        let p = entry.path();
        if is_reparse_point(&p) {
            continue;
        }
        if entry.file_name().to_string_lossy().eq_ignore_ascii_case(name) {
            return true;
        }
        if let Ok(meta) = fs::symlink_metadata(&p) {
            if meta.is_dir() {
                if backup_dir_references_name(&p, name) {
                    return true;
                }
            } else if meta.is_file() && meta.len() <= 2 * 1024 * 1024 {
                if let Ok(text) = fs::read_to_string(&p) {
                    if text.contains(name) {
                        return true;
                    }
                }
            }
        }
    }
    false
}

fn is_rollback_protected(install_dir: &Path, cache_name: &str) -> bool {
    backup_dir_references_name(&install_dir.join("pre-v3-backup"), cache_name)
        || backup_dir_references_name(&install_dir.join("classic-backup"), cache_name)
}

fn is_rotated_log_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.contains(".previous") && lower.ends_with(".log")
}

/// Scans only strict allowlisted locations for safely reclaimable storage.
pub fn scan_reclaimable_storage(
    install_dir: &Path,
    game_running: bool,
    download_active: bool,
    active_cache_dir: Option<&Path>,
    game_dir: Option<&Path>,
) -> StorageScanResult {
    if !install_dir.is_dir() || has_reparse_component(install_dir) {
        return StorageScanResult {
            items: Vec::new(),
            total_reclaimable_bytes: 0,
            show_banner: false,
        };
    }

    let v08_healthy = is_cache_v08_healthy(install_dir, active_cache_dir);
    let mut items = Vec::new();

    if v08_healthy {
        for &(cache_name, receipt_name) in SUPERSEDED_CACHES {
            let cache_path = install_dir.join(cache_name);
            if active_cache_dir.is_some_and(|active| {
                let norm = |p: &Path| {
                    let s = p.to_string_lossy().replace('/', "\\");
                    s.strip_prefix(r"\\?\")
                        .unwrap_or(&s)
                        .trim_end_matches('\\')
                        .to_ascii_lowercase()
                };
                norm(active) == norm(&cache_path)
            }) {
                continue;
            }
            if !cache_path.is_dir() || has_reparse_component(&cache_path) {
                continue;
            }
            let mut bytes = dir_size_no_reparse(&cache_path);
            let paired_receipt = receipt_name.and_then(|rn| {
                let rp = install_dir.join(rn);
                if rp.is_file() && !has_reparse_component(&rp) {
                    bytes = bytes.saturating_add(fs::symlink_metadata(&rp).map(|m| m.len()).unwrap_or(0));
                    Some(rp.to_string_lossy().into_owned())
                } else {
                    None
                }
            });
            items.push(StorageItem {
                id: format!("cache:{cache_name}"),
                path: cache_path.to_string_lossy().into_owned(),
                paired_receipt,
                kind: StorageItemKind::SupersededCache,
                bytes,
                rollback_protected: is_rollback_protected(install_dir, cache_name),
            });
        }
    }

    if !game_running {
        let temp_dir = install_dir.join("data").join("7952987A").join("temp");
        if temp_dir.is_dir() && !has_reparse_component(&temp_dir) {
            let bytes = dir_size_no_reparse(&temp_dir);
            if bytes > 0 {
                items.push(StorageItem {
                    id: "temp:7952987A".to_owned(),
                    path: temp_dir.to_string_lossy().into_owned(),
                    paired_receipt: None,
                    kind: StorageItemKind::TempDir,
                    bytes,
                    rollback_protected: false,
                });
            }
        }
    }

    if !download_active {
        let now = SystemTime::now();
        let mut dl_dirs = vec![
            (install_dir.join("mods").join(".downloads"), "stale-dl:"),
            (
                install_dir.join("mods-vault").join(".downloads"),
                "stale-dl:mods-vault/",
            ),
        ];
        if let Some(engine_root) = active_cache_dir.and_then(Path::parent)
            && !engine_root.as_os_str().is_empty()
            && crate::config::norm_path_key(engine_root) != crate::config::norm_path_key(install_dir)
        {
            dl_dirs.push((
                engine_root.join("mods-vault").join(".downloads"),
                "stale-dl:engine-mods-vault/",
            ));
        }
        for (dl_dir, id_prefix) in dl_dirs {
            if !dl_dir.is_dir() || has_reparse_component(&dl_dir) {
                continue;
            }
            if let Ok(entries) = fs::read_dir(&dl_dir) {
                for entry in entries.flatten() {
                    let p = entry.path();
                    if is_reparse_point(&p) {
                        continue;
                    }
                    let name = entry.file_name().to_string_lossy().into_owned();
                    let lower = name.to_ascii_lowercase();
                    if !(lower.ends_with(".part") || lower.ends_with(".tmp")) {
                        continue;
                    }
                    let Ok(meta) = fs::symlink_metadata(&p) else {
                        continue;
                    };
                    if !meta.is_file() {
                        continue;
                    }
                    let is_stale = meta
                        .modified()
                        .ok()
                        .and_then(|m| now.duration_since(m).ok())
                        .is_some_and(|age| age >= STALE_DOWNLOAD_AGE);
                    if is_stale {
                        items.push(StorageItem {
                            id: format!("{id_prefix}{name}"),
                            path: p.to_string_lossy().into_owned(),
                            paired_receipt: None,
                            kind: StorageItemKind::StaleDownload,
                            bytes: meta.len(),
                            rollback_protected: false,
                        });
                    }
                }
            }
        }
    }

    for log_dir in [
        install_dir.to_path_buf(),
        install_dir.join("logs"),
        install_dir.join("data").join("7952987A").join("logs"),
    ] {
        if !log_dir.is_dir() || has_reparse_component(&log_dir) {
            continue;
        }
        let Ok(entries) = fs::read_dir(&log_dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let p = entry.path();
            if is_reparse_point(&p) {
                continue;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            if !is_rotated_log_name(&name) {
                continue;
            }
            let Ok(meta) = fs::symlink_metadata(&p) else {
                continue;
            };
            if meta.is_file() {
                items.push(StorageItem {
                    id: format!("log:{name}"),
                    path: p.to_string_lossy().into_owned(),
                    paired_receipt: None,
                    kind: StorageItemKind::RotatedLog,
                    bytes: meta.len(),
                    rollback_protected: false,
                });
            }
        }
    }

    if !download_active {
        let mut quarantine_targets = vec![("quarantine:install", install_dir.join(".quarantine"))];
        if let Some(gd) = game_dir.filter(|p| !p.as_os_str().is_empty()) {
            let norm = |p: &Path| {
                let s = p.to_string_lossy().replace('/', "\\");
                s.strip_prefix(r"\\?\")
                    .unwrap_or(&s)
                    .trim_end_matches('\\')
                    .to_ascii_lowercase()
            };
            if norm(gd) != norm(install_dir) {
                quarantine_targets.push(("quarantine:game", gd.join(".quarantine")));
            }
        }
        for (id, qdir) in quarantine_targets {
            if !qdir.is_dir() || has_reparse_component(&qdir) {
                continue;
            }
            let bytes = dir_size_no_reparse(&qdir);
            if bytes == 0 {
                continue;
            }
            items.push(StorageItem {
                id: id.to_owned(),
                path: qdir.to_string_lossy().into_owned(),
                paired_receipt: None,
                kind: StorageItemKind::Quarantine,
                bytes,
                rollback_protected: false,
            });
        }
    }

    let total_reclaimable_bytes: u64 = items
        .iter()
        .filter(|i| !i.rollback_protected)
        .map(|i| i.bytes)
        .fold(0u64, u64::saturating_add);
    let show_banner = v08_healthy && total_reclaimable_bytes >= SHOW_BANNER_THRESHOLD_BYTES;

    StorageScanResult {
        items,
        total_reclaimable_bytes,
        show_banner,
    }
}

/// Deletes eligible scanned items (never deleting `rollback_protected` unless opted in).
pub fn clean_reclaimable_storage(
    install_dir: &Path,
    game_running: bool,
    download_active: bool,
    include_rollback_protected: bool,
    ids: Option<&[String]>,
    active_cache_dir: Option<&Path>,
    game_dir: Option<&Path>,
) -> StorageCleanResult {
    let mut out = StorageCleanResult::default();
    if game_running {
        out.errors
            .push("refusing cleanup while game is running".to_owned());
        return out;
    }
    if download_active {
        out.errors
            .push("refusing cleanup while download is active".to_owned());
        return out;
    }
    let scan = scan_reclaimable_storage(
        install_dir,
        game_running,
        download_active,
        active_cache_dir,
        game_dir,
    );

    for item in scan.items {
        if let Some(selected) = ids {
            if !selected.iter().any(|id| id == &item.id) {
                continue;
            }
        }
        if item.rollback_protected && !include_rollback_protected {
            out.skipped_rollback_protected += 1;
            continue;
        }
        let target = PathBuf::from(&item.path);
        if has_reparse_component(&target) {
            out.errors.push(format!("refusing reparse point: {}", item.path));
            continue;
        }
        let res = match item.kind {
            StorageItemKind::SupersededCache
            | StorageItemKind::TempDir
            | StorageItemKind::Quarantine => fs::remove_dir_all(&target),
            StorageItemKind::StaleDownload | StorageItemKind::RotatedLog => {
                fs::remove_file(&target)
            }
        };
        if let Err(err) = res {
            out.errors.push(format!("{}: {err}", item.path));
            continue;
        }
        if let Some(receipt_str) = &item.paired_receipt {
            let rp = PathBuf::from(receipt_str);
            if rp.exists() && !has_reparse_component(&rp) {
                if let Err(err) = fs::remove_file(&rp) {
                    out.errors.push(format!("{receipt_str}: {err}"));
                    continue;
                }
            }
        }
        out.reclaimed_bytes = out.reclaimed_bytes.saturating_add(item.bytes);
        out.deleted_ids.push(item.id);
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_valid_v08_receipt(root: &Path) {
        let receipt = serde_json::json!({
            "fingerprint": {
                "schemaVersion": crate::shader_prep::RECEIPT_SCHEMA_VERSION,
                "gpu": "Test GPU",
                "driverId": "1.0",
                "buildId": "dev",
                "engineIdentity": "eng",
                "shaderReplaceSig": "none",
                "gameSig": "g",
                "cacheDir": root.join("cache-v08").to_string_lossy().to_ascii_lowercase(),
                "shaderAbiSig": "lmb-v070-packfile-v4:test"
            },
            "completedAtUnix": 1,
            "translated": 1,
            "total": 1,
            "pipelines": 1
        });
        fs::write(
            root.join(ACTIVE_CACHE_RECEIPT),
            serde_json::to_vec(&receipt).unwrap(),
        )
        .unwrap();
    }

    fn seed_healthy_v08(root: &Path) {
        fs::create_dir_all(root.join("cache-v08/shaders")).unwrap();
        fs::write(root.join("cache-v08/shaders/shaders.data"), vec![0u8; 64]).unwrap();
        fs::write(root.join("cache-v08/shaders/shaders.index"), vec![0u8; 64]).unwrap();
        write_valid_v08_receipt(root);
    }

    #[test]
    fn superseded_caches_require_healthy_cache_v08() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("cache-v07")).unwrap();
        fs::write(dir.path().join("cache-v07/old.bin"), vec![1u8; 64]).unwrap();
        fs::write(dir.path().join("shader-prep-receipt-v07.json"), br#"{"v":7}"#).unwrap();

        let scan_no_v08 = scan_reclaimable_storage(dir.path(), false, false, None, None);
        assert!(scan_no_v08.items.is_empty());
        assert!(!scan_no_v08.show_banner);

        // Corrupt receipt still blocks cleanup.
        fs::create_dir_all(dir.path().join("cache-v08/shaders")).unwrap();
        fs::write(dir.path().join("cache-v08/shaders/shaders.data"), vec![0u8; 64]).unwrap();
        fs::write(dir.path().join("cache-v08/shaders/shaders.index"), vec![0u8; 64]).unwrap();
        fs::write(dir.path().join(ACTIVE_CACHE_RECEIPT), b"not-json").unwrap();
        assert!(scan_reclaimable_storage(dir.path(), false, false, None, None).items.is_empty());

        // Legacy non-schema-v2 JSON receipt still blocks cleanup.
        fs::write(dir.path().join(ACTIVE_CACHE_RECEIPT), br#"{"v":8}"#).unwrap();
        assert!(scan_reclaimable_storage(dir.path(), false, false, None, None).items.is_empty());

        // Valid schema-v2 v08 receipt + packfiles unlocks superseded cache.
        write_valid_v08_receipt(dir.path());
        let scan_ok = scan_reclaimable_storage(dir.path(), false, false, None, None);
        assert_eq!(scan_ok.items.len(), 1);
        assert_eq!(scan_ok.items[0].id, "cache:cache-v07");
        assert!(scan_ok.items[0].paired_receipt.is_some());
    }

    #[test]
    fn quarantine_dirs_scanned_and_cleaned_unless_download_active() {
        let dir = tempfile::tempdir().unwrap();
        let game = tempfile::tempdir().unwrap();
        seed_healthy_v08(dir.path());
        let qi = dir.path().join(".quarantine");
        let qg = game.path().join(".quarantine");
        fs::create_dir_all(&qi).unwrap();
        fs::create_dir_all(&qg).unwrap();
        fs::write(qi.join("old.bin"), vec![1u8; 32]).unwrap();
        fs::write(qg.join("old2.bin"), vec![2u8; 64]).unwrap();

        let blocked = scan_reclaimable_storage(dir.path(), false, true, None, Some(game.path()));
        assert!(blocked.items.iter().all(|i| i.kind != StorageItemKind::Quarantine));

        let scan = scan_reclaimable_storage(dir.path(), false, false, None, Some(game.path()));
        assert!(scan.items.iter().any(|i| i.id == "quarantine:install"));
        assert!(scan.items.iter().any(|i| i.id == "quarantine:game"));

        let res = clean_reclaimable_storage(
            dir.path(),
            false,
            false,
            false,
            None,
            None,
            Some(game.path()),
        );
        assert!(res.errors.is_empty());
        assert!(!qi.exists());
        assert!(!qg.exists());
    }

    #[test]
    fn rollback_protected_excluded_unless_opted_in() {
        let dir = tempfile::tempdir().unwrap();
        seed_healthy_v08(dir.path());
        fs::create_dir_all(dir.path().join("cache-v06")).unwrap();
        fs::write(dir.path().join("cache-v06/a.bin"), vec![0u8; 16]).unwrap();
        fs::write(dir.path().join("shader-prep-receipt.json"), br#"{"v":6}"#).unwrap();
        fs::create_dir_all(dir.path().join("classic-backup")).unwrap();
        fs::write(dir.path().join("classic-backup/manifest.json"), br#"{"cache":"cache-v06"}"#).unwrap();

        let scan = scan_reclaimable_storage(dir.path(), false, false, None, None);
        assert_eq!(scan.items.len(), 1);
        assert!(scan.items[0].rollback_protected);
        assert_eq!(scan.total_reclaimable_bytes, 0);

        let skipped = clean_reclaimable_storage(dir.path(), false, false, false, None, None, None);
        assert_eq!(skipped.skipped_rollback_protected, 1);
        assert!(dir.path().join("cache-v06").exists());
        assert!(dir.path().join("shader-prep-receipt.json").exists());

        let forced = clean_reclaimable_storage(dir.path(), false, false, true, None, None, None);
        assert_eq!(forced.deleted_ids, vec!["cache:cache-v06"]);
        assert!(!dir.path().join("cache-v06").exists());
        assert!(!dir.path().join("shader-prep-receipt.json").exists());
    }

    #[test]
    fn never_touches_protected_user_data_or_active_cache() {
        let dir = tempfile::tempdir().unwrap();
        seed_healthy_v08(dir.path());
        let protected = [
            "data/7952987A/storage/state.bin",
            "data/7952987A/saves/slot1.sav",
            "data/7952987A/saves-backup-1/slot1.sav",
            "SavesVault/slot1.sav",
            "bindings.ini",
            "controls.ini",
            "activation-receipt.json",
            "mods/.downloads/active.part",
            "mods-vault/.downloads/active.part",
            "mods-vault/MangoMenu/settings.ini",
            "arabic/gta6_arabic_fr.dll",
            "cache-v08/active.bin",
            "shader-prep-receipt-v08.json",
        ];
        for rel in protected {
            let p = dir.path().join(rel);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(&p, b"keep-me").unwrap();
        }
        // Also add temp dir + rotated log to confirm allowlist items ARE cleaned.
        let temp_file = dir.path().join("data/7952987A/temp/junk.tmp");
        fs::create_dir_all(temp_file.parent().unwrap()).unwrap();
        fs::write(&temp_file, b"temp").unwrap();
        let rot_log = dir.path().join("logs/launcher.previous.log");
        fs::create_dir_all(rot_log.parent().unwrap()).unwrap();
        fs::write(&rot_log, b"oldlog").unwrap();

        // When game is running, temp/ is excluded.
        let running = scan_reclaimable_storage(dir.path(), true, false, None, None);
        assert!(running.items.iter().all(|i| i.kind != StorageItemKind::TempDir));

        let res = clean_reclaimable_storage(dir.path(), false, false, true, None, None, None);
        assert!(res.errors.is_empty());
        assert!(!temp_file.parent().unwrap().exists());
        assert!(!rot_log.exists());
        for rel in protected {
            assert!(dir.path().join(rel).exists(), "must never delete {rel}");
        }
    }

    #[test]
    fn show_banner_threshold_is_100mb() {
        let dir = tempfile::tempdir().unwrap();
        seed_healthy_v08(dir.path());
        fs::create_dir_all(dir.path().join("cache")).unwrap();
        fs::write(
            dir.path().join("cache/blob.bin"),
            vec![0u8; (SHOW_BANNER_THRESHOLD_BYTES - 1) as usize],
        )
        .unwrap();
        assert!(!scan_reclaimable_storage(dir.path(), false, false, None, None).show_banner);

        let f = fs::OpenOptions::new()
            .write(true)
            .open(dir.path().join("cache/blob.bin"))
            .unwrap();
        f.set_len(SHOW_BANNER_THRESHOLD_BYTES).unwrap();
        let scan = scan_reclaimable_storage(dir.path(), false, false, None, None);
        assert!(scan.total_reclaimable_bytes >= SHOW_BANNER_THRESHOLD_BYTES);
        assert!(scan.show_banner);
    }

    #[test]
    fn sibling_engine_active_cache_is_protected_and_engine_stale_downloads_are_detected() {
        let root = tempfile::tempdir().unwrap();
        let base = root.path().join("appdata-port");
        let engine = root.path().join("GTA 6").join("DukkanGames Engine");
        let active_cache = engine.join("cache-v08");
        fs::create_dir_all(&base).unwrap();
        fs::create_dir_all(active_cache.join("shaders")).unwrap();
        fs::write(active_cache.join("shaders/shaders.data"), vec![0u8; 64]).unwrap();
        fs::write(active_cache.join("shaders/shaders.index"), vec![0u8; 64]).unwrap();
        write_valid_v08_receipt(&base);

        // Superseded cache-v06 in base should be eligible while active sibling cache-v08 stays untouched.
        fs::create_dir_all(base.join("cache-v06")).unwrap();
        fs::write(base.join("cache-v06/old.bin"), vec![0u8; 2048]).unwrap();

        // Recent download in sibling engine mods-vault/.downloads is ignored (not stale),
        // while verifying active_cache itself is never listed.
        let dl_dir = engine.join("mods-vault").join(".downloads");
        fs::create_dir_all(&dl_dir).unwrap();
        fs::write(dl_dir.join("fresh.part"), b"active").unwrap();

        let scan = scan_reclaimable_storage(&base, false, false, Some(&active_cache), None);
        assert!(scan.items.iter().any(|i| i.id == "cache:cache-v06"));
        assert!(scan.items.iter().all(|i| !i.path.contains("cache-v08")));
        assert!(scan.items.iter().all(|i| !i.path.contains("fresh.part")));

        let cleaned = clean_reclaimable_storage(&base, false, false, false, None, Some(&active_cache), None);
        assert!(cleaned.errors.is_empty());
        assert!(!base.join("cache-v06").exists());
        assert!(active_cache.join("shaders/shaders.data").is_file());
    }
}
