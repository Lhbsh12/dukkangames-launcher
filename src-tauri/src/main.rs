#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::{path::PathBuf, sync::atomic::Ordering, time::Duration};

use dukkan_setup::{
    DownloaderRuntimeState, ExistingFolderResult, InitialWizardState, ManifestPreview,
    activation::{
        ActivationReceipt, ActivationResult, DEFAULT_API_BASE, activate_code_with_api,
        default_activation_cache_path, default_port_receipt_path,
        load_verified_cdn_receipt_with_fallbacks, sync_receipt_to_port_cache,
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
        BridgeUpgradePreflight, DEFAULT_PORT_REPO, DEFAULT_SETUP_REPO, PORT_RELEASE_PUBLIC_KEY,
        PortInstallOptions, PortInstallResult, SETUP_LATEST_DOWNLOAD_URL, SETUP_VERSION,
        SetupSelfUpdateInfo, check_min_client_version,
        check_setup_update as check_setup_update_inner, cleanup_old_setup_binary,
        default_port_config_path, default_port_install_dir, detect_installed_port,
        discover_existing_port_dir,
        inspect_port_bridge_upgrade as inspect_port_bridge_upgrade_inner,
        install_setup_update as install_setup_update_inner, install_verified_port_with_options,
        load_saved_port_config_primary, prepare_port_launch_config, save_port_config,
        save_port_config_full, validate_installed_port_minimum,
    },
    preflight::{
        CheckItem, DriveInfo, OsSystemProvider, PreflightReport, RebarStatus, VcppInstallResult,
        collect_os_gpu_summary, derive_gta6_layout, detect_rebar_status,
        download_and_install_vcpp, list_fixed_drives, open_windows_developer_settings,
        run_enable_dev_mode_elevated, run_preflight_checks,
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
    let mut extra_receipts = Vec::new();
    if let Some(port_dir) = discover_existing_port_dir(None) {
        extra_receipts.push(port_dir.join("activation-receipt.json"));
    }
    collect_fingerprint().ok().and_then(|fp| {
        load_verified_cdn_receipt_with_fallbacks(
            &default_activation_cache_path(),
            &default_port_receipt_path(),
            &extra_receipts,
            &fp.machine_hash,
            DEFAULT_PORT_REPO,
        )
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
    let has_existing_game_files = std::path::Path::new(&game_dir)
        .join("game_scarlett_master.exe")
        .is_file();
    serde_json::json!({
        "gtaRoot": gta_root,
        "gameDir": game_dir,
        "portDir": port_dir,
        "hasExistingGameFiles": has_existing_game_files,
    })
}

#[tauri::command]
fn inspect_port_bridge_upgrade(
    port_dir: String,
    target_version_hint: Option<String>,
) -> Result<BridgeUpgradePreflight, String> {
    let trimmed = require_non_empty_trimmed(&port_dir, "DukkanGames Port install folder")?;
    Ok(inspect_port_bridge_upgrade_inner(
        std::path::Path::new(&trimmed),
        target_version_hint.as_deref(),
    ))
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
) -> Result<(), String> {
    let info = check_setup_update_inner(
        &state.client,
        "https://api.github.com",
        DEFAULT_SETUP_REPO,
        SETUP_VERSION,
        PORT_RELEASE_PUBLIC_KEY,
    )
    .await
    .map_err(|e| e.to_string())?;
    if !info.update_available {
        return Ok(());
    }
    let updated_exe = install_setup_update_inner(&state.client, &info)
        .await
        .map_err(|e| e.to_string())?;
    std::process::Command::new(&updated_exe)
        .spawn()
        .map_err(|e| format!("Failed launching updated setup: {e}"))?;
    app.exit(0);
    Ok(())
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
                    detail_en: "A newer DukkanGamesLauncher.exe is required for this release. Click below to download it, then open the new file.".to_owned(),
                    detail_ar: "يتطلب هذا الإصدار نسخة أحدث من DukkanGamesLauncher.exe. اضغط بالأسفل لتحميلها ثم افتح الملف الجديد.".to_owned(),
                    action_url: Some(SETUP_LATEST_DOWNLOAD_URL.to_owned()),
                    action_label_en: Some("Download Latest DukkanGamesLauncher.exe ↗".to_owned()),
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
                // Before Step 3 activation, probe the public manifest endpoint so Step 2 doesn't hit 401 on protected /data/* files.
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
fn check_rebar_status() -> RebarStatus {
    detect_rebar_status()
}

#[tauri::command]
async fn auto_enable_rebar() -> Result<RebarStatus, String> {
    tokio::task::spawn_blocking(|| {
        let initial = detect_rebar_status();
        if !initial.eligible && initial.needs_dev_mode && !initial.dev_mode_enabled {
            let _ = run_enable_dev_mode_elevated();
        }
        detect_rebar_status()
    })
    .await
    .map_err(|e| format!("ReBAR helper failed: {e}"))
}

#[tauri::command]
fn open_dev_settings() -> Result<(), String> {
    open_windows_developer_settings().map_err(|e| e.to_string())
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
async fn install_port(
    app: AppHandle,
    state: State<'_, DownloaderRuntimeState>,
    repo: Option<String>,
    min_port_version: Option<String>,
    install_dir: String,
    language: String,
    game_path: Option<String>,
    create_shortcuts: bool,
    prefer_v1: Option<bool>,
) -> Result<PortInstallResult, String> {
    let repo_name = repo
        .filter(|s| !s.trim().is_empty())
        .map(|r| {
            if r.eq_ignore_ascii_case("Lhbsh12/dukkan-port") {
                DEFAULT_PORT_REPO.to_owned()
            } else {
                r
            }
        })
        .unwrap_or_else(|| DEFAULT_PORT_REPO.to_owned());
    let install_trimmed = require_non_empty_trimmed(&install_dir, "DukkanGames Port install folder")?;
    let install_path = PathBuf::from(&install_trimmed);
    let cfg_path = default_port_config_path();
    let app_clone = app.clone();
    let want_v1 = prefer_v1.unwrap_or_else(|| detect_rebar_status().eligible);
    let installed = install_verified_port_with_options(
        &state.client,
        "https://api.github.com",
        &repo_name,
        &install_path,
        &cfg_path,
        &language,
        game_path.as_deref(),
        PORT_RELEASE_PUBLIC_KEY,
        create_shortcuts,
        PortInstallOptions {
            prefer_v1: Some(want_v1),
            enforce_rebar_for_v1_upgrade: true,
            rebar_override: None,
            min_port_version: min_port_version.clone(),
        },
        move |evt| {
            let _ = app_clone.emit("port-install-progress", evt);
        },
    )
    .await
    .map_err(|e| e.to_string())?;
    let installed_is_v1 = !installed
        .version
        .trim_start_matches(['v', 'V'])
        .starts_with("0.");
    validate_installed_port_minimum(&installed.version, min_port_version.as_deref(), installed_is_v1)
        .map_err(|e| e.to_string())?;
    if let Some(receipt) = load_current_machine_receipt() {
        let _ = sync_receipt_to_port_cache(&receipt);
    }
    Ok(installed)
}

#[tauri::command]
async fn start_game_download(
    app: AppHandle,
    state: State<'_, DownloaderRuntimeState>,
    manifest_url: String,
    target_dir: String,
    mode: String,
) -> Result<DownloadOutcome, String> {
    let target_trimmed = require_non_empty_trimmed(&target_dir, "Game target folder")?;
    state.cancel_flag.store(false, Ordering::SeqCst);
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
fn cancel_game_download(state: State<'_, DownloaderRuntimeState>) {
    state.cancel_flag.store(true, Ordering::SeqCst);
}

#[tauri::command]
async fn verify_or_repair_data(
    app: AppHandle,
    state: State<'_, DownloaderRuntimeState>,
    manifest_url: String,
    target_dir: String,
    refetch_missing: bool,
) -> Result<VerifyRepairReport, String> {
    let target_trimmed = require_non_empty_trimmed(&target_dir, "Game target folder")?;
    state.cancel_flag.store(false, Ordering::SeqCst);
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
    target_dir: String,
    manifest_url: Option<String>,
) -> Result<ExistingFolderResult, String> {
    let trimmed = require_non_empty_trimmed(&target_dir, "Game target folder")?;
    state.cancel_flag.store(false, Ordering::SeqCst);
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
    bundle_dir: String,
    target_dir: String,
) -> Result<VerifyRepairReport, String> {
    let b_trimmed = require_non_empty_trimmed(&bundle_dir, "Offline bundle folder")?;
    let t_trimmed = require_non_empty_trimmed(&target_dir, "Game target folder")?;
    state.cancel_flag.store(false, Ordering::SeqCst);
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
    preserve_existing_config: Option<bool>,
) -> Result<(), String> {
    let gpath = if game_path.trim().is_empty() {
        None
    } else {
        Some(game_path.trim())
    };
    if let Some(receipt) = load_current_machine_receipt() {
        let _ = sync_receipt_to_port_cache(&receipt);
    }

    if launch_now {
        let dir = port_dir
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(default_port_install_dir);
        let candidate = prepare_port_launch_config(
            &default_port_config_path(),
            &dir,
            &language,
            gpath,
            preserve_existing_config.unwrap_or(false),
        )
        .map_err(|e| e.to_string())?;
        std::process::Command::new(&candidate)
            .current_dir(&dir)
            .spawn()
            .map_err(|e| format!("Failed launching {}: {e}", candidate.display()))?;
    } else {
        save_port_config(&default_port_config_path(), Some(&language), gpath)
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

#[tauri::command]
fn open_external_url(url: String) -> Result<(), String> {
    let parsed = reqwest::Url::parse(url.trim()).map_err(|_| "Invalid URL".to_owned())?;
    if parsed.scheme() != "https" {
        return Err("Only HTTPS external URLs are permitted".to_owned());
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
    ) || host.ends_with(".dukkangames.com")
        || host.ends_with(".github.com")
        || host.ends_with(".nvidia.com")
        || host.ends_with(".microsoft.com");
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
fn set_webview_zoom(window: tauri::WebviewWindow, factor: f64) -> Result<(), String> {
    if !factor.is_finite() {
        return Err("Invalid zoom factor".to_owned());
    }
    let clamped = factor.clamp(0.5, 1.0);
    window.set_zoom(clamped).map_err(|e| e.to_string())
}

fn main() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .setup(|app| {
            cleanup_old_setup_binary();
            if let Some(cfg) = app.config().app.windows.first() {
                let (mut target_w, mut target_h) = (960.0_f64, 600.0_f64);
                if let Ok(Some(mon)) = app.primary_monitor() {
                    let scale = mon.scale_factor().max(1.0);
                    let logical_w = mon.size().width as f64 / scale;
                    let logical_h = mon.size().height as f64 / scale;
                    target_w = target_w.min((logical_w - 32.0).max(640.0));
                    target_h = target_h.min((logical_h - 48.0).max(420.0));
                }
                let builder = tauri::WebviewWindowBuilder::from_config(app, cfg)?
                    .inner_size(target_w, target_h)
                    .center()
                    .zoom_hotkeys_enabled(false);
                #[cfg(windows)]
                let builder = builder.additional_browser_args(
                    "--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection --autoplay-policy=no-user-gesture-required",
                );
                let win = builder.build()?;
                let _ = win.set_zoom(1.0);
            }
            Ok(())
        })
        .manage(DownloaderRuntimeState::default())
        .invoke_handler(tauri::generate_handler![
            get_initial_state,
            list_drives,
            derive_target_layout,
            inspect_port_bridge_upgrade,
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
            check_rebar_status,
            auto_enable_rebar,
            open_dev_settings,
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
        ])
        .run(tauri::generate_context!())
        .expect("error while running Dukkan Games Setup");
}
