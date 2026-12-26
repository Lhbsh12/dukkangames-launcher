#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::{path::{Path, PathBuf}, sync::atomic::Ordering, time::Duration};

use dukkan_setup::{
    DownloaderRuntimeState, ExistingFolderResult, InitialWizardState, ManifestPreview,
    activation::{
        ActivationReceipt, ActivationResult, DEFAULT_API_BASE, activate_code_with_api,
        default_activation_cache_path, default_port_receipt_path,
        sync_receipt_to_port_cache,
    },
    build_initial_wizard_state, evaluate_existing_folder,
    fingerprint::collect_fingerprint,
    gamedownloader::{
        DownloadMode, DownloadOutcome, DownloaderConfig, MANIFEST_PUBLIC_KEY, VerifyRepairReport,
        download_game_data, estimate_committed_bytes, export_file_checklist,
        fetch_verified_manifest, fetch_verified_manifest_with_receipt,
        import_offline_bundle_with_progress, verify_and_repair,
    },
    installer::{
        DEFAULT_PORT_REPO, DEFAULT_SETUP_REPO, PORT_RELEASE_PUBLIC_KEY, PortInstallResult,
        SETUP_LATEST_DOWNLOAD_URL, SETUP_VERSION, SetupSelfUpdateInfo, check_min_client_version,
        check_setup_update as check_setup_update_inner, cleanup_old_setup_binary,
        default_port_config_path, default_port_install_dir, detect_installed_port,
        install_setup_update as install_setup_update_inner,
        load_saved_port_config_primary, save_port_config,
        save_port_config_full, write_port_portable_launcher_config,
    },
    preflight::{
        CheckItem, DriveInfo, OsSystemProvider, PreflightReport, VcppInstallResult,
        collect_os_gpu_summary, derive_gta6_layout, download_and_install_vcpp,
        list_fixed_drives, run_preflight_checks,
    },
};
use tauri::{AppHandle, Emitter, State};

fn require_non_empty_trimmed(raw: &str, label: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        Err(format!("{label} path cannot be empty."))
    } else {
        Ok(trimmed.to_owned())
    }
}

fn load_current_machine_receipt() -> Option<ActivationReceipt> {
    collect_fingerprint().ok().and_then(|fp| {
        let extras = dukkan_setup::activation::legacy_receipt_candidates();
        dukkan_setup::activation::resolve_verified_activation_with_extras(
            &default_activation_cache_path(),
            &default_port_receipt_path(),
            &extras,
            &fp.machine_hash,
            DEFAULT_PORT_REPO,
        )
        .0
        .map(|cached| cached.receipt)
    })
}

#[tauri::command]
fn get_initial_state() -> InitialWizardState {
    build_initial_wizard_state()
}

#[tauri::command]
fn list_drives(required_bytes: Option<u64>) -> Vec<DriveInfo> {
    list_fixed_drives(required_bytes.unwrap_or(0))
}

#[tauri::command]
fn derive_target_layout(selected_path: String) -> serde_json::Value {
    let (gta_root, game_dir, port_dir) = derive_gta6_layout(&selected_path);
    let (engine_dir, cache_dir) = dukkan_setup::preflight::derive_engine_and_cache_dirs(&gta_root);
    serde_json::json!({
        "gtaRoot": gta_root,
        "gameDir": game_dir,
        "portDir": port_dir,
        "engineDir": engine_dir,
        "cacheDir": cache_dir,
    })
}

#[tauri::command]
fn get_audio_muted() -> bool {
    load_saved_port_config_primary(&default_port_config_path())
        .is_some_and(|c| c.audio_muted)
}

#[tauri::command]
fn set_audio_muted(muted: bool) -> Result<bool, String> {
    let saved = save_port_config_full(&default_port_config_path(), None, None, Some(muted))
        .map_err(|e| e.to_string())?;
    Ok(saved.audio_muted)
}

#[tauri::command]
async fn check_setup_update(
    state: State<'_, DownloaderRuntimeState>,
) -> Result<SetupSelfUpdateInfo, String> {
    check_setup_update_inner(
        &state.client,
        "https://api.github.com",
        DEFAULT_SETUP_REPO,
        SETUP_VERSION,
        PORT_RELEASE_PUBLIC_KEY,
    )
    .await
    .map_err(|e| e.to_string())
}

#[tauri::command]
async fn install_setup_update(
    app: AppHandle,
    state: State<'_, DownloaderRuntimeState>,
    launcher: State<'_, dukkan_setup::Launcher>,
) -> Result<bool, String> {
    let launcher_bg = launcher.inner().clone();
    let client = state.client.clone();
    let app_bg = app.clone();
    let did_update = tauri::async_runtime::spawn_blocking(move || -> Result<bool, String> {
        let _lock = dukkan_setup::ops_lock::try_acquire_owned(
            &launcher_bg.op_lock,
            dukkan_setup::ops_lock::OpKind::LauncherUpdate,
        )
        .map_err(|c| format!("Cannot update launcher while {} is active", c.blocked_by.label()))?;
        let _op_guard = launcher_bg
            .operations
            .try_lock()
            .map_err(|_| "Wait for the current operation to finish before updating the launcher.".to_owned())?;
        if launcher_bg.runner.busy() || dukkan_setup::arabic_mod::is_busy() {
            return Err("Stop GTA VI and wait for running installs before updating the launcher.".to_owned());
        }
        tauri::async_runtime::block_on(async move {
            let info = check_setup_update_inner(
                &client,
                "https://api.github.com",
                DEFAULT_SETUP_REPO,
                SETUP_VERSION,
                PORT_RELEASE_PUBLIC_KEY,
            )
            .await
            .map_err(|e| e.to_string())?;
            if !info.update_available {
                return Ok(false);
            }
            if !info.verified_signature {
                return Err("Launcher update signature is missing; use the release page instead.".to_owned());
            }
            let app_for_progress = app_bg.clone();
            install_setup_update_inner(&client, &info, move |stage, done, total| {
                let _ = app_for_progress.emit(
                    "setup-update-progress",
                    serde_json::json!({
                        "stage": stage,
                        "bytesDownloaded": done,
                        "totalBytes": total,
                    }),
                );
            })
            .await
            .map_err(|e| e.to_string())?;
            Ok(true)
        })
    })
    .await
    .map_err(|e| e.to_string())??;
    if did_update {
        app.exit(0);
    }
    Ok(did_update)
}

#[tauri::command]
fn read_clipboard_text() -> dukkan_setup::ClipboardReadResult {
    dukkan_setup::read_windows_clipboard_text()
}

#[tauri::command]
async fn activate_code(
    state: State<'_, DownloaderRuntimeState>,
    code: String,
) -> Result<ActivationResult, String> {
    let fp = collect_fingerprint().map_err(|e| e.to_string())?;
    let (os_summary, gpu_summary) = collect_os_gpu_summary();
    Ok(activate_code_with_api(
        &state.client,
        DEFAULT_API_BASE,
        &default_activation_cache_path(),
        &code,
        &fp.machine_hash,
        SETUP_VERSION,
        &os_summary,
        &gpu_summary,
    )
    .await)
}

#[tauri::command]
async fn fetch_manifest_info(
    state: State<'_, DownloaderRuntimeState>,
    manifest_url: String,
) -> Result<ManifestPreview, String> {
    let manifest = fetch_verified_manifest(&state.client, manifest_url.trim(), MANIFEST_PUBLIC_KEY)
        .await
        .map_err(|e| e.to_string())?;
    let ver_status = check_min_client_version(SETUP_VERSION, &manifest.min_client_version)
        .map_err(|e| e.to_string())?;
    let critical_count = manifest.files.iter().filter(|f| f.critical).count();
    let optional_count = manifest.files.len().saturating_sub(critical_count);
    let mut hosts: Vec<String> = manifest
        .files
        .iter()
        .flat_map(|f| f.mirrors.iter().map(|m| m.url.clone()))
        .collect();
    hosts.sort();
    hosts.dedup();
    Ok(ManifestPreview {
        game_id: manifest.game_id,
        data_version: manifest.data_version,
        total_bytes: manifest.total_bytes,
        min_client_version: manifest.min_client_version,
        update_required: ver_status.update_required,
        file_count: manifest.files.len(),
        critical_count,
        optional_count,
        roots_hash: manifest.roots_hash,
        mirror_hosts: hosts.into_iter().take(6).collect(),
    })
}

#[tauri::command]
async fn run_preflight(
    state: State<'_, DownloaderRuntimeState>,
    target_dir: String,
    manifest_url: Option<String>,
    fallback_total_bytes: Option<u64>,
) -> Result<PreflightReport, String> {
    let trimmed_target = require_non_empty_trimmed(&target_dir, "Target game folder")?;
    let target = PathBuf::from(&trimmed_target);
    let mut total_bytes = fallback_total_bytes.unwrap_or(0);
    let mut already_bytes = 0u64;
    let mut probe_urls = Vec::new();
    let mut update_check_item: Option<CheckItem> = None;

    let cached_receipt = load_current_machine_receipt();
    if let Some(url) = manifest_url.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        if let Ok(manifest) =
            fetch_verified_manifest_with_receipt(&state.client, url, MANIFEST_PUBLIC_KEY, Duration::from_secs(4), cached_receipt.as_ref()).await
        {
            total_bytes = manifest.total_bytes;
            already_bytes = estimate_committed_bytes(&manifest, &target);
            if let Ok(ver_status) = check_min_client_version(SETUP_VERSION, &manifest.min_client_version)
                && ver_status.update_required
            {
                update_check_item = Some(CheckItem {
                    id: "setup_update".to_owned(),
                    level: "red".to_owned(),
                    title_en: format!(
                        "Setup update required (v{} -> v{})",
                        ver_status.current_version, ver_status.min_required_version
                    ),
                    title_ar: format!(
                        "يلزم تحديث أداة التثبيت (v{} ← v{})",
                        ver_status.current_version, ver_status.min_required_version
                    ),
                    detail_en: "A newer DukkanGamesLauncher-Setup.exe is required for this release. Click below to download it, then open the new file.".to_owned(),
                    detail_ar: "يتطلب هذا الإصدار نسخة أحدث من DukkanGamesLauncher-Setup.exe. اضغط بالأسفل لتحميلها ثم افتح الملف الجديد.".to_owned(),
                    action_url: Some(SETUP_LATEST_DOWNLOAD_URL.to_owned()),
                    action_label_en: Some("Download Latest DukkanGamesLauncher-Setup.exe ↗".to_owned()),
                    action_label_ar: Some("تحميل أحدث إصدار من أداة التثبيت ↗".to_owned()),
                    action_kind: None,
                });
            }
            if cached_receipt.is_some() {
                for f in &manifest.files {
                    for m in &f.mirrors {
                        if !probe_urls.contains(&m.url) {
                            probe_urls.push(m.url.clone());
                        }
                    }
                }
                probe_urls.truncate(4);
            } else {
                // Before Step 2 activation, probe the public manifest endpoint so Step 1 doesn't hit 401 on protected /data/* files.
                probe_urls.push(url.to_owned());
            }
        }
    }

    let mut report = run_preflight_checks(
        &state.client,
        &target,
        total_bytes,
        already_bytes,
        &probe_urls,
        &OsSystemProvider,
        &OsSystemProvider,
        &OsSystemProvider,
    )
    .await;
    if let Some(update_item) = update_check_item {
        report.can_proceed = false;
        report.checks.insert(0, update_item);
    }
    Ok(report)
}

#[tauri::command]
async fn install_vcpp_runtime() -> Result<VcppInstallResult, String> {
    download_and_install_vcpp().await.map_err(|e| e.to_string())
}

#[tauri::command]
async fn install_port(
    _app: AppHandle,
    _state: State<'_, DownloaderRuntimeState>,
    _repo: Option<String>,
    _min_port_version: Option<String>,
    _install_dir: String,
    _language: String,
    _game_path: Option<String>,
    _create_shortcuts: bool,
) -> Result<PortInstallResult, String> {
    Err("Deprecated in v3: use engine_ensure_installed to install or verify DukkanGamesEngine.exe.".to_owned())
}

#[tauri::command]
async fn start_game_download(
    app: AppHandle,
    state: State<'_, DownloaderRuntimeState>,
    launcher: State<'_, dukkan_setup::Launcher>,
    manifest_url: String,
    target_dir: String,
    mode: String,
) -> Result<DownloadOutcome, String> {
    let target_trimmed = require_non_empty_trimmed(&target_dir, "Game target folder")?;
    if launcher.runner.busy() {
        return Err("Close GTA VI before starting a game download.".to_owned());
    }
    let _dl_guard = dukkan_setup::ops_lock::try_acquire_owned(
        &launcher.op_lock,
        dukkan_setup::ops_lock::OpKind::Download,
    )
    .map_err(|c| format!("Cannot start download while {} is active", c.blocked_by.label()))?;
    dukkan_setup::preflight::assert_target_is_not_hdd(Path::new(&target_trimmed))
        .map_err(|e| format!("{e:#}"))?;
    state.cancel_flag.store(false, Ordering::SeqCst);
    launcher.cancel_flag.store(false, Ordering::SeqCst);
    let manifest_res = tokio::select! {
        biased;
        _ = dukkan_setup::wait_for_cancel(Some(&state.cancel_flag)) => {
            return Ok(DownloadOutcome {
                status: "paused_aborted".to_owned(),
                degradation_step: 1,
                verify_result: "failed".to_owned(),
                files_verified: 0,
                files_deferred: 0,
                files_repaired: 0,
                bytes_transferred: 0,
                total_bytes: 0,
                mirror_switches: 0,
                retry_count: 0,
                host_used: "none".to_owned(),
                quarantined_files: Vec::new(),
                deficit_bytes: None,
                message_en: "Download paused cleanly; resume anytime from saved progress.".to_owned(),
                message_ar: "تم إيقاف التحميل مؤقتاً مع حفظ التقدم للاستئناف لاحقاً.".to_owned(),
            });
        }
        res = fetch_verified_manifest(&state.client, manifest_url.trim(), MANIFEST_PUBLIC_KEY) => res,
    };
    let manifest = manifest_res.map_err(|e| e.to_string())?;
    let dl_mode = if mode.eq_ignore_ascii_case("critical") || mode.eq_ignore_ascii_case("criticalOnly") {
        DownloadMode::CriticalOnly
    } else {
        DownloadMode::Full
    };
    let cfg = DownloaderConfig {
        activation_receipt: load_current_machine_receipt(),
        ..DownloaderConfig::default()
    };
    let app_clone = app.clone();
    let outcome = download_game_data(
        &state.client,
        &manifest,
        MANIFEST_PUBLIC_KEY,
        &PathBuf::from(&target_trimmed),
        dl_mode,
        &cfg,
        Some(&state.cancel_flag),
        move |evt| {
            let _ = app_clone.emit("game-download-progress", evt);
        },
    )
    .await
    .map_err(|e| e.to_string())?;

    if matches!(outcome.status.as_str(), "completed" | "selective_completed") {
        let _ = save_port_config(&default_port_config_path(), None, Some(&target_trimmed));
    }
    Ok(outcome)
}

#[tauri::command]
fn cancel_game_download(
    state: State<'_, DownloaderRuntimeState>,
    launcher: State<'_, dukkan_setup::Launcher>,
) {
    state.cancel_flag.store(true, Ordering::SeqCst);
    launcher.cancel_flag.store(true, Ordering::SeqCst);
}

#[tauri::command]
async fn verify_or_repair_data(
    app: AppHandle,
    state: State<'_, DownloaderRuntimeState>,
    launcher: State<'_, dukkan_setup::Launcher>,
    manifest_url: String,
    target_dir: String,
    refetch_missing: bool,
) -> Result<VerifyRepairReport, String> {
    let target_trimmed = require_non_empty_trimmed(&target_dir, "Game target folder")?;
    let _vr_guard = dukkan_setup::ops_lock::try_acquire_owned(
        &launcher.op_lock,
        dukkan_setup::ops_lock::OpKind::VerifyRepair,
    )
    .map_err(|c| format!("Cannot verify/repair while {} is active", c.blocked_by.label()))?;
    state.cancel_flag.store(false, Ordering::SeqCst);
    launcher.cancel_flag.store(false, Ordering::SeqCst);
    let manifest_res = tokio::select! {
        biased;
        _ = dukkan_setup::wait_for_cancel(Some(&state.cancel_flag)) => {
            return Ok(VerifyRepairReport {
                ok: false,
                cancelled: true,
                update_required: false,
                auth_failed: false,
                verified_ok: 0,
                repaired: 0,
                fetched_deferred: 0,
                missing_unrepaired: 0,
                quarantined_files: Vec::new(),
                bytes_transferred: 0,
                mirror_switches: 0,
                retry_count: 0,
                host_used: "local-verify".to_owned(),
                message_en: "Verification / repair paused cleanly.".to_owned(),
                message_ar: "تم إيقاف الفحص والإصلاح مؤقتاً.".to_owned(),
            });
        }
        res = fetch_verified_manifest(&state.client, manifest_url.trim(), MANIFEST_PUBLIC_KEY) => res,
    };
    let manifest = manifest_res.map_err(|e| e.to_string())?;
    let cfg = DownloaderConfig {
        activation_receipt: load_current_machine_receipt(),
        ..DownloaderConfig::default()
    };
    let app_clone = app.clone();
    let report = verify_and_repair(
        &state.client,
        &manifest,
        MANIFEST_PUBLIC_KEY,
        &PathBuf::from(&target_trimmed),
        &cfg,
        refetch_missing,
        Some(&state.cancel_flag),
        move |evt| {
            let _ = app_clone.emit("game-download-progress", evt);
        },
    )
    .await
    .map_err(|e| e.to_string())?;
    if report.ok {
        let _ = save_port_config(&default_port_config_path(), None, Some(&target_trimmed));
    }
    Ok(report)
}

#[tauri::command]
async fn verify_existing_folder(
    app: AppHandle,
    state: State<'_, DownloaderRuntimeState>,
    launcher: State<'_, dukkan_setup::Launcher>,
    target_dir: String,
    manifest_url: Option<String>,
) -> Result<ExistingFolderResult, String> {
    let trimmed = require_non_empty_trimmed(&target_dir, "Game target folder")?;
    let _vr_guard = dukkan_setup::ops_lock::try_acquire_owned(
        &launcher.op_lock,
        dukkan_setup::ops_lock::OpKind::VerifyRepair,
    )
    .map_err(|c| format!("Cannot check folder while {} is active", c.blocked_by.label()))?;
    state.cancel_flag.store(false, Ordering::SeqCst);
    launcher.cancel_flag.store(false, Ordering::SeqCst);
    let cfg = DownloaderConfig {
        activation_receipt: load_current_machine_receipt(),
        ..DownloaderConfig::default()
    };
    let app_clone = app.clone();
    Ok(evaluate_existing_folder(
        &state.client,
        &trimmed,
        manifest_url.as_deref(),
        MANIFEST_PUBLIC_KEY,
        &default_port_config_path(),
        &OsSystemProvider,
        &cfg,
        Some(&state.cancel_flag),
        move |evt| {
            let _ = app_clone.emit("game-download-progress", evt);
        },
    )
    .await)
}

#[tauri::command]
async fn export_checklist(
    state: State<'_, DownloaderRuntimeState>,
    manifest_url: String,
    dest_path: String,
) -> Result<String, String> {
    let dest_trimmed = require_non_empty_trimmed(&dest_path, "Destination checklist")?;
    let manifest = fetch_verified_manifest(&state.client, manifest_url.trim(), MANIFEST_PUBLIC_KEY)
        .await
        .map_err(|e| e.to_string())?;
    export_file_checklist(&manifest, &PathBuf::from(&dest_trimmed)).map_err(|e| e.to_string())?;
    Ok(dest_trimmed)
}

#[tauri::command]
async fn import_offline_package(
    app: AppHandle,
    state: State<'_, DownloaderRuntimeState>,
    launcher: State<'_, dukkan_setup::Launcher>,
    bundle_dir: String,
    target_dir: String,
) -> Result<VerifyRepairReport, String> {
    let b_trimmed = require_non_empty_trimmed(&bundle_dir, "Offline bundle folder")?;
    let t_trimmed = require_non_empty_trimmed(&target_dir, "Game target folder")?;
    let _dl_guard = dukkan_setup::ops_lock::try_acquire_owned(
        &launcher.op_lock,
        dukkan_setup::ops_lock::OpKind::Download,
    )
    .map_err(|c| format!("Cannot import offline package while {} is active", c.blocked_by.label()))?;
    dukkan_setup::preflight::assert_target_is_not_hdd(Path::new(&t_trimmed))
        .map_err(|e| format!("{e:#}"))?;
    state.cancel_flag.store(false, Ordering::SeqCst);
    launcher.cancel_flag.store(false, Ordering::SeqCst);
    let cancel = std::sync::Arc::clone(&state.cancel_flag);
    let bdir = PathBuf::from(&b_trimmed);
    let tdir = PathBuf::from(&t_trimmed);
    let app_clone = app.clone();

    let rep = tokio::task::spawn_blocking(move || {
        let cfg = DownloaderConfig {
            activation_receipt: load_current_machine_receipt(),
            ..DownloaderConfig::default()
        };
        import_offline_bundle_with_progress(
            &bdir,
            &tdir,
            MANIFEST_PUBLIC_KEY,
            &cfg,
            Some(&cancel),
            move |evt| {
                let _ = app_clone.emit("game-download-progress", evt);
            },
        )
    })
    .await
    .map_err(|e| format!("Offline import worker failed: {e}"))?
    .map_err(|e| e.to_string())?;

    if rep.ok {
        let _ = save_port_config(&default_port_config_path(), None, Some(&t_trimmed));
    }
    Ok(rep)
}

#[tauri::command]
fn check_port_installed(install_dir: Option<String>) -> bool {
    let dir = install_dir
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(default_port_install_dir);
    detect_installed_port(&dir).is_some()
}

#[tauri::command]
fn finalize_port_config(
    language: String,
    game_path: String,
    launch_now: bool,
    port_dir: Option<String>,
) -> Result<(), String> {
    let gpath = if game_path.trim().is_empty() {
        None
    } else {
        Some(game_path.trim())
    };
    save_port_config(&default_port_config_path(), Some(&language), gpath)
        .map_err(|e| e.to_string())?;
    if let Some(receipt) = load_current_machine_receipt() {
        let _ = sync_receipt_to_port_cache(&receipt);
    }

    if launch_now {
        let dir = port_dir
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(default_port_install_dir);
        let _ = write_port_portable_launcher_config(&dir, gpath);
        let Some(candidate) = detect_installed_port(&dir) else {
            return Err(if language.eq_ignore_ascii_case("ar") {
                "لم يتم العثور على مشغّل دكّان الألعاب بورت في مجلد التثبيت. ارجع للخطوة 3 لإعادة التثبيت.".to_owned()
            } else {
                "DukkanGames Port launcher was not found in the install folder. Re-run Step 3 first.".to_owned()
            });
        };
        std::process::Command::new(&candidate)
            .current_dir(&dir)
            .spawn()
            .map_err(|e| format!("Failed launching {}: {e}", candidate.display()))?;
    }
    Ok(())
}

#[tauri::command]
fn open_external_url(url: String) -> Result<(), String> {
    let parsed = reqwest::Url::parse(url.trim()).map_err(|_| "Invalid URL".to_owned())?;
    if parsed.scheme() != "https" {
        return Err("Only HTTPS external URLs are permitted".to_owned());
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("External URLs must not contain embedded credentials".to_owned());
    }
    let host = parsed
        .host_str()
        .map(|h| h.to_ascii_lowercase())
        .unwrap_or_default();
    let allowed = matches!(
        host.as_str(),
        "dukkangames.com"
            | "www.dukkangames.com"
            | "cdn.dukkangames.com"
            | "wa.me"
            | "github.com"
            | "aka.ms"
            | "nvidia.com"
            | "www.nvidia.com"
            | "learn.microsoft.com"
            | "support.microsoft.com"
            | "www.microsoft.com"
            | "discord.gg"
            | "discord.com"
    ) || host.ends_with(".dukkangames.com")
        || host.ends_with(".github.com")
        || host.ends_with(".nvidia.com")
        || host.ends_with(".microsoft.com")
        || host.ends_with(".discord.com");
    if !allowed {
        return Err("Untrusted external host is not permitted".to_owned());
    }

    #[cfg(windows)]
    {
        #[link(name = "shell32")]
        unsafe extern "system" {
            fn ShellExecuteW(
                hwnd: isize,
                lp_operation: *const u16,
                lp_file: *const u16,
                lp_parameters: *const u16,
                lp_directory: *const u16,
                n_show_cmd: i32,
            ) -> isize;
        }
        let op: Vec<u16> = "open\0".encode_utf16().collect();
        let target: Vec<u16> = parsed.as_str().encode_utf16().chain(std::iter::once(0)).collect();
        let rc = unsafe {
            ShellExecuteW(
                0,
                op.as_ptr(),
                target.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                1,
            )
        };
        if rc <= 32 {
            return Err(format!("Could not open browser (ShellExecute code {rc})"));
        }
    }
    Ok(())
}

#[tauri::command]
fn load_custom_wallpaper(path: String) -> Result<String, String> {
    dukkan_setup::load_custom_wallpaper_data_uri(Path::new(&path))
}

fn resolve_active_cache_dir(base: &Path, runtime_root: &Path) -> Option<PathBuf> {
    for lmb_root in [runtime_root, base] {
        if let Ok(doc) = dukkan_setup::lmb_settings::load_doc(lmb_root) {
            if let Some(meta_dir) = doc
                .get("meta", "cache_dir")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(PathBuf::from)
            {
                let resolved = dukkan_setup::config::resolve_v07_cache_dir(&meta_dir);
                if dukkan_setup::config::validate_path("cacheDir", &resolved).is_ok() {
                    return Some(resolved);
                }
            }
        }
    }
    if let Ok(config) = dukkan_setup::config::Config::load(base) {
        let resolved = dukkan_setup::config::resolve_v07_cache_dir(&config.paths.cache_dir);
        if !resolved.as_os_str().is_empty()
            && dukkan_setup::config::validate_path("cacheDir", &resolved).is_ok()
        {
            return Some(resolved);
        }
    }
    None
}

#[tauri::command]
fn storage_scan(
    state: State<'_, dukkan_setup::Launcher>,
    port_dir: Option<String>,
) -> Result<dukkan_setup::storage::StorageScanResult, String> {
    let base = port_dir
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| state.base.clone());
    let cfg = dukkan_setup::config::Config::load(&state.base)
        .unwrap_or_else(|_| dukkan_setup::config::Config::initial(&state.base));
    let runtime_root = dukkan_setup::config::resolve_runtime_root(&state.base, &cfg);
    let game_running = state.runner.is_running();
    let download_active = state.op_lock.is_active(dukkan_setup::ops_lock::OpKind::Download);
    let active_cache_dir = resolve_active_cache_dir(&base, &runtime_root);
    let game_dir = (!cfg.paths.game_dir.as_os_str().is_empty()).then_some(cfg.paths.game_dir);
    Ok(dukkan_setup::storage::scan_reclaimable_storage(
        &base,
        game_running,
        download_active,
        active_cache_dir.as_deref(),
        game_dir.as_deref(),
    ))
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct StorageCleanRequest {
    #[serde(default)]
    include_rollback_protected: bool,
    #[serde(default)]
    pub ids: Option<Vec<String>>,
}

#[tauri::command]
fn storage_clean(
    state: State<'_, dukkan_setup::Launcher>,
    request: StorageCleanRequest,
    port_dir: Option<String>,
) -> Result<dukkan_setup::storage::StorageCleanResult, String> {
    let _guard = state
        .op_lock
        .try_acquire(dukkan_setup::ops_lock::OpKind::CacheCleaning)
        .map_err(|c| format!("Cannot clean cache while {} is active", c.blocked_by.label()))?;
    let base = port_dir
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| state.base.clone());
    let cfg = dukkan_setup::config::Config::load(&state.base)
        .unwrap_or_else(|_| dukkan_setup::config::Config::initial(&state.base));
    let runtime_root = dukkan_setup::config::resolve_runtime_root(&state.base, &cfg);
    let game_running = state.runner.is_running();
    let download_active = state.op_lock.is_active(dukkan_setup::ops_lock::OpKind::Download);
    let active_cache_dir = resolve_active_cache_dir(&base, &runtime_root);
    let game_dir = (!cfg.paths.game_dir.as_os_str().is_empty()).then_some(cfg.paths.game_dir);
    Ok(dukkan_setup::storage::clean_reclaimable_storage(
        &base,
        game_running,
        download_active,
        request.include_rollback_protected,
        request.ids.as_deref(),
        active_cache_dir.as_deref(),
        game_dir.as_deref(),
    ))
}

#[tauri::command]
fn preflight_enable_large_pages(
    state: State<'_, dukkan_setup::Launcher>,
    ram_gb: Option<f64>,
) -> Result<String, String> {
    let _guard = state
        .op_lock
        .try_acquire(dukkan_setup::ops_lock::OpKind::LargePages)
        .map_err(|c| format!("Cannot adjust large pages while {} is active", c.blocked_by.label()))?;
    let detected_ram = ram_gb.filter(|v| v.is_finite() && *v > 0.0).unwrap_or_else(|| {
        use dukkan_setup::preflight::HardwareProvider;
        OsSystemProvider.collect_hardware().ram_gb
    });
    dukkan_setup::preflight::enable_large_pages_admin(detected_ram).map_err(|e| format!("{e:#}"))
}

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct MigrationStatusResponse {
    detected: bool,
    source_version: Option<String>,
    source_dir: Option<String>,
    target_dir: String,
    migrated: bool,
    items_migrated: Vec<String>,
    warnings: Vec<String>,
}

#[derive(serde::Serialize, serde::Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct MigrationReceipt {
    source_version: Option<String>,
    source_dir: Option<String>,
    migrated_at: String,
    items_migrated: Vec<String>,
    warnings: Vec<String>,
}

fn copy_missing_or_newer_file(src: &Path, dst: &Path) -> std::io::Result<bool> {
    if !src.is_file() {
        return Ok(false);
    }
    if dst.is_file() {
        let sm = std::fs::metadata(src)?.modified().ok();
        let dm = std::fs::metadata(dst)?.modified().ok();
        if let (Some(s), Some(d)) = (sm, dm) {
            if s <= d {
                return Ok(false);
            }
        } else {
            return Ok(false);
        }
    }
    if let Some(parent) = dst.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::copy(src, dst)?;
    Ok(true)
}

fn copy_missing_or_newer_dir(src: &Path, dst: &Path) -> std::io::Result<usize> {
    if !src.is_dir() || dukkan_setup::storage::has_reparse_component(src) {
        return Ok(0);
    }
    std::fs::create_dir_all(dst)?;
    let mut copied = 0usize;
    for entry in std::fs::read_dir(src)?.flatten() {
        let sp = entry.path();
        if dukkan_setup::storage::is_reparse_point(&sp) {
            continue;
        }
        let dp = dst.join(entry.file_name());
        if sp.is_dir() {
            copied += copy_missing_or_newer_dir(&sp, &dp)?;
        } else if copy_missing_or_newer_file(&sp, &dp)? {
            copied += 1;
        }
    }
    Ok(copied)
}

const GTA_SHORTCUT_MARKER: &str = "gta-shortcut-ensured.v1";

fn should_ensure_gta_shortcut(
    base_dir: &Path,
    migrated_this_boot: bool,
    onboarding_completed: bool,
    appdata: Option<&Path>,
) -> bool {
    if base_dir.join(GTA_SHORTCUT_MARKER).is_file() {
        return false;
    }
    let roaming_migrated = appdata.is_some_and(|a| {
        a.join("com.dukkangames.port")
            .join("bridge-prefs.migrated.json")
            .is_file()
    });
    migrated_this_boot
        || onboarding_completed
        || base_dir.join("migration-receipt.json").is_file()
        || base_dir.join("pre-v3-backup").is_dir()
        || base_dir.join("bridge-prefs.migrated.json").is_file()
        || roaming_migrated
}

fn ensure_gta_shortcut_once_with<F>(base_dir: &Path, should_run: bool, ensure_fn: F) -> bool
where
    F: FnOnce() -> anyhow::Result<Vec<String>>,
{
    if !should_run || base_dir.join(GTA_SHORTCUT_MARKER).is_file() {
        return false;
    }
    match ensure_fn() {
        Ok(paths) if !paths.is_empty() => {
            if let Err(err) = dukkan_setup::activation::atomic_write_bytes(
                &base_dir.join(GTA_SHORTCUT_MARKER),
                b"1\n",
            ) {
                eprintln!("[startup] could not write {GTA_SHORTCUT_MARKER}: {err:#}");
            }
            true
        }
        Ok(_) => {
            eprintln!(
                "[startup] Grand Theft Auto VI Desktop shortcut was not confirmed; will retry next launch"
            );
            false
        }
        Err(err) => {
            eprintln!("[startup] failed ensuring Grand Theft Auto VI shortcut: {err:#}");
            false
        }
    }
}

fn run_unified_boot_migrator(
    base_dir: &Path,
    cli: &dukkan_setup::installer::CliArgs,
) -> bool {
    let appdata = std::env::var_os("APPDATA").map(PathBuf::from);
    run_unified_boot_migrator_with_appdata(base_dir, cli, appdata.as_deref())
}

fn run_unified_boot_migrator_with_appdata(
    base_dir: &Path,
    cli: &dukkan_setup::installer::CliArgs,
    appdata: Option<&Path>,
) -> bool {
    let roaming_prefs = appdata
        .map(|a| a.join("com.dukkangames.port").join("bridge-prefs.json"));
    let roaming_prefs_exists = roaming_prefs.as_ref().is_some_and(|p| p.is_file());
    let existing_cfg_present = dukkan_setup::Config::read_saved(base_dir)
        .ok()
        .flatten()
        .is_some();
    let existing_cfg = dukkan_setup::Config::load(base_dir).ok();
    let onboarding_done = existing_cfg.as_ref().is_some_and(|c| c.onboarding_completed);

    let auto_legacy_dir = if !onboarding_done && cli.migrate_from.is_none() && !roaming_prefs_exists {
        let mut cands = Vec::new();
        if let Some(ref cfg) = existing_cfg {
            if let Some(parent) = cfg.paths.game_dir.parent() {
                cands.push(parent.join("DukkanGames Port"));
            }
        }
        if let Ok(exe) = std::env::current_exe() {
            if let Some(p) = exe.parent().and_then(Path::parent) {
                cands.push(p.join("DukkanGames Port"));
            }
        }
        cands.into_iter().find(|p| {
            p != base_dir
                && dukkan_setup::installer::has_port_marker(p)
                && !dukkan_setup::storage::has_reparse_component(p)
        })
    } else {
        None
    };

    let should_run = cli.migrate_from.is_some()
        || cli.consume_bridge_prefs
        || roaming_prefs_exists
        || auto_legacy_dir.is_some();
    if !should_run {
        return false;
    }

    let mut items_migrated: Vec<String> = Vec::new();
    let mut warnings: Vec<String> = Vec::new();
    let mut source_version: Option<String> = None;
    let mut source_dir_path = cli.migrate_from.clone().or(auto_legacy_dir);
    let mut backup_done = false;
    let mut prefs_set_cache_dir = false;

    let mut cfg = existing_cfg.unwrap_or_else(|| dukkan_setup::Config::initial(base_dir));

    let dest_prefs = base_dir.join("bridge-prefs.json");
    let pre_import_prefs = if let Some(ref src_dir) = source_dir_path {
        let p = src_dir.join("bridge-prefs.json");
        p.is_file().then_some(p)
    } else {
        None
    }
    .or_else(|| roaming_prefs.clone().filter(|p| p.is_file()))
    .or_else(|| dest_prefs.is_file().then(|| dest_prefs.clone()));
    let prefs_val = pre_import_prefs
        .as_ref()
        .and_then(|pf| std::fs::read(pf).ok())
        .and_then(|bytes| {
            let stripped = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes);
            serde_json::from_slice::<serde_json::Value>(stripped).ok()
        });
    if source_dir_path.is_none()
        && let Some(ref val) = prefs_val
        && let Some(sd) = val["port_install_dir"].as_str().filter(|s| !s.trim().is_empty())
    {
        let cand = PathBuf::from(sd);
        if cand.is_dir() && !dukkan_setup::storage::has_reparse_component(&cand) {
            source_dir_path = Some(cand);
        }
    }

    if let Some(ref src_dir) = source_dir_path
        && !backup_done
    {
        backup_done = true;
        if let Err(err) = dukkan_setup::installer::create_pre_v3_backup(src_dir, base_dir) {
            warnings.push(format!("Backup warning: {err:#}"));
        } else {
            items_migrated.push("pre-v3-backup".to_owned());
        }
    }

    let imported_prefs = dukkan_setup::installer::import_bridge_prefs(
        source_dir_path.as_deref(),
        appdata,
        &dest_prefs,
    )
    .unwrap_or(false);
    let prefs_file_to_read = if dest_prefs.is_file() {
        Some(dest_prefs.clone())
    } else {
        roaming_prefs.clone().filter(|p| p.is_file())
    };
    if let Some(pf) = prefs_file_to_read {
        if let Ok(raw) = std::fs::read(&pf)
            && let Ok(val) = serde_json::from_slice::<serde_json::Value>(
                raw.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&raw),
            )
        {
            if imported_prefs || roaming_prefs_exists || cli.consume_bridge_prefs {
                items_migrated.push("bridge-prefs.json".to_owned());
            }
            if let Some(ver) = val["from_version"].as_str().filter(|s| !s.trim().is_empty()) {
                source_version = Some(ver.to_owned());
            }
            if source_dir_path.is_none()
                && let Some(sd) = val["port_install_dir"].as_str().filter(|s| !s.trim().is_empty())
            {
                let cand = PathBuf::from(sd);
                if cand.is_dir() && !dukkan_setup::storage::has_reparse_component(&cand) {
                    source_dir_path = Some(cand);
                }
            }
            if let Some(ref src_dir) = source_dir_path
                && !backup_done
            {
                if let Err(err) = dukkan_setup::installer::create_pre_v3_backup(src_dir, base_dir) {
                    warnings.push(format!("Backup warning: {err:#}"));
                } else {
                    items_migrated.push("pre-v3-backup".to_owned());
                }
            }
            if let Some(g) = val["game_dir"].as_str().filter(|s| !s.trim().is_empty()) {
                cfg.paths.game_dir = PathBuf::from(g);
            }
            if let Some(d) = val["data_dir"].as_str().filter(|s| !s.trim().is_empty()) {
                cfg.paths.data_dir = PathBuf::from(d);
            }
            if let Some(c) = val["cache_dir"].as_str().filter(|s| !s.trim().is_empty()) {
                cfg.paths.cache_dir =
                    dukkan_setup::config::resolve_v07_cache_dir(Path::new(c));
                prefs_set_cache_dir = true;
            }
            if let Some(am) = val["arabic_mode"].as_str().filter(|s| !s.trim().is_empty()) {
                cfg.arabic_mode = dukkan_setup::arabic_mod::normalize_mode(am);
            }
            if let Some(af) = val["arabic_font"].as_str().filter(|s| !s.trim().is_empty()) {
                cfg.arabic_font = dukkan_setup::arabic_mod::normalize_font(af);
            }
            if let Some(md) = val["mods_dir"].as_str().filter(|s| !s.trim().is_empty()) {
                cfg.paths.mods_dir = PathBuf::from(md);
            }
            if let Some(le) = val["larp_exe"].as_str().filter(|s| !s.trim().is_empty()) {
                let p = PathBuf::from(le);
                if p.is_file() {
                    cfg.paths.larp_exe = p;
                }
            }
            if let Some(bp) = val["bindings_path"].as_str().filter(|s| !s.trim().is_empty()) {
                let p = PathBuf::from(bp);
                if p.is_file() {
                    cfg.paths.bindings = p;
                }
            }
        }
    }

    let resolved_engine_root = dukkan_setup::config::v3_engine_root_for_exe(&cfg.paths.larp_exe);
    if let Some(ref engine_root) = resolved_engine_root
        && dukkan_setup::mods::is_legacy_port_mods_or_vault_path(
            &cfg.paths.mods_dir,
            engine_root,
        )
    {
        cfg.paths.mods_dir = PathBuf::new();
    }

    if let Some(ref src_dir) = source_dir_path {
        let mut legacy_data_dir_cand: Option<PathBuf> = None;
        if let Ok(Some(legacy_cfg)) = dukkan_setup::Config::read_saved(src_dir) {
            if cfg.paths.game_dir.as_os_str().is_empty() && !legacy_cfg.paths.game_dir.as_os_str().is_empty() {
                cfg.paths.game_dir = legacy_cfg.paths.game_dir;
            }
            if !legacy_cfg.paths.data_dir.as_os_str().is_empty() {
                legacy_data_dir_cand = Some(legacy_cfg.paths.data_dir);
            }
            if ((!existing_cfg_present && !prefs_set_cache_dir) || cfg.paths.cache_dir.as_os_str().is_empty())
                && !legacy_cfg.paths.cache_dir.as_os_str().is_empty()
            {
                cfg.paths.cache_dir = dukkan_setup::config::resolve_v07_cache_dir(&legacy_cfg.paths.cache_dir);
            }
        }
        if src_dir != base_dir {
            let current_has_saves = cfg.paths.data_dir.is_dir()
                && dukkan_setup::pcsetup::has_saved_game_data(&cfg.paths.data_dir);
            if !current_has_saves {
                let mut data_candidates = Vec::with_capacity(2);
                if let Some(ld) = legacy_data_dir_cand {
                    data_candidates.push(ld);
                }
                data_candidates.push(src_dir.join("data"));
                if let Some(chosen_data) = data_candidates.into_iter().find(|p| {
                    p.is_dir()
                        && !dukkan_setup::storage::has_reparse_component(p)
                        && dukkan_setup::pcsetup::has_saved_game_data(p)
                }) {
                    cfg.paths.data_dir = chosen_data;
                    items_migrated.push("data".to_owned());
                }
            }
            for fname in ["lmb.toml", "bindings.ini", "controls.ini", "activation-receipt.json"] {
                if copy_missing_or_newer_file(&src_dir.join(fname), &base_dir.join(fname)).unwrap_or(false) {
                    items_migrated.push(fname.to_owned());
                }
            }
            let mods_target_root = resolved_engine_root.as_deref().unwrap_or(base_dir);
            if src_dir.as_path() != mods_target_root {
                if resolved_engine_root.is_some() {
                    if let Ok(true) = dukkan_setup::mods::consolidate_legacy_port_mods_into_engine(
                        src_dir,
                        mods_target_root,
                    ) {
                        items_migrated.push("mods".to_owned());
                    }
                    if copy_missing_or_newer_dir(
                        &src_dir.join("arabic"),
                        &mods_target_root.join("arabic"),
                    )
                    .unwrap_or(0)
                        > 0
                    {
                        items_migrated.push("arabic".to_owned());
                    }
                } else {
                    for dname in ["mods", "arabic"] {
                        if copy_missing_or_newer_dir(&src_dir.join(dname), &base_dir.join(dname))
                            .unwrap_or(0)
                            > 0
                        {
                            items_migrated.push(dname.to_owned());
                        }
                    }
                }
            }
            if copy_missing_or_newer_dir(&src_dir.join("SavesVault"), &base_dir.join("SavesVault"))
                .unwrap_or(0)
                > 0
            {
                items_migrated.push("SavesVault".to_owned());
            }
        }
    }
    if let Some(a) = appdata {
        let rr = a.join("com.dukkangames.port").join("activation-receipt.json");
        if copy_missing_or_newer_file(&rr, &base_dir.join("activation-receipt.json")).unwrap_or(false)
            && !items_migrated.contains(&"activation-receipt.json".to_owned())
        {
            items_migrated.push("activation-receipt.json".to_owned());
        }
    }

    let game_ready = !cfg.paths.game_dir.as_os_str().is_empty()
        && cfg.paths.game_dir.join(dukkan_setup::config::GAME_EXE).is_file();
    let receipt_ok = dukkan_setup::receipt_gate::verify_local_receipt(Some(base_dir)).valid;
    if game_ready && receipt_ok {
        cfg.onboarding_completed = true;
    }
    if let Err(err) = cfg.save(base_dir) {
        warnings.push(format!("Config save warning: {err:#}"));
    }

    // Rename consumed bridge-prefs.json so subsequent boots do not re-run migration.
    if let Some(ref rp) = roaming_prefs {
        if rp.is_file() {
            let _ = std::fs::rename(rp, rp.with_file_name("bridge-prefs.migrated.json"));
        }
    }
    if let Some(ref src_dir) = source_dir_path {
        let sp = src_dir.join("bridge-prefs.json");
        if sp.is_file() && src_dir != base_dir {
            let _ = std::fs::rename(&sp, src_dir.join("bridge-prefs.migrated.json"));
        }
    }

    let now_s = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
        .to_string();
    let receipt = MigrationReceipt {
        source_version,
        source_dir: source_dir_path
            .map(|p| p.to_string_lossy().trim_start_matches(r"\\?\").to_owned()),
        migrated_at: now_s,
        items_migrated,
        warnings,
    };
    if let Ok(encoded) = serde_json::to_vec_pretty(&receipt) {
        let _ = dukkan_setup::activation::atomic_write_bytes(
            &base_dir.join("migration-receipt.json"),
            &encoded,
        );
    }
    true
}

#[tauri::command]
fn migration_status(state: State<'_, dukkan_setup::Launcher>) -> MigrationStatusResponse {
    let receipt_path = state.base.join("migration-receipt.json");
    if let Ok(raw) = std::fs::read_to_string(&receipt_path)
        && let Ok(rec) = serde_json::from_str::<MigrationReceipt>(&raw)
    {
        return MigrationStatusResponse {
            detected: true,
            source_version: rec.source_version,
            source_dir: rec.source_dir,
            target_dir: state.base.to_string_lossy().into_owned(),
            migrated: true,
            items_migrated: rec.items_migrated,
            warnings: rec.warnings,
        };
    }
    let pre_v3 = state.base.join("pre-v3-backup");
    let bridge_prefs = state.base.join("bridge-prefs.json");
    let mut items = Vec::new();
    if bridge_prefs.is_file() {
        items.push("bridge-prefs.json".to_owned());
    }
    if state.base.join("SavesVault").is_dir() {
        items.push("SavesVault".to_owned());
    }
    if state.base.join("activation-receipt.json").is_file() {
        items.push("activation-receipt.json".to_owned());
    }
    if state.base.join("bindings.ini").is_file() {
        items.push("bindings.ini".to_owned());
    }
    MigrationStatusResponse {
        detected: pre_v3.is_dir() || bridge_prefs.is_file(),
        source_version: None,
        source_dir: None,
        target_dir: state.base.to_string_lossy().into_owned(),
        migrated: pre_v3.is_dir(),
        items_migrated: items,
        warnings: Vec::new(),
    }
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct EngineEnsureResult {
    ready: bool,
    exe_path: Option<String>,
    cache_dir: Option<String>,
    source: Option<String>,
    version: Option<String>,
}

#[tauri::command]
async fn engine_ensure_installed(
    app: AppHandle,
    state: State<'_, dukkan_setup::Launcher>,
    config: Option<dukkan_setup::config::Config>,
    force_update: Option<bool>,
) -> Result<EngineEnsureResult, String> {
    if state.runner.busy() {
        return Err("Close GTA VI before installing or updating the engine.".to_owned());
    }
    let _eng_guard = dukkan_setup::ops_lock::try_acquire_owned(
        &state.op_lock,
        dukkan_setup::ops_lock::OpKind::EngineUpdate,
    )
    .map_err(|c| format!("Cannot install engine while {} is active", c.blocked_by.label()))?;

    let launcher_bg = state.inner().clone();
    let app_bg = app.clone();
    let force_update = force_update.unwrap_or(false);
    tauri::async_runtime::spawn_blocking(move || -> Result<EngineEnsureResult, String> {
        let cfg = config
            .or_else(|| dukkan_setup::Config::load(&launcher_bg.base).ok())
            .unwrap_or_else(|| dukkan_setup::Config::initial(&launcher_bg.base));
        let configured = cfg.paths.larp_exe.clone();
        let configured_in_legacy = configured
            .parent()
            .is_some_and(dukkan_setup::config::is_legacy_port_dir);

        // Search ONLY v3-owned engine locations — NEVER attach to or overwrite a legacy
        // DukkanGamesPort.exe directory so rollback stays 100% intact.
        let mut roots: Vec<PathBuf> = Vec::new();
        if let Some(sibling) = dukkan_setup::config::sibling_engine_dir_for_game(&cfg.paths.game_dir)
        {
            roots.push(sibling);
        }
        if let Some(parent) = configured.parent()
            && !parent.as_os_str().is_empty()
            && !configured_in_legacy
        {
            roots.push(parent.to_path_buf());
        }
        roots.push(launcher_bg.base.join("engine"));
        if !dukkan_setup::config::is_legacy_port_dir(&launcher_bg.base) {
            roots.push(launcher_bg.base.clone());
        }

        let mut found: Option<PathBuf> = if !configured.as_os_str().is_empty()
            && configured.is_file()
            && !configured_in_legacy
        {
            Some(configured.clone())
        } else {
            None
        };
        if found.is_none() {
            let root_refs: Vec<&Path> = roots.iter().map(PathBuf::as_path).collect();
            found = dukkan_setup::engine_mgr::find_installed_engine(&root_refs);
        }

        if !force_update
            && let Some(ref exe) = found
            && dukkan_setup::engine_mgr::is_v3_compatible_engine(exe)
        {
            let existing_ver = exe
                .parent()
                .and_then(|p| std::fs::read_to_string(p.join(dukkan_setup::engine_mgr::ENGINE_META_FILE)).ok())
                .and_then(|raw| dukkan_setup::engine_mgr::parse_engine_meta(&raw).ok())
                .map(|m| m.version);
            let resolved_cache_dir = {
                let _io = dukkan_setup::port_commands::lock_unpoisoned(&launcher_bg.settings_io);
                let mut saved = dukkan_setup::Config::load(&launcher_bg.base)
                    .unwrap_or_else(|_| cfg.clone());
                let mut dirty = false;
                if saved.paths.game_dir.as_os_str().is_empty()
                    && !cfg.paths.game_dir.as_os_str().is_empty()
                {
                    saved.paths.game_dir = cfg.paths.game_dir.clone();
                    dirty = true;
                }
                if saved.paths.larp_exe != *exe {
                    saved.paths.larp_exe = exe.clone();
                    dirty = true;
                }
                let before_cache = saved.paths.cache_dir.clone();
                if let Some(parent) = exe.parent() {
                    let _ = dukkan_setup::port_commands::maybe_relocate_shader_cache(parent, &mut saved);
                }
                if dukkan_setup::config::norm_path_key(&saved.paths.cache_dir)
                    != dukkan_setup::config::norm_path_key(&before_cache)
                {
                    dirty = true;
                }
                if dirty {
                    let _ = saved.save(&launcher_bg.base);
                }
                (!saved.paths.cache_dir.as_os_str().is_empty())
                    .then(|| saved.paths.cache_dir.to_string_lossy().into_owned())
            };
            return Ok(EngineEnsureResult {
                ready: true,
                exe_path: Some(exe.to_string_lossy().into_owned()),
                cache_dir: resolved_cache_dir,
                source: Some("existing".to_owned()),
                version: existing_ver,
            });
        }

        // Fresh installs place DukkanGamesEngine.exe + cache-v08 in `<GTA 6>\DukkanGames Engine`
        // (outside `Game Files`, inside the GTA 6 main folder on SSD) so C: stays lightweight.
        let dest_dir = found
            .as_deref()
            .and_then(Path::parent)
            .filter(|p| !p.as_os_str().is_empty() && !dukkan_setup::config::is_legacy_port_dir(p))
            .map(Path::to_path_buf)
            .unwrap_or_else(|| {
                dukkan_setup::config::preferred_engine_dir(&launcher_bg.base, &cfg.paths.game_dir)
            });
        let client = reqwest::blocking::Client::builder()
            .https_only(true)
            .connect_timeout(Duration::from_secs(15))
            .timeout(Duration::from_secs(300))
            .user_agent(format!("DukkanGamesLauncher/{SETUP_VERSION}"))
            .build()
            .map_err(|e| format!("Failed to build engine HTTP client: {e}"))?;
        let app_for_evt = app_bg.clone();
        let (installed_exe, meta) =
            dukkan_setup::engine_mgr::install_verified_engine(&client, &dest_dir, move |stage, bytes, total, msg| {
                let _ = app_for_evt.emit(
                    "engine-install-progress",
                    serde_json::json!({
                        "stage": stage,
                        "bytes": bytes,
                        "total": total,
                        "message": msg,
                    }),
                );
            })
            .map_err(|e| format!("{e:#}"))?;
        // Carry over an initial lmb.toml from base if the new engine folder doesn't have one yet.
        let base_lmb = launcher_bg.base.join("lmb.toml");
        let dest_lmb = dest_dir.join("lmb.toml");
        if base_lmb.is_file() && !dest_lmb.exists() && !dukkan_setup::storage::has_reparse_component(&dest_dir) {
            let _ = std::fs::copy(&base_lmb, &dest_lmb);
        }
        let resolved_cache_dir = {
            let _io = dukkan_setup::port_commands::lock_unpoisoned(&launcher_bg.settings_io);
            let mut saved = dukkan_setup::Config::load(&launcher_bg.base)
                .unwrap_or_else(|_| cfg.clone());
            if saved.paths.game_dir.as_os_str().is_empty()
                && !cfg.paths.game_dir.as_os_str().is_empty()
            {
                saved.paths.game_dir = cfg.paths.game_dir.clone();
            }
            saved.paths.larp_exe = installed_exe.clone();
            let _ = dukkan_setup::port_commands::maybe_relocate_shader_cache(&dest_dir, &mut saved);
            saved
                .save(&launcher_bg.base)
                .map_err(|e| format!("Saving engine path failed: {e:#}"))?;
            (!saved.paths.cache_dir.as_os_str().is_empty())
                .then(|| saved.paths.cache_dir.to_string_lossy().into_owned())
        };
        let source = if found.is_some() {
            "upgraded"
        } else {
            "installed"
        };
        Ok(EngineEnsureResult {
            ready: true,
            exe_path: Some(installed_exe.to_string_lossy().into_owned()),
            cache_dir: resolved_cache_dir,
            source: Some(source.to_owned()),
            version: Some(meta.version),
        })
    })
    .await
    .map_err(|e| format!("Engine install task failed: {e}"))?
}

#[tauri::command]
async fn engine_check_update(
    state: State<'_, dukkan_setup::Launcher>,
) -> Result<dukkan_setup::engine_mgr::EngineMeta, String> {
    let op_lock = state.op_lock.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let _guard = op_lock
            .try_acquire(dukkan_setup::ops_lock::OpKind::EngineUpdate)
            .map_err(|c| format!("Cannot check engine update while {} is active", c.blocked_by.label()))?;
        let client = reqwest::blocking::Client::builder()
            .https_only(true)
            .timeout(Duration::from_secs(30))
            .build()
            .map_err(|e| format!("Failed to build HTTP client: {e}"))?;
        dukkan_setup::engine_mgr::fetch_verified_engine_meta(&client)
            .map_err(|e| format!("{e:#}"))
    })
    .await
    .map_err(|e| format!("Task join error: {e}"))?
}

#[tauri::command]
fn set_webview_zoom(window: tauri::WebviewWindow, factor: f64) -> Result<(), String> {
    if !factor.is_finite() {
        return Err("Invalid zoom factor".to_owned());
    }
    let clamped = factor.clamp(0.5, 1.0);
    window.set_zoom(clamped).map_err(|e| e.to_string())
}

fn resolve_launch_mode(quick_play: bool, wizard: bool, onboarding_completed: bool) -> &'static str {
    if quick_play {
        "quick-play"
    } else if wizard {
        "wizard"
    } else if onboarding_completed {
        "full"
    } else {
        "wizard"
    }
}

pub fn should_show_prefs_sheet(
    quick_play: bool,
    wizard: bool,
    onboarding_completed: bool,
    prefs_wizard_version: u32,
) -> bool {
    onboarding_completed
        && !wizard
        && !quick_play
        && prefs_wizard_version < dukkan_setup::config::CURRENT_PREFS_WIZARD_VERSION
}

fn main() {
    let raw_args: Vec<String> = std::env::args().skip(1).collect();
    let cli = match dukkan_setup::installer::parse_cli_args(&raw_args) {
        Ok(parsed) => parsed,
        Err(err) => {
            eprintln!("[startup] ignoring invalid CLI args: {err:#}");
            dukkan_setup::installer::CliArgs::default()
        }
    };
    if let Some(pid) = cli.wait_pid {
        let _ = dukkan_setup::installer::wait_for_pid_exit(pid);
    }

    let base_dir = dukkan_setup::installer::default_port_install_dir();
    let migrated_this_boot = run_unified_boot_migrator(&base_dir, &cli);
    let webview_dir = dukkan_setup::config::webview_user_data_dir(&base_dir);
    let unified_state = dukkan_setup::Launcher::new(base_dir.clone());

    let initial_mode = if cli.quick_play || cli.wizard {
        resolve_launch_mode(cli.quick_play, cli.wizard, true).to_owned()
    } else {
        let cfg = dukkan_setup::Config::load(&base_dir)
            .unwrap_or_else(|_| dukkan_setup::Config::initial(&base_dir));
        resolve_launch_mode(false, false, cfg.onboarding_completed).to_owned()
    };
    let initial_from_steam = cli.from_steam;
    let mode_state = dukkan_setup::port_commands::LaunchModeState::new(
        initial_mode.clone(),
        initial_from_steam,
    );
    let setup_mode = initial_mode;
    let setup_base = base_dir.clone();
    let single_instance_base = base_dir.clone();

    tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(move |app, args, _cwd| {
            use tauri::Manager;
            let parsed = match dukkan_setup::installer::parse_cli_args(args.iter().skip(1)) {
                Ok(p) => p,
                Err(err) => {
                    eprintln!("[single-instance] ignoring invalid CLI args: {err:#}");
                    dukkan_setup::installer::CliArgs::default()
                }
            };
            let new_mode = if parsed.quick_play || parsed.wizard {
                resolve_launch_mode(parsed.quick_play, parsed.wizard, true)
            } else {
                let onboarded = dukkan_setup::Config::load(&single_instance_base)
                    .map(|c| c.onboarding_completed)
                    .unwrap_or(false);
                resolve_launch_mode(false, false, onboarded)
            };
            if let Some(ms) = app.try_state::<dukkan_setup::port_commands::LaunchModeState>() {
                *dukkan_setup::port_commands::lock_unpoisoned(&ms.mode) = new_mode.to_owned();
                *dukkan_setup::port_commands::lock_unpoisoned(&ms.from_steam) = parsed.from_steam;
            }
            if let Some(win) = app.get_webview_window("main") {
                let _ = dukkan_setup::port_commands::apply_window_mode_sizing(&win, new_mode);
                let _ = win.emit(
                    "app-mode-switch",
                    serde_json::json!({
                        "mode": new_mode,
                        "fromSteam": parsed.from_steam,
                    }),
                );
                let _ = win.unminimize();
                let _ = win.set_focus();
            }
        }))
        .plugin(tauri_plugin_dialog::init())
        .setup(move |app| {
            cleanup_old_setup_binary();
            if let Ok(loaded_cfg) = dukkan_setup::Config::load(&setup_base) {
                let port_root = dukkan_setup::process::runtime_dir(&loaded_cfg.paths.larp_exe)
                    .unwrap_or_else(|_| setup_base.clone());
                if port_root.exists() {
                    let preset_dir = {
                        use tauri::Manager;
                        app.path()
                            .resource_dir()
                            .ok()
                            .map(|p| p.join("presets").join("standard-mods"))
                            .filter(|p| p.is_dir())
                            .unwrap_or_else(|| port_root.join("presets").join("standard-mods"))
                    };
                    if !dukkan_setup::config::is_legacy_port_dir(&port_root) {
                        let mut legacy_candidates: Vec<PathBuf> = Vec::new();
                        if let Some(gp) = loaded_cfg.paths.game_dir.parent() {
                            legacy_candidates.push(gp.join("DukkanGames Port"));
                        }
                        if let Some(pp) = port_root.parent() {
                            legacy_candidates.push(pp.join("DukkanGames Port"));
                        }
                        if let Ok(raw) = std::fs::read_to_string(setup_base.join("migration-receipt.json"))
                            && let Ok(rec) = serde_json::from_str::<MigrationReceipt>(&raw)
                            && let Some(src) = rec.source_dir.filter(|s| !s.trim().is_empty())
                        {
                            legacy_candidates.push(PathBuf::from(src));
                        }
                        if let Some(legacy_port) = legacy_candidates.into_iter().find(|cand| {
                            cand != &port_root
                                && cand.is_dir()
                                && !dukkan_setup::storage::has_reparse_component(cand)
                        }) {
                            if let Err(err) = dukkan_setup::mods::consolidate_legacy_port_mods_into_engine_with_presets(
                                &legacy_port,
                                &port_root,
                                Some(&preset_dir),
                            ) {
                                eprintln!(
                                    "[startup] legacy port mods consolidation warning: {err}"
                                );
                            }
                        }
                    }
                    let _ = dukkan_setup::mods::migrate_mods_isolation_once(&port_root);
                    let mods_dir = dukkan_setup::mods::authoritative_mods_dir(&port_root);
                    if preset_dir.is_dir() && mods_dir.is_dir() {
                        let all_off = larp_modman::is_all_off(&mods_dir);
                        let _ = dukkan_setup::mods::migrate_legacy_builtin_menus(
                            &mods_dir,
                            &preset_dir,
                            all_off,
                        );
                    }
                    if mods_dir.is_dir() {
                        let _ = dukkan_setup::mods::ensure_mango_menu_pad_default(&mods_dir);
                    }
                }
                let legacy_primary = loaded_cfg.paths.data_dir.join("7952987A").join("settings.ini");
                let legacy_secondary = setup_base.join("data").join("7952987A").join("settings.ini");
                if (loaded_cfg.paths.data_dir.exists() || port_root.exists())
                    && (legacy_primary.is_file() || legacy_secondary.is_file())
                {
                    let hw = dukkan_setup::hardware::detect();
                    let _ = dukkan_setup::lmb_settings::migrate_legacy_settings_ini_once(
                        &port_root,
                        &loaded_cfg.paths.data_dir,
                        &setup_base,
                        &hw,
                    );
                }
            }
            if let Ok(exe) = std::env::current_exe() {
                match dukkan_setup::installer::ensure_game_icon_extracted(&setup_base) {
                    Ok(icon) => {
                        if let Err(err) = dukkan_setup::steam::migrate_legacy_port_shortcuts(&exe, &icon) {
                            eprintln!("[startup] Steam shortcut migration skipped: {err:#}");
                        }
                        let onboarding_done = dukkan_setup::Config::load(&setup_base)
                            .is_ok_and(|c| c.onboarding_completed);
                        let appdata = std::env::var_os("APPDATA").map(PathBuf::from);
                        let should_ensure = should_ensure_gta_shortcut(
                            &setup_base,
                            migrated_this_boot,
                            onboarding_done,
                            appdata.as_deref(),
                        );
                        ensure_gta_shortcut_once_with(&setup_base, should_ensure, || {
                            dukkan_setup::installer::ensure_gta_quickplay_shortcut(&exe, &icon)
                        });
                    }
                    Err(err) => {
                        eprintln!(
                            "[startup] could not extract game-icon.ico (will retry shortcut next launch): {err:#}"
                        );
                    }
                }
            }
            if let Some(cfg) = app.config().app.windows.first() {
                let is_quick_play = setup_mode == "quick-play";
                let (target_w, target_h, min_wh) = if is_quick_play {
                    (780.0_f64, 500.0_f64, None)
                } else {
                    let mon = app.primary_monitor().ok().flatten();
                    let (w, h) = dukkan_setup::port_commands::full_window_standard_size(mon.as_ref());
                    let min_s = dukkan_setup::port_commands::full_window_min_size(mon.as_ref());
                    (w, h, Some(min_s))
                };
                let mut builder = tauri::WebviewWindowBuilder::from_config(app, cfg)?
                    .inner_size(target_w, target_h)
                    .resizable(!is_quick_play)
                    .maximizable(false)
                    .center()
                    .data_directory(webview_dir.clone())
                    .zoom_hotkeys_enabled(false);
                if let Some((min_w, min_h)) = min_wh {
                    builder = builder.min_inner_size(min_w, min_h);
                }
                #[cfg(windows)]
                let builder = builder.additional_browser_args(
                    "--disable-features=msWebOOUI,msPdfOOUI",
                );
                let win = builder.build()?;
                let _ = win.set_zoom(1.0);
            }
            Ok(())
        })
        .manage(DownloaderRuntimeState::default())
        .manage(unified_state)
        .manage(mode_state)
        .invoke_handler(tauri::generate_handler![
            // Unified v3 & Setup commands (23 original + v3 additions)
            get_initial_state,
            list_drives,
            derive_target_layout,
            get_audio_muted,
            set_audio_muted,
            set_webview_zoom,
            check_setup_update,
            install_setup_update,
            read_clipboard_text,
            activate_code,
            fetch_manifest_info,
            run_preflight,
            install_vcpp_runtime,
            install_port,
            check_port_installed,
            start_game_download,
            cancel_game_download,
            verify_or_repair_data,
            verify_existing_folder,
            export_checklist,
            import_offline_package,
            finalize_port_config,
            open_external_url,
            load_custom_wallpaper,
            storage_scan,
            storage_clean,
            preflight_enable_large_pages,
            migration_status,
            engine_ensure_installed,
            engine_check_update,
            // Port & Engine commands (75 non-colliding -> 104 total unified commands)
            dukkan_setup::port_commands::get_launch_mode,
            dukkan_setup::port_commands::set_window_mode,
            dukkan_setup::port_commands::steam_status,
            dukkan_setup::port_commands::steam_set_shortcut,
            dukkan_setup::port_commands::create_gta_quickplay_shortcut,
            dukkan_setup::port_commands::open_folder,
            dukkan_setup::port_commands::complete_onboarding,
            dukkan_setup::port_commands::apply_quick_language,
            dukkan_setup::port_commands::get_engine_log_tail,
            dukkan_setup::port_commands::bootstrap,
            dukkan_setup::port_commands::set_language,
            dukkan_setup::port_commands::hardware_info,
            dukkan_setup::port_commands::recommend_hardware_profile,
            dukkan_setup::port_commands::auto_find_game_dir,
            dukkan_setup::port_commands::check_path,
            dukkan_setup::port_commands::save_config,
            dukkan_setup::port_commands::load_settings,
            dukkan_setup::port_commands::save_settings,
            dukkan_setup::port_commands::load_bindings,
            dukkan_setup::port_commands::save_bindings,
            dukkan_setup::port_commands::reset_bindings,
            dukkan_setup::port_commands::start_process,
            dukkan_setup::port_commands::stop_process,
            dukkan_setup::port_commands::get_process_state,
            dukkan_setup::port_commands::lmb_get_state,
            dukkan_setup::port_commands::lmb_apply_preset,
            dukkan_setup::port_commands::lmb_set_values,
            dukkan_setup::port_commands::lmb_reset_to_recommended,
            dukkan_setup::port_commands::lmb_config_fit,
            dukkan_setup::port_commands::shader_prep_status,
            dukkan_setup::port_commands::runtime_status,
            dukkan_setup::port_commands::install_runtimes,
            dukkan_setup::port_commands::import_runtime,
            dukkan_setup::port_commands::arabic_mod_status,
            dukkan_setup::port_commands::set_arabic_mod,
            dukkan_setup::port_commands::ensure_arabic_mod,
            dukkan_setup::port_commands::arabic_mod_busy,
            dukkan_setup::port_commands::list_profiles,
            dukkan_setup::port_commands::save_profile,
            dukkan_setup::port_commands::apply_profile,
            dukkan_setup::port_commands::rename_profile,
            dukkan_setup::port_commands::delete_profile,
            dukkan_setup::port_commands::undo_last_profile_switch,
            dukkan_setup::port_commands::export_profile,
            dukkan_setup::port_commands::import_profile,
            dukkan_setup::port_commands::is_experimental_unlocked,
            dukkan_setup::port_commands::check_game_update,
            dukkan_setup::port_commands::launch_setup_updater,
            dukkan_setup::port_commands::open_logs,
            dukkan_setup::diagnostics::build_diagnostics,
            dukkan_setup::port_commands::open_link,
            dukkan_setup::port_commands::open_runtime_folder,
            dukkan_setup::port_commands::pc_checks,
            dukkan_setup::port_commands::pc_fix,
            dukkan_setup::port_commands::pc_fix_batch,
            dukkan_setup::port_commands::find_saves,
            dukkan_setup::port_commands::import_saves,
            dukkan_setup::port_commands::activation_status,
            dukkan_setup::port_commands::open_whatsapp_reset,
            dukkan_setup::port_commands::backup_saves,
            dukkan_setup::port_commands::restore_saves,
            dukkan_setup::port_commands::previous_port_rollback_status,
            dukkan_setup::port_commands::rollback_to_previous_port,
            dukkan_setup::port_commands::get_upgrader_prefs_summary,
            dukkan_setup::port_commands::mark_prefs_wizard_seen,
        dukkan_setup::port_commands::legacy_compat_v080_status,
        dukkan_setup::port_commands::download_legacy_compat_v080,
        dukkan_setup::port_commands::launch_legacy_compat_v080,
        dukkan_setup::port_commands::switch_to_classic_port,
            dukkan_setup::mods::mods_list,
            dukkan_setup::mods::mods_set_all_off,
            dukkan_setup::mods::mods_open_folder,
            dukkan_setup::mods::builtin_menus_list,
            dukkan_setup::mods::builtin_menu_set_enabled,
            dukkan_setup::mod_health::mod_catalog_health,
        ])
        .run(tauri::generate_context!())
        .expect("error while running DukkanGames Launcher");
}

#[cfg(test)]
mod tests {
    use super::{
        GTA_SHORTCUT_MARKER, ensure_gta_shortcut_once_with, resolve_launch_mode,
        run_unified_boot_migrator_with_appdata, should_ensure_gta_shortcut,
    };

    #[test]
    fn resolve_launch_mode_respects_flags_and_onboarding() {
        assert_eq!(resolve_launch_mode(false, false, false), "wizard");
        assert_eq!(resolve_launch_mode(false, false, true), "full");
        assert_eq!(resolve_launch_mode(true, false, false), "quick-play");
        assert_eq!(resolve_launch_mode(true, false, true), "quick-play");
        assert_eq!(resolve_launch_mode(false, true, true), "wizard");
        assert_eq!(resolve_launch_mode(false, true, false), "wizard");
    }

    #[test]
    fn should_show_prefs_sheet_handles_all_launch_paths() {
        let cur = dukkan_setup::config::CURRENT_PREFS_WIZARD_VERSION;
        // Fresh install: onboarding wizard handles it, not the upgrader sheet.
        assert!(!super::should_show_prefs_sheet(false, false, false, 0));
        // Upgraded normal open: completed onboarding + stale prefs_wizard_version -> show sheet.
        assert!(super::should_show_prefs_sheet(false, false, true, 0));
        // --quick-play must stay non-blocking.
        assert!(!super::should_show_prefs_sheet(true, false, true, 0));
        // --wizard opens full onboarding instead.
        assert!(!super::should_show_prefs_sheet(false, true, true, 0));
        // Already reviewed user must not be prompted again.
        assert!(!super::should_show_prefs_sheet(false, false, true, cur));
        assert!(!super::should_show_prefs_sheet(false, false, true, cur + 1));
    }

    #[test]
    fn boot_migrator_creates_pre_v3_backup_from_bridge_prefs_port_install_dir() {
        let root = tempfile::tempdir().unwrap();
        let base_dir = root.path().join("unified-base");
        let legacy_dir = root.path().join("legacy-port");
        let appdata = root.path().join("appdata");
        let roaming = appdata.join("com.dukkangames.port");
        std::fs::create_dir_all(&base_dir).unwrap();
        std::fs::create_dir_all(legacy_dir.join("data/7952987A/saves")).unwrap();
        std::fs::create_dir_all(&roaming).unwrap();

        // Untouched classic-backup in base_dir must remain byte-exact.
        std::fs::create_dir_all(base_dir.join("classic-backup")).unwrap();
        std::fs::write(base_dir.join("classic-backup/keep.txt"), b"classic-ok").unwrap();

        std::fs::write(legacy_dir.join("bindings.ini"), b"[keys]\njump = Space\n").unwrap();
        std::fs::write(legacy_dir.join("lmb.toml"), b"[ui]\nperf_overlay = \"mini\"\n").unwrap();
        std::fs::write(legacy_dir.join("data/7952987A/saves/slot1.sav"), b"save-data").unwrap();
        let prefs = serde_json::json!({
            "from_version": "v0.8.0-dukkangames.7",
            "port_install_dir": legacy_dir.to_string_lossy(),
        });
        std::fs::write(
            roaming.join("bridge-prefs.json"),
            serde_json::to_vec(&prefs).unwrap(),
        )
        .unwrap();

        let cli = dukkan_setup::installer::CliArgs {
            consume_bridge_prefs: true,
            ..Default::default()
        };
        let ran = run_unified_boot_migrator_with_appdata(&base_dir, &cli, Some(&appdata));
        assert!(ran);

        let backup_dir = base_dir.join("pre-v3-backup");
        assert!(backup_dir.is_dir(), "pre-v3-backup must be created from bridge-prefs port_install_dir");
        assert_eq!(
            std::fs::read(backup_dir.join("bindings.ini")).unwrap(),
            b"[keys]\njump = Space\n"
        );
        assert_eq!(
            std::fs::read(backup_dir.join("lmb.toml")).unwrap(),
            b"[ui]\nperf_overlay = \"mini\"\n"
        );
        assert_eq!(
            std::fs::read(base_dir.join("classic-backup/keep.txt")).unwrap(),
            b"classic-ok"
        );
        assert!(roaming.join("bridge-prefs.migrated.json").is_file());
        let saved_cfg = dukkan_setup::Config::read_saved(&base_dir).unwrap().unwrap();
        assert_eq!(saved_cfg.paths.data_dir, legacy_dir.join("data"));
        let receipt: serde_json::Value = serde_json::from_slice(
            &std::fs::read(base_dir.join("migration-receipt.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(receipt["itemsMigrated"].as_array().unwrap().iter().filter(|v| v.as_str() == Some("pre-v3-backup")).count(), 1);
    }

    #[test]
    fn should_ensure_gta_shortcut_triggers_on_migration_signals_and_respects_marker() {
        let root = tempfile::tempdir().unwrap();
        let base = root.path().join("base");
        let appdata = root.path().join("appdata");
        std::fs::create_dir_all(&base).unwrap();

        assert!(!should_ensure_gta_shortcut(&base, false, false, Some(&appdata)));
        assert!(should_ensure_gta_shortcut(&base, true, false, Some(&appdata)));
        assert!(should_ensure_gta_shortcut(&base, false, true, Some(&appdata)));

        std::fs::write(base.join("migration-receipt.json"), b"{}").unwrap();
        assert!(should_ensure_gta_shortcut(&base, false, false, Some(&appdata)));
        std::fs::remove_file(base.join("migration-receipt.json")).unwrap();

        std::fs::create_dir_all(base.join("pre-v3-backup")).unwrap();
        assert!(should_ensure_gta_shortcut(&base, false, false, Some(&appdata)));
        std::fs::remove_dir_all(base.join("pre-v3-backup")).unwrap();

        std::fs::write(base.join("bridge-prefs.migrated.json"), b"{}").unwrap();
        assert!(should_ensure_gta_shortcut(&base, false, false, Some(&appdata)));
        std::fs::remove_file(base.join("bridge-prefs.migrated.json")).unwrap();

        let roaming = appdata.join("com.dukkangames.port");
        std::fs::create_dir_all(&roaming).unwrap();
        std::fs::write(roaming.join("bridge-prefs.migrated.json"), b"{}").unwrap();
        assert!(should_ensure_gta_shortcut(&base, false, false, Some(&appdata)));

        std::fs::write(base.join(GTA_SHORTCUT_MARKER), b"1\n").unwrap();
        assert!(!should_ensure_gta_shortcut(&base, true, true, Some(&appdata)));
    }

    #[test]
    fn gta_shortcut_marker_written_only_after_confirmed_success_and_skips_when_present() {
        let root = tempfile::tempdir().unwrap();
        let base = root.path().join("base");
        std::fs::create_dir_all(&base).unwrap();
        let marker = base.join(GTA_SHORTCUT_MARKER);

        // Error does not write marker (will retry next launch).
        assert!(!ensure_gta_shortcut_once_with(&base, true, || {
            Err(anyhow::anyhow!("transient failure"))
        }));
        assert!(!marker.exists());

        // Empty Ok does not write marker (Desktop shortcut not confirmed).
        assert!(!ensure_gta_shortcut_once_with(&base, true, || Ok(Vec::new())));
        assert!(!marker.exists());

        // Confirmed Ok writes marker.
        assert!(ensure_gta_shortcut_once_with(&base, true, || {
            Ok(vec![r"C:\Users\Test\Desktop\Grand Theft Auto VI.lnk".to_owned()])
        }));
        assert!(marker.is_file());

        // Present marker skips invocation so manual user deletion is respected.
        let mut called = false;
        assert!(!ensure_gta_shortcut_once_with(&base, true, || {
            called = true;
            Ok(vec!["unexpected".to_owned()])
        }));
        assert!(!called);
    }

    #[test]
    fn boot_migrator_inherits_legacy_cfg_custom_data_and_cache_dirs_without_bridge_prefs() {
        let root = tempfile::tempdir().unwrap();
        let base_dir = root.path().join("v3-base");
        let legacy_dir = root.path().join("legacy-v070");
        let custom_data = root.path().join("custom-saves");
        let custom_cache = root.path().join("custom-cache").join("cache-v08");
        let appdata = root.path().join("appdata");
        std::fs::create_dir_all(&base_dir).unwrap();
        std::fs::create_dir_all(legacy_dir.join("data")).unwrap();
        std::fs::create_dir_all(custom_data.join("7952987A/saves")).unwrap();
        std::fs::create_dir_all(&custom_cache).unwrap();
        std::fs::create_dir_all(&appdata).unwrap();
        std::fs::write(custom_data.join("7952987A/saves/slot1.sav"), b"custom-save").unwrap();
        std::fs::write(legacy_dir.join("DukkanGamesPort.exe"), b"legacy-bin").unwrap();

        let mut legacy_cfg = dukkan_setup::Config::initial(&legacy_dir);
        legacy_cfg.paths.data_dir = custom_data.clone();
        legacy_cfg.paths.cache_dir = custom_cache.clone();
        legacy_cfg.save(&legacy_dir).unwrap();

        let cli = dukkan_setup::installer::CliArgs {
            migrate_from: Some(legacy_dir.clone()),
            ..Default::default()
        };
        assert!(run_unified_boot_migrator_with_appdata(&base_dir, &cli, Some(&appdata)));
        let saved_cfg = dukkan_setup::Config::read_saved(&base_dir).unwrap().unwrap();
        assert_eq!(saved_cfg.paths.data_dir, custom_data);
        assert_eq!(saved_cfg.paths.cache_dir, custom_cache);
    }
}
