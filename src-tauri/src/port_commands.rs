//! Port & Engine commands merged into unified DukkanGames Launcher v3.0.0.
//! Colliding commands (activate_code, get_audio_muted, set_audio_muted) live in main.rs.
use crate::{
    Launcher, Reply, arabic_mod, bindings, config, dukkan_config,
    hardware, installer, lmb_settings, mods, ops_lock, pcsetup, process, profiles,
    receipt_gate, reply, runtimes, settings, shader_prep, steam, updater,
};

use std::{
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use anyhow::{Context, Result, ensure};
use crate::config::{Config, LaunchOptions, validate_path};
use serde::Serialize;
use crate::settings::Values;
use tauri::{AppHandle, Emitter, State, async_runtime};



pub fn lock_unpoisoned<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Bootstrap {
    app_version: String,
    updates_enabled: bool,
    language: Option<String>,
    audio_muted: bool,
    config: Config,
    config_path: PathBuf,
    default_launch: LaunchOptions,
    definitions: Vec<settings::Definition>,
    notice: Option<String>,
    saves_recovered: usize,
}

#[tauri::command]
pub fn bootstrap(state: State<'_, Launcher>) -> Bootstrap {
    let dukkan_cfg = dukkan_config::load_default();
    let saved_language = dukkan_config::saved_language_default();
    let (mut config, notice) = match Config::load(&state.base) {
        Ok(config) => (config, None),
        Err(error) => (Config::initial(&state.base), Some(format!("{error:#}"))),
    };
    let beside_game = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().and_then(Path::parent).map(|p| p.join("Game Files")));
    let current_valid = !config.paths.game_dir.as_os_str().is_empty()
        && config.paths.game_dir.join(config::GAME_EXE).is_file();
    if config.paths.game_dir.as_os_str().is_empty() || !current_valid {
        let dukkan_game_dir = PathBuf::from(dukkan_cfg.game_path.trim());
        let fallback_game_dir = if !dukkan_game_dir.as_os_str().is_empty()
            && dukkan_game_dir.join(config::GAME_EXE).is_file()
        {
            Some(dukkan_game_dir)
        } else {
            beside_game
                .filter(|d| d.join(config::GAME_EXE).is_file())
                .or_else(|| {
                    if cfg!(test) {
                        None
                    } else {
                        pcsetup::auto_find_game_dir(Some(&state.base))
                    }
                })
        };
        if let Some(found_game_dir) = fallback_game_dir {
            config.paths.game_dir = found_game_dir.clone();
            if !cfg!(test) {
                let _ = dukkan_config::sync_game_path_default(&found_game_dir);
            }
            let game_data = found_game_dir.join("data");
            let current_has_saves = pcsetup::has_saved_game_data(&config.paths.data_dir);
            let game_has_saves = pcsetup::has_saved_game_data(&game_data);
            if !current_has_saves
                && game_has_saves
                && (config.paths.data_dir.as_os_str().is_empty()
                    || config.paths.data_dir == state.base.join("data"))
                && game_data.is_dir()
            {
                config.paths.data_dir = game_data;
            }
            let game_bindings = found_game_dir.join("bindings.ini");
            if config.paths.bindings.as_os_str().is_empty() && game_bindings.is_file() {
                config.paths.bindings = game_bindings;
            }
            if !cfg!(test) && !config.paths.data_dir.as_os_str().is_empty() {
                if let Err(err) = config.save(&state.base) {
                    eprintln!("bootstrap: failed to save config: {err}");
                }
            }
        }
    }
    let mut config_dirty = false;
    if config.paths.data_dir.as_os_str().is_empty() {
        config.paths.data_dir = state.base.join("data");
        config_dirty = true;
    }
    if config.paths.cache_dir.as_os_str().is_empty() {
        config.paths.cache_dir = state.base.join("cache-v08");
        config_dirty = true;
    }
    if config.paths.larp_exe.as_os_str().is_empty() || !config.paths.larp_exe.is_file() {
        let exe_parent = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(Path::to_owned));
        let sibling_port = config
            .paths
            .game_dir
            .parent()
            .map(|p| p.join("DukkanGames Port"));
        let mut search_roots: Vec<&Path> = vec![state.base.as_path()];
        if let Some(ref p) = exe_parent {
            search_roots.push(p.as_path());
        }
        if let Some(ref s) = sibling_port {
            search_roots.push(s.as_path());
        }
        if let Some(found_engine) = crate::engine_mgr::find_installed_engine(&search_roots) {
            config.paths.larp_exe = found_engine;
            config_dirty = true;
        }
    }
    if config_dirty && !cfg!(test) {
        if let Err(err) = config.save(&state.base) {
            eprintln!("bootstrap: failed to save auto-populated paths: {err}");
        }
    }
    let saves_recovered = if !config.paths.data_dir.as_os_str().is_empty() {
        let mut recovery_sources = vec![state.base.join("data"), state.base.clone()];
        if !config.paths.game_dir.as_os_str().is_empty() {
            recovery_sources.push(config.paths.game_dir.join("data"));
        }
        let restored = pcsetup::auto_recover_saves_from_vault(&config.paths.data_dir, &recovery_sources)
            .unwrap_or(0);
        let _ = pcsetup::sync_saves_to_vault(&config.paths.data_dir);
        restored
    } else {
        0
    };
    Bootstrap {
        app_version: updater::CURRENT_VERSION.to_owned(),
        updates_enabled: !updater::REPO.is_empty(),
        language: saved_language,
        audio_muted: dukkan_cfg.audio_muted,
        config,
        config_path: state.base.join("launcher-config.json"),
        default_launch: LaunchOptions::default(),
        definitions: settings::definitions(),
        notice,
        saves_recovered,
    }
}

#[tauri::command]
pub fn set_language(state: State<'_, Launcher>, language: String) -> Reply<String> {
    let _lock = lock_unpoisoned(&state.settings_io);
    reply(dukkan_config::update_language_default(&language))
}





#[tauri::command]
pub async fn hardware_info() -> Reply<hardware::Hardware> {
    async_runtime::spawn_blocking(hardware::detect)
        .await
        .map_err(|error| error.to_string())
}

#[tauri::command]
pub fn recommend_hardware_profile(
    gpu: Option<String>,
    vram_bytes: Option<u64>,
    logical_cores: Option<usize>,
    cpu: Option<String>,
    mode: Option<String>,
) -> pcsetup::HardwareProfile {
    let vram_gb = vram_bytes.unwrap_or(0) as f64 / (1u64 << 30) as f64;
    let cores = logical_cores.unwrap_or_else(|| std::thread::available_parallelism().map_or(1, usize::from));
    pcsetup::recommend_hardware_profile(
        gpu.as_deref().unwrap_or(""),
        vram_gb,
        cores,
        cpu.as_deref().unwrap_or(""),
        mode.as_deref().unwrap_or("dukkan-enhanced"),
    )
}

#[tauri::command]
pub fn auto_find_game_dir(state: State<'_, Launcher>) -> Option<PathBuf> {
    pcsetup::auto_find_game_dir(Some(&state.base))
}

#[tauri::command]
pub fn check_path(key: String, path: PathBuf) -> Reply<()> {
    let result = validate_path(&key, &path);
    if result.is_ok() && key == "gameDir" && !cfg!(test) {
        let _ = dukkan_config::sync_game_path_default(&path);
    }
    reply(result)
}

#[tauri::command]
pub fn save_config(state: State<'_, Launcher>, config: Config) -> Reply<()> {
    let _lock = lock_unpoisoned(&state.settings_io);
    reply((|| {
        config.save(&state.base)?;
        let _ = dukkan_config::sync_game_path_default(&config.paths.game_dir);
        Ok(())
    })())
}

#[tauri::command]
pub fn load_settings(state: State<'_, Launcher>, data_dir: PathBuf) -> Reply<Values> {
    let _lock = lock_unpoisoned(&state.settings_io);
    reply(config::data_dir(&data_dir).and_then(|dir| settings::load(&dir)))
}

#[tauri::command]
pub fn save_settings(state: State<'_, Launcher>, data_dir: PathBuf, changes: Values) -> Reply<Values> {
    let _lock = lock_unpoisoned(&state.settings_io);
    reply(config::data_dir(&data_dir).and_then(|dir| settings::save(&dir, &changes)))
}

fn resolve_bindings_data_dir(base: &Path) -> PathBuf {
    Config::load(base)
        .ok()
        .map(|c| c.paths.data_dir)
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| base.join("data"))
}

#[tauri::command]
pub fn load_bindings(
    state: State<'_, Launcher>,
    bindings_path: PathBuf,
    game_dir: PathBuf,
) -> Reply<bindings::BindingsPayload> {
    let _lock = lock_unpoisoned(&state.settings_io);
    let data_dir = resolve_bindings_data_dir(&state.base);
    let target = bindings::resolve_path_with_data(&bindings_path, &game_dir, &data_dir, &state.base);
    reply(bindings::load(&target))
}

#[tauri::command]
pub fn save_bindings(
    state: State<'_, Launcher>,
    bindings_path: PathBuf,
    game_dir: PathBuf,
    bindings: bindings::Bindings,
) -> Reply<bindings::BindingsPayload> {
    let _lock = lock_unpoisoned(&state.settings_io);
    let data_dir = resolve_bindings_data_dir(&state.base);
    let target = bindings::resolve_path_with_data(&bindings_path, &game_dir, &data_dir, &state.base);
    reply(bindings::save(&target, bindings))
}

#[tauri::command]
pub fn reset_bindings(
    state: State<'_, Launcher>,
    bindings_path: PathBuf,
    game_dir: PathBuf,
) -> Reply<bindings::BindingsPayload> {
    let _lock = lock_unpoisoned(&state.settings_io);
    let data_dir = resolve_bindings_data_dir(&state.base);
    let target = bindings::resolve_path_with_data(&bindings_path, &game_dir, &data_dir, &state.base);
    reply(bindings::reset(&target))
}

#[tauri::command]
pub async fn shader_prep_status(
    state: State<'_, Launcher>,
    config: Config,
) -> Reply<shader_prep::ShaderPrepStatus> {
    let base = state.base.clone();
    let root = runtime_root(&state, &config);
    async_runtime::spawn_blocking(move || shader_prep::check(&base, &config, &root))
        .await
        .map_err(|error| error.to_string())
}

#[tauri::command]
pub fn start_process(
    app: AppHandle,
    state: State<'_, Launcher>,
    config: Config,
    kind: process::Kind,
    changes: Values,
) -> Reply<()> {
    let _operation = state
        .operations
        .try_lock()
        .map_err(|_| "LAUNCHER_BUSY: Another installation or update is in progress".to_owned())?;
    let _settings = lock_unpoisoned(&state.settings_io);
    reply((|| {
        if kind == process::Kind::Play {
            let act = receipt_gate::verify_local_receipt(Some(&state.base));
            ensure!(
                act.valid,
                if act.reason == "pc_mismatch" {
                    "ACTIVATION_PC_MISMATCH"
                } else {
                    "ACTIVATION_REQUIRED"
                }
            );
            let root = process::runtime_dir(&config.paths.larp_exe)?;
            let shader_status = shader_prep::check(&state.base, &config, &root);
            ensure!(shader_status.verified, "SHADER_PREP_REQUIRED");
        } else if kind == process::Kind::Shaders {
            let root = process::runtime_dir(&config.paths.larp_exe)?;
            let shader_status = shader_prep::check(&state.base, &config, &root);
            if !shader_status.verified && !shader_status.space_ok {
                anyhow::bail!(
                    "SHADER_DISK_SPACE_LOW|{}|{}|{}|{}",
                    shader_status.space_drive.unwrap_or_default(),
                    shader_status.space_free_bytes.unwrap_or(0),
                    shader_status.space_required_bytes.unwrap_or(0),
                    shader_status.space_shortage_bytes.unwrap_or(0),
                );
            }
        }
        let op_kind = match kind {
            process::Kind::Play => ops_lock::OpKind::Play,
            process::Kind::Shaders | process::Kind::Profile => ops_lock::OpKind::ShaderPrep,
        };
        let op_guard = ops_lock::try_acquire_owned(&state.op_lock, op_kind)
            .map_err(|conflict| anyhow::anyhow!("LAUNCHER_BUSY: {conflict}"))?;
        state.runner.start_guarded(
            app,
            &state.base,
            config,
            kind,
            changes,
            Arc::clone(&state.settings_io),
            Some(op_guard),
        )
    })())
}

#[tauri::command]
pub fn stop_process(app: AppHandle, state: State<'_, Launcher>) -> Reply<()> {
    reply(state.runner.stop(&app))
}

#[tauri::command]
pub fn get_process_state(
    app: AppHandle,
    state: State<'_, Launcher>,
) -> process::ProcessStateDto {
    let was_running = state.runner.is_running();
    let probe = state.runner.probe_state();
    if was_running && !probe.active {
        let _ = app.emit(
            "process-status",
            serde_json::json!({
                "active": false,
                "code": "exited",
                "message": "Game process is no longer running",
                "failed": false,
            }),
        );
    }
    probe
}

#[tauri::command]
pub fn lmb_get_state(state: State<'_, Launcher>) -> Reply<lmb_settings::LmbStateDto> {
    let cfg = Config::load(&state.base).unwrap_or_else(|_| Config::initial(&state.base));
    let root = runtime_root(&state, &cfg);
    let hw = hardware::detect();
    let running = state.runner.is_running();
    reply(lmb_settings::get_state(&root, &hw, running))
}

#[tauri::command]
pub fn lmb_apply_preset(
    state: State<'_, Launcher>,
    preset_id: String,
) -> Reply<lmb_settings::LmbStateDto> {
    let _lock = lock_unpoisoned(&state.settings_io);
    let cfg = Config::load(&state.base).unwrap_or_else(|_| Config::initial(&state.base));
    let root = runtime_root(&state, &cfg);
    let hw = hardware::detect();
    let running = state.runner.is_running();
    reply(lmb_settings::apply_preset(&root, &preset_id, &hw, running))
}

#[tauri::command]
pub fn lmb_set_values(
    state: State<'_, Launcher>,
    patches: Vec<lmb_settings::LmbValuePatch>,
) -> Reply<lmb_settings::LmbStateDto> {
    let _lock = lock_unpoisoned(&state.settings_io);
    let cfg = Config::load(&state.base).unwrap_or_else(|_| Config::initial(&state.base));
    let root = runtime_root(&state, &cfg);
    let hw = hardware::detect();
    let running = state.runner.is_running();
    reply(lmb_settings::set_values(&root, &patches, &hw, running))
}

#[tauri::command]
pub fn lmb_reset_to_recommended(state: State<'_, Launcher>) -> Reply<lmb_settings::LmbStateDto> {
    let _lock = lock_unpoisoned(&state.settings_io);
    let cfg = Config::load(&state.base).unwrap_or_else(|_| Config::initial(&state.base));
    let root = runtime_root(&state, &cfg);
    let hw = hardware::detect();
    let running = state.runner.is_running();
    reply(lmb_settings::reset_to_recommended(&root, &hw, running))
}

#[tauri::command]
pub async fn runtime_status(state: State<'_, Launcher>, larp_exe: PathBuf) -> Reply<Vec<runtimes::Status>> {
    let base = state.base.clone();
    async_runtime::spawn_blocking(move || {
        let root = if larp_exe.as_os_str().is_empty() {
            Some(base)
        } else {
            process::runtime_dir(&larp_exe).ok()
        };
        runtimes::list(root.as_deref())
    })
    .await
    .map_err(|error| error.to_string())
}

fn runtime_operation(
    state: &Launcher,
    exe: &Path,
    action: impl FnOnce(&Path) -> Result<()>,
) -> Result<Vec<runtimes::Status>> {
    let _operation = state
        .operations
        .try_lock()
        .map_err(|_| anyhow::anyhow!("Another installation or update is in progress"))?;
    ensure!(
        !state.runner.busy(),
        "Stop the current DukkanGames Port operation before installing runtimes"
    );
    let root = if exe.as_os_str().is_empty() {
        state.base.clone()
    } else {
        process::runtime_dir(exe)?
    };
    action(&root)?;
    Ok(runtimes::list(Some(&root)))
}

#[tauri::command]
pub async fn install_runtimes(
    app: AppHandle,
    state: State<'_, Launcher>,
    larp_exe: PathBuf,
    id: Option<String>,
) -> Reply<Vec<runtimes::Status>> {
    let state = state.inner().clone();
    state.cancel_flag.store(false, std::sync::atomic::Ordering::SeqCst);
    async_runtime::spawn_blocking(move || {
        reply(runtime_operation(&state, &larp_exe, |root| {
            runtimes::install_cancellable(&app, root, id.as_deref(), Some(&state.cancel_flag))
        }))
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub async fn arabic_mod_status(
    state: State<'_, Launcher>,
    larp_exe: PathBuf,
    _fallback_font: Option<String>,
) -> Reply<arabic_mod::ArabicModStatus> {
    let base = state.base.clone();
    async_runtime::spawn_blocking(move || {
        let port_root = if larp_exe.as_os_str().is_empty() {
            base
        } else {
            process::runtime_dir(&larp_exe).unwrap_or(base)
        };
        let _ = mods::migrate_mods_isolation_once(&port_root);
        let arabic_dir = mods::arabic_dir(&port_root);
        Ok(arabic_mod::status_in_arabic_dir(&arabic_dir))
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub async fn set_arabic_mod(
    app: AppHandle,
    state: State<'_, Launcher>,
    larp_exe: PathBuf,
    mode: String,
    font: Option<String>,
    download_if_missing: Option<bool>,
    preinstall_pack: Option<bool>,
) -> Reply<arabic_mod::ArabicModStatus> {
    let state = state.inner().clone();
    async_runtime::spawn_blocking(move || {
        reply((|| {
            let _operation = state
                .operations
                .try_lock()
                .map_err(|_| anyhow::anyhow!("Another installation or mod setup is in progress"))?;
            ensure!(
                !state.runner.busy(),
                "Stop GTA VI before changing the Arabic localization mod"
            );
            let port_root = if larp_exe.as_os_str().is_empty() {
                state.base.clone()
            } else {
                process::runtime_dir(&larp_exe)?
            };
            let _ = mods::migrate_mods_isolation_once(&port_root);
            let arabic_dir = mods::arabic_dir(&port_root);
            let target_mode = arabic_mod::normalize_mode(&mode);
            let target_font = arabic_mod::normalize_font(
                font.as_deref().unwrap_or(arabic_mod::DEFAULT_FONT),
            );
            let status = if target_mode != arabic_mod::MODE_OFF && download_if_missing.unwrap_or(true)
            {
                arabic_mod::ensure_in_arabic_dir(
                    &app,
                    &arabic_dir,
                    &target_mode,
                    &target_font,
                    false,
                )?
            } else if target_mode == arabic_mod::MODE_OFF && preinstall_pack.unwrap_or(false) {
                arabic_mod::ensure_pack_installed_in_arabic_dir(&app, &arabic_dir, false)?;
                arabic_mod::apply_mode_in_arabic_dir(&arabic_dir, &target_mode, &target_font)?
            } else {
                arabic_mod::apply_mode_in_arabic_dir(&arabic_dir, &target_mode, &target_font)?
            };
            let vault_dir = mods::authoritative_mods_dir(&port_root);
            if vault_dir != arabic_dir && vault_dir.is_dir() {
                let _ = arabic_mod::sync_mod_locales_for_mode_name(&vault_dir, &status.active_mode);
            }
            let _lock = lock_unpoisoned(&state.settings_io);
            let mut cfg = Config::load(&state.base).unwrap_or_else(|_| Config::initial(&state.base));
            cfg.arabic_mode = status.active_mode.clone();
            cfg.arabic_font = status.active_font.clone();
            cfg.save(&state.base)
                .context("save config after arabic mode update")?;
            Ok(status)
        })())
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub async fn import_runtime(
    app: AppHandle,
    state: State<'_, Launcher>,
    larp_exe: PathBuf,
    id: String,
    files: Vec<PathBuf>,
) -> Reply<Vec<runtimes::Status>> {
    let state = state.inner().clone();
    async_runtime::spawn_blocking(move || {
        reply(runtime_operation(&state, &larp_exe, |root| {
            runtimes::import(&app, root, &id, &files)
        }))
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub async fn check_update(state: State<'_, Launcher>) -> Reply<updater::UpdateInfo> {
    let base = state.base.clone();
    async_runtime::spawn_blocking(move || reply(updater::check_for_base(&base)))
        .await
        .map_err(|error| error.to_string())?
}

#[tauri::command]
pub fn check_update_space(state: State<'_, Launcher>, asset_size: Option<u64>) -> pcsetup::SpacePreflight {
    updater::check_space_for_update(&state.base, asset_size, true)
}

#[tauri::command]
pub async fn install_update(
    app: AppHandle,
    state: State<'_, Launcher>,
    larp_exe: PathBuf,
) -> Reply<updater::UpdateInfo> {
    let state = state.inner().clone();
    async_runtime::spawn_blocking(move || {
        reply((|| {
            let _operation = state
                .operations
                .try_lock()
                .map_err(|_| anyhow::anyhow!("Another installation or update is already in progress"))?;
            ensure!(
                !state.runner.busy(),
                "Stop GTA VI before installing an update so your saves finish cleanly."
            );
            let mut extra_data_dirs = vec![state.base.join("data")];
            if let Ok(Some(saved)) = Config::read_saved(&state.base) {
                if !saved.paths.data_dir.as_os_str().is_empty() {
                    extra_data_dirs.push(saved.paths.data_dir);
                }
                if !saved.paths.game_dir.as_os_str().is_empty() {
                    extra_data_dirs.push(saved.paths.game_dir.join("data"));
                }
            }
            updater::install_and_restart_with_data_dirs(&app, &larp_exe, &extra_data_dirs)
        })())
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub fn classic_rollback_status(state: State<'_, Launcher>) -> updater::ClassicRollbackStatus {
    updater::classic_rollback_status(&state.base)
}

#[tauri::command]
pub fn confirm_new_port_upgrade(state: State<'_, Launcher>) -> Reply<()> {
    let _lock = lock_unpoisoned(&state.settings_io);
    reply(updater::confirm_new_port_upgrade(&state.base))
}

#[tauri::command]
pub fn list_profiles(state: State<'_, Launcher>) -> Reply<profiles::ProfileListResult> {
    let _lock = lock_unpoisoned(&state.settings_io);
    let mut cfg = Config::load(&state.base).unwrap_or_else(|_| Config::initial(&state.base));
    let gpu_name = hardware::detect().gpu;
    if profiles::remap_legacy_active_profile(&mut cfg, gpu_name.as_deref()) {
        if let Err(err) = cfg.save(&state.base) {
            eprintln!("list_profiles: failed to save remapped profile config: {err}");
        }
    }
    reply(profiles::list_profiles(&state.base, &cfg))
}

#[tauri::command]
pub fn save_profile(
    state: State<'_, Launcher>,
    name: String,
    id: Option<String>,
    include_keybinds: Option<bool>,
) -> Reply<profiles::UserProfile> {
    let _lock = lock_unpoisoned(&state.settings_io);
    let cfg = Config::load(&state.base).unwrap_or_else(|_| Config::initial(&state.base));
    reply(profiles::save_profile(
        &state.base,
        &cfg,
        &name,
        id.as_deref(),
        include_keybinds.unwrap_or(true),
    ))
}

#[tauri::command]
pub fn apply_profile(state: State<'_, Launcher>, id: String) -> Reply<profiles::ProfileApplyResult> {
    let _lock = lock_unpoisoned(&state.settings_io);
    let cfg = Config::load(&state.base).unwrap_or_else(|_| Config::initial(&state.base));
    reply(profiles::apply_profile(&state.base, &cfg, &id))
}

#[tauri::command]
pub fn rename_profile(
    state: State<'_, Launcher>,
    id: String,
    new_name: String,
) -> Reply<profiles::UserProfile> {
    let _lock = lock_unpoisoned(&state.settings_io);
    reply(profiles::rename_profile(&state.base, &id, &new_name))
}

#[tauri::command]
pub fn delete_profile(state: State<'_, Launcher>, id: String) -> Reply<()> {
    let _lock = lock_unpoisoned(&state.settings_io);
    let cfg = Config::load(&state.base).unwrap_or_else(|_| Config::initial(&state.base));
    reply(profiles::delete_profile(&state.base, &cfg, &id))
}

#[tauri::command]
pub fn undo_last_profile_switch(state: State<'_, Launcher>) -> Reply<profiles::ProfileApplyResult> {
    let _lock = lock_unpoisoned(&state.settings_io);
    let cfg = Config::load(&state.base).unwrap_or_else(|_| Config::initial(&state.base));
    reply(profiles::undo_last_switch(&state.base, &cfg))
}

#[tauri::command]
pub fn export_profile(state: State<'_, Launcher>, id: String, dest_path: PathBuf) -> Reply<()> {
    let _lock = lock_unpoisoned(&state.settings_io);
    reply(profiles::export_profile(&state.base, &id, &dest_path))
}

#[tauri::command]
pub fn import_profile(state: State<'_, Launcher>, src_path: PathBuf) -> Reply<profiles::UserProfile> {
    let _lock = lock_unpoisoned(&state.settings_io);
    reply(profiles::import_profile(&state.base, &src_path))
}

#[tauri::command]
pub fn is_experimental_unlocked(state: State<'_, Launcher>) -> bool {
    let cfg = Config::load(&state.base).unwrap_or_else(|_| Config::initial(&state.base));
    updater::is_experimental_unlocked(&state.base, &cfg.update_channel)
}

#[tauri::command]
pub async fn check_channel_release(
    state: State<'_, Launcher>,
    channel: String,
) -> Reply<updater::ChannelReleaseInfo> {
    let base = state.base.clone();
    async_runtime::spawn_blocking(move || {
        reply(updater::check_channel_release_for_base(&base, &channel))
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub async fn switch_release_channel(
    app: AppHandle,
    state: State<'_, Launcher>,
    larp_exe: PathBuf,
    channel: String,
    expected_tag: String,
) -> Reply<updater::UpdateInfo> {
    let state = state.inner().clone();
    async_runtime::spawn_blocking(move || {
        reply((|| {
            let _operation = state
                .operations
                .try_lock()
                .map_err(|_| anyhow::anyhow!("Another installation or update is already in progress"))?;
            ensure!(
                !state.runner.busy(),
                "Stop GTA VI before switching release channels so your saves finish cleanly."
            );
            let mut extra_data_dirs = vec![state.base.join("data")];
            if let Ok(Some(saved)) = Config::read_saved(&state.base) {
                if !saved.paths.data_dir.as_os_str().is_empty() {
                    extra_data_dirs.push(saved.paths.data_dir.clone());
                }
                if !saved.paths.game_dir.as_os_str().is_empty() {
                    extra_data_dirs.push(saved.paths.game_dir.join("data"));
                }
            }
            updater::switch_release_channel_with_data_dirs(
                &app,
                &larp_exe,
                &extra_data_dirs,
                &channel,
                &expected_tag,
            )
        })())
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub async fn ensure_arabic_mod(
    app: AppHandle,
    state: State<'_, Launcher>,
    fast_preflight: Option<bool>,
) -> Reply<arabic_mod::ArabicModStatus> {
    let state = state.inner().clone();
    async_runtime::spawn_blocking(move || {
        reply((|| {
            let _operation = state
                .operations
                .try_lock()
                .map_err(|_| anyhow::anyhow!("Another installation or mod setup is in progress"))?;
            ensure!(
                !state.runner.busy(),
                "Stop GTA VI before checking or repairing the Arabic localization mod"
            );
            let cfg = Config::load(&state.base).unwrap_or_else(|_| Config::initial(&state.base));
            let port_root = process::runtime_dir(&cfg.paths.larp_exe).unwrap_or_else(|_| state.base.clone());
            let _ = mods::migrate_mods_isolation_once(&port_root);
            let arabic_dir = mods::arabic_dir(&port_root);
            arabic_mod::ensure_in_arabic_dir(
                &app,
                &arabic_dir,
                &cfg.arabic_mode,
                &cfg.arabic_font,
                fast_preflight.unwrap_or(false),
            )
        })())
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub fn arabic_mod_busy() -> bool {
    arabic_mod::is_busy()
}

#[tauri::command]
pub async fn rollback_to_classic_port(
    app: AppHandle,
    state: State<'_, Launcher>,
    larp_exe: PathBuf,
) -> Reply<updater::UpdateInfo> {
    let state = state.inner().clone();
    async_runtime::spawn_blocking(move || {
        reply((|| {
            let _operation = state
                .operations
                .try_lock()
                .map_err(|_| anyhow::anyhow!("Another installation or update is already in progress"))?;
            ensure!(
                !state.runner.busy(),
                "Stop GTA VI before switching back to Classic Port so your saves finish cleanly."
            );
            let mut extra_data_dirs = vec![state.base.join("data")];
            if let Ok(Some(saved)) = Config::read_saved(&state.base) {
                if !saved.paths.data_dir.as_os_str().is_empty() {
                    extra_data_dirs.push(saved.paths.data_dir);
                }
                if !saved.paths.game_dir.as_os_str().is_empty() {
                    extra_data_dirs.push(saved.paths.game_dir.join("data"));
                }
            }
            updater::rollback_to_classic_port(&app, &state.base, &larp_exe, &extra_data_dirs)
        })())
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub async fn check_game_update(game_dir: PathBuf) -> Reply<updater::GameUpdateStatus> {
    async_runtime::spawn_blocking(move || reply(updater::check_game_update(&game_dir)))
        .await
        .map_err(|error| error.to_string())?
}

#[tauri::command]
pub fn launch_setup_updater(game_dir: PathBuf) -> Reply<bool> {
    reply((|| {
        let Some(setup_exe) = updater::find_setup_executable(&game_dir) else {
            return Ok(false);
        };
        process::command(&setup_exe)
            .spawn()
            .with_context(|| format!("Launching {}", setup_exe.display()))?;
        Ok(true)
    })())
}

/// External setup links the launcher may open. Only these fixed URLs are accepted.
const COMMUNITY_LINKS: &[(&str, &str)] = &[
    ("dukkan-home", "https://dukkangames.com/"),
    ("dukkan-support", "https://dukkangames.com/launcher-guide"),
    ("dukkan-whatsapp", "https://wa.me/962776473265"),
    ("dukkan-discord", "https://discord.gg/qaqUWy6CqY"),
    ("spotify-radio", "https://github.com/alexguale0508/LARP-SpotifyRadio/releases/tag/v2.0.1"),
    ("nvidia-driver", "https://www.nvidia.com/en-us/geforce/drivers/"),
];

/// The folder `DukkanGamesEngine.exe` runs from (its runtimes, the MFG ini), or the
/// launcher's own folder when DukkanGamesEngine.exe is not chosen yet.
fn runtime_root(state: &Launcher, config: &Config) -> PathBuf {
    process::runtime_dir(&config.paths.larp_exe).unwrap_or_else(|_| state.base.clone())
}

#[tauri::command]
pub async fn pc_checks(
    state: State<'_, Launcher>,
    config: Config,
    console: Option<String>,
    texture: Option<String>,
) -> Reply<Vec<pcsetup::Check>> {
    let root = runtime_root(&state, &config);
    let console = console.unwrap_or_else(|| config.launch.console.clone());
    let texture = texture.unwrap_or_default();
    async_runtime::spawn_blocking(move || pcsetup::run_checks(&config, &root, &console, &texture))
        .await
        .map_err(|error| error.to_string())
}

#[tauri::command]
pub async fn pc_fix(state: State<'_, Launcher>, config: Config, id: String) -> Reply<String> {
    let base = state.base.clone();
    let settings_io = Arc::clone(&state.settings_io);
    let root = runtime_root(&state, &config);
    let result = async_runtime::spawn_blocking(move || {
        let out = pcsetup::apply(&id, &config, &root)?;
        if id == "shaders" && out.starts_with("Removed ") {
            let _guard = lock_unpoisoned(&settings_io);
            shader_prep::clear_receipt(&base);
        }
        Ok::<_, anyhow::Error>(out)
    })
    .await
    .map_err(|error| error.to_string())?;
    reply(result)
}

#[tauri::command]
pub async fn pc_fix_batch(
    state: State<'_, Launcher>,
    config: Config,
    ids: Vec<String>,
) -> Reply<pcsetup::BatchFixReport> {
    let base = state.base.clone();
    let settings_io = Arc::clone(&state.settings_io);
    let root = runtime_root(&state, &config);
    async_runtime::spawn_blocking(move || {
        let report = pcsetup::apply_batch(&ids, &config, &root);
        if report
            .messages
            .get("shaders")
            .is_some_and(|m| m.starts_with("Removed "))
        {
            let _guard = lock_unpoisoned(&settings_io);
            shader_prep::clear_receipt(&base);
        }
        report
    })
    .await
    .map_err(|error| error.to_string())
}

#[tauri::command]
pub async fn find_saves(data_dir: PathBuf, extra: Option<PathBuf>) -> Reply<Vec<pcsetup::SaveSource>> {
    async_runtime::spawn_blocking(move || pcsetup::find_saves(&data_dir, extra.as_deref()))
        .await
        .map_err(|error| error.to_string())
}

#[tauri::command]
pub async fn import_saves(state: State<'_, Launcher>, source: PathBuf, data_dir: PathBuf) -> Reply<String> {
    let state = state.inner().clone();
    async_runtime::spawn_blocking(move || {
        if state.runner.busy() {
            return Err("Close the game before importing saves.".to_owned());
        }
        let _op_guard = state
            .op_lock
            .try_acquire(crate::ops_lock::OpKind::BackupRestore)
            .map_err(|c| format!("Cannot import saves while {} is active", c.blocked_by.label()))?;
        let _settings = lock_unpoisoned(&state.settings_io);
        reply(pcsetup::import_saves(&source, &data_dir))
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub async fn activation_status(state: State<'_, Launcher>) -> Reply<receipt_gate::ActivationStatus> {
    let base = state.base.clone();
    async_runtime::spawn_blocking(move || receipt_gate::verify_local_receipt(Some(&base)))
        .await
        .map_err(|error| error.to_string())
}



#[tauri::command]
pub fn open_whatsapp_reset(code_prefix: Option<String>) -> Reply<()> {
    reply((|| {
        let clean_prefix: Option<String> = code_prefix
            .as_deref()
            .map(|s| {
                s.chars()
                    .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
                    .take(16)
                    .collect::<String>()
            })
            .filter(|s| !s.is_empty());
        let url = match clean_prefix {
            Some(prefix) => receipt_gate::build_whatsapp_support_url(&prefix),
            None => "https://wa.me/962776473265".to_owned(),
        };
        let explorer = std::env::var_os("WINDIR")
            .map(PathBuf::from)
            .context("The Windows folder could not be located")?
            .join("explorer.exe");
        process::command(explorer)
            .arg(url)
            .spawn()
            .context("Opening WhatsApp support in your browser")?;
        Ok(())
    })())
}

#[tauri::command]
pub async fn backup_saves(
    state: State<'_, Launcher>,
    data_dir: PathBuf,
    dest_zip: PathBuf,
) -> Reply<String> {
    let state = state.inner().clone();
    async_runtime::spawn_blocking(move || {
        if state.runner.busy() {
            return Err("Close the game before backing up saves.".to_owned());
        }
        let _op_guard = state
            .op_lock
            .try_acquire(crate::ops_lock::OpKind::BackupRestore)
            .map_err(|c| format!("Cannot back up saves while {} is active", c.blocked_by.label()))?;
        let _settings = lock_unpoisoned(&state.settings_io);
        reply(pcsetup::backup_saves_zip(&data_dir, &dest_zip))
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub async fn restore_saves(
    state: State<'_, Launcher>,
    src_zip: PathBuf,
    data_dir: PathBuf,
) -> Reply<String> {
    let state = state.inner().clone();
    async_runtime::spawn_blocking(move || {
        if state.runner.busy() {
            return Err("Close the game before restoring saves.".to_owned());
        }
        let _op_guard = state
            .op_lock
            .try_acquire(crate::ops_lock::OpKind::BackupRestore)
            .map_err(|c| format!("Cannot restore saves while {} is active", c.blocked_by.label()))?;
        let _settings = lock_unpoisoned(&state.settings_io);
        reply(pcsetup::restore_saves_zip(&src_zip, &data_dir))
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub fn open_runtime_folder(state: State<'_, Launcher>, larp_exe: PathBuf, folder: PathBuf) -> Reply<()> {
    reply((|| {
        let root = process::runtime_dir(&larp_exe).unwrap_or_else(|_| state.base.clone());
        let canon_root = fs::canonicalize(&root).context("Resolving runtime root folder")?;
        let canon_folder = fs::canonicalize(&folder).with_context(|| format!("Opening {}", folder.display()))?;
        ensure!(canon_folder.is_dir(), "Runtime folder does not exist");
        ensure!(canon_folder.starts_with(&canon_root), "Folder is outside the DukkanGames Port runtime directory");
        let explorer = std::env::var_os("WINDIR")
            .map(PathBuf::from)
            .context("The Windows folder could not be located")?
            .join("explorer.exe");
        process::command(explorer)
            .arg(canon_folder)
            .spawn()
            .context("Opening the runtime folder")?;
        Ok(())
    })())
}

#[tauri::command]
pub fn open_link(name: String) -> Reply<()> {
    reply((|| {
        let url = COMMUNITY_LINKS
            .iter()
            .find(|(key, _)| *key == name)
            .map(|(_, url)| *url)
            .context("Unknown link")?;
        let explorer = std::env::var_os("WINDIR")
            .map(PathBuf::from)
            .context("The Windows folder could not be located")?
            .join("explorer.exe");
        process::command(explorer)
            .arg(url)
            .spawn()
            .context("Opening the link in your browser")?;
        Ok(())
    })())
}

#[tauri::command]
pub fn open_logs(state: State<'_, Launcher>) -> Reply<()> {
    reply((|| {
        let logs = state.base.join("logs");
        fs::create_dir_all(&logs).context("Creating the logs folder")?;
        let explorer = std::env::var_os("WINDIR")
            .map(PathBuf::from)
            .context("The Windows folder could not be located")?
            .join("explorer.exe");
        process::command(explorer)
            .arg(logs)
            .spawn()
            .context("Opening the logs folder")?;
        Ok(())
    })())
}

pub struct LaunchModeState {
    pub mode: Mutex<String>,
    pub from_steam: Mutex<bool>,
}

impl LaunchModeState {
    pub fn new(mode: String, from_steam: bool) -> Self {
        Self {
            mode: Mutex::new(mode),
            from_steam: Mutex::new(from_steam),
        }
    }
}

pub fn full_window_standard_size(monitor: Option<&tauri::Monitor>) -> (f64, f64) {
    let (mut w, mut h) = (1220.0_f64, 780.0_f64);
    if let Some(mon) = monitor {
        let scale = mon.scale_factor().max(1.0);
        let work = mon.work_area().size;
        let logical_w = work.width as f64 / scale;
        let logical_h = work.height as f64 / scale;
        w = (logical_w - 32.0).clamp(1024.0, 1220.0);
        h = (logical_h - 64.0).clamp(680.0, 780.0);
    }
    (w, h)
}

pub fn full_window_min_size(monitor: Option<&tauri::Monitor>) -> (f64, f64) {
    if let Some(mon) = monitor {
        let scale = mon.scale_factor().max(1.0);
        let work = mon.work_area().size;
        let work_w = work.width as f64 / scale;
        let work_h = work.height as f64 / scale;
        (work_w.min(980.0), work_h.min(620.0))
    } else {
        (980.0, 620.0)
    }
}

pub fn apply_window_mode_sizing(window: &tauri::WebviewWindow, mode: &str) -> Result<(), String> {
    use tauri::LogicalSize;
    let (target_resizable, target_maximizable, target_logical_w, target_logical_h, min_size) =
        match mode {
            "quick-play" => (false, false, 780.0_f64, 500.0_f64, None),
            "wizard" | "full" => {
                let mon = window
                    .current_monitor()
                    .ok()
                    .flatten()
                    .or_else(|| window.primary_monitor().ok().flatten());
                let (w, h) = full_window_standard_size(mon.as_ref());
                let min_wh = full_window_min_size(mon.as_ref());
                (true, false, w, h, Some(min_wh))
            }
            other => return Err(format!("Unsupported window mode: {other}")),
        };

    if window.is_resizable().ok() != Some(target_resizable) {
        window
            .set_resizable(target_resizable)
            .map_err(|e| e.to_string())?;
    }
    if window.is_maximizable().ok() != Some(target_maximizable) {
        window
            .set_maximizable(target_maximizable)
            .map_err(|e| e.to_string())?;
    }
    if let Some((min_w, min_h)) = min_size {
        window
            .set_min_size(Some(LogicalSize::new(min_w, min_h)))
            .map_err(|e| e.to_string())?;
    } else {
        window
            .set_min_size(Option::<LogicalSize<f64>>::None)
            .map_err(|e| e.to_string())?;
    }

    #[cfg(windows)]
    {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::Graphics::Gdi::{
            GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow,
        };
        use windows::Win32::UI::WindowsAndMessaging::{SWP_NOACTIVATE, SWP_NOZORDER, SetWindowPos};

        let scale = window.scale_factor().unwrap_or(1.0).max(1.0);
        let phys_w = (target_logical_w * scale).round() as i32;
        let phys_h = (target_logical_h * scale).round() as i32;
        let raw_hwnd = window.hwnd().map_err(|e| e.to_string())?;
        let hwnd = HWND(raw_hwnd.0);

        unsafe {
            let hmon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
            let mut mi = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            let (x, y) = if GetMonitorInfoW(hmon, &mut mi).as_bool() {
                let work = mi.rcWork;
                let work_w = work.right - work.left;
                let work_h = work.bottom - work.top;
                (
                    work.left + ((work_w - phys_w) / 2).max(0),
                    work.top + ((work_h - phys_h) / 2).max(0),
                )
            } else {
                (0, 0)
            };
            SetWindowPos(
                hwnd,
                None,
                x,
                y,
                phys_w,
                phys_h,
                SWP_NOZORDER | SWP_NOACTIVATE,
            )
            .map_err(|e| e.to_string())?;
        }
    }
    #[cfg(not(windows))]
    {
        window
            .set_size(LogicalSize::new(target_logical_w, target_logical_h))
            .map_err(|e| e.to_string())?;
        window.center().map_err(|e| e.to_string())?;
    }

    Ok(())
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LaunchModeInfo {
    pub mode: String,
    pub from_steam: bool,
    pub existing_game_detected: bool,
    pub onboarding_completed: bool,
    pub game_dir: Option<String>,
    pub port_dir: String,
    pub has_valid_receipt: bool,
}

#[tauri::command]
pub fn get_launch_mode(
    state: State<'_, Launcher>,
    mode_state: State<'_, LaunchModeState>,
) -> LaunchModeInfo {
    let mode = lock_unpoisoned(&mode_state.mode).clone();
    let from_steam = *lock_unpoisoned(&mode_state.from_steam);
    let config = Config::load(&state.base).unwrap_or_else(|_| Config::initial(&state.base));
    let dukkan_cfg = dukkan_config::load_default();

    let detected_dir = if !config.paths.game_dir.as_os_str().is_empty()
        && config.paths.game_dir.join(config::GAME_EXE).is_file()
    {
        Some(config.paths.game_dir.clone())
    } else if !dukkan_cfg.game_path.trim().is_empty()
        && Path::new(dukkan_cfg.game_path.trim()).join(config::GAME_EXE).is_file()
    {
        Some(PathBuf::from(dukkan_cfg.game_path.trim()))
    } else {
        pcsetup::auto_find_game_dir(Some(&state.base))
    };

    let has_valid_receipt = receipt_gate::verify_local_receipt(Some(&state.base)).valid;
    LaunchModeInfo {
        mode,
        from_steam,
        existing_game_detected: detected_dir.is_some(),
        onboarding_completed: config.onboarding_completed,
        game_dir: detected_dir.map(|p| p.to_string_lossy().into_owned()),
        port_dir: state.base.to_string_lossy().into_owned(),
        has_valid_receipt,
    }
}

#[tauri::command]
pub fn set_window_mode(
    window: tauri::WebviewWindow,
    mode_state: State<'_, LaunchModeState>,
    mode: String,
) -> Reply<String> {
    let normalized = mode.trim().to_ascii_lowercase();
    if !matches!(normalized.as_str(), "quick-play" | "wizard" | "full") {
        return Err(format!("Unsupported window mode: {mode}"));
    }
    apply_window_mode_sizing(&window, &normalized)?;
    *lock_unpoisoned(&mode_state.mode) = normalized.clone();
    Ok(normalized)
}

#[tauri::command]
pub fn steam_status(_state: State<'_, Launcher>) -> Reply<steam::SteamStatus> {
    let exe = std::env::current_exe().map_err(|e| format!("Could not resolve launcher executable: {e}"))?;
    Ok(steam::status(&exe))
}

#[tauri::command]
pub fn steam_set_shortcut(
    state: State<'_, Launcher>,
    enabled: bool,
) -> Reply<steam::SteamShortcutResult> {
    let exe = std::env::current_exe().map_err(|e| format!("Could not resolve launcher executable: {e}"))?;
    let icon = installer::ensure_game_icon_extracted(&state.base).map_err(|e| format!("{e:#}"))?;
    reply(steam::set_shortcut(&exe, &icon, enabled))
}

#[tauri::command]
pub fn create_gta_quickplay_shortcut(state: State<'_, Launcher>) -> Reply<Vec<String>> {
    let exe = std::env::current_exe().map_err(|e| format!("Could not resolve launcher executable: {e}"))?;
    let icon = installer::ensure_game_icon_extracted(&state.base).map_err(|e| format!("{e:#}"))?;
    reply(installer::create_gta_quickplay_shortcut(&exe, &icon))
}

#[tauri::command]
pub fn open_folder(state: State<'_, Launcher>, kind: String) -> Reply<()> {
    reply((|| {
        let cfg = Config::load(&state.base).unwrap_or_else(|_| Config::initial(&state.base));
        let target = match kind.trim().to_ascii_lowercase().as_str() {
            "game" => {
                ensure!(
                    !cfg.paths.game_dir.as_os_str().is_empty(),
                    "Game folder is not configured yet"
                );
                cfg.paths.game_dir
            }
            "saves" => {
                if !cfg.paths.data_dir.as_os_str().is_empty() {
                    cfg.paths.data_dir
                } else {
                    state.base.join("data")
                }
            }
            "mods" => {
                let port_root = runtime_root(&state, &cfg);
                let _ = mods::migrate_mods_isolation_once(&port_root);
                let vault = mods::mods_vault_dir(&port_root);
                fs::create_dir_all(&vault).context("Creating the mods folder")?;
                vault
            }
            "logs" => {
                let logs = state.base.join("logs");
                fs::create_dir_all(&logs).context("Creating the logs folder")?;
                logs
            }
            "launcher" => state.base.clone(),
            other => anyhow::bail!("Unknown folder kind: {other}"),
        };
        installer::open_folder_in_explorer(&target)
    })())
}

fn is_ntfs_volume(path: &Path) -> bool {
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

fn persist_lmb_meta_cache_dir(port_root: &Path, cache_dir: &Path) -> Result<()> {
    let mut doc = lmb_settings::load_doc(port_root)?;
    let value = cache_dir.to_string_lossy().trim_end_matches(['\\', '/']).to_owned();
    doc.set(
        "meta",
        "cache_dir",
        larp_settings_core::toml::LmbValue::Str(value),
    );
    let path = lmb_settings::lmb_toml_path(port_root);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("create parent dir {}", parent.display()))?;
    }
    let tmp_path = path.with_file_name(format!("lmb.toml.tmp.{}", std::process::id()));
    let payload = doc.to_toml();
    fs::write(&tmp_path, payload.as_bytes())
        .with_context(|| format!("write temp file {}", tmp_path.display()))?;
    if let Err(err) = fs::rename(&tmp_path, &path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(err).with_context(|| format!("replace {}", path.display()));
    }
    Ok(())
}

/// Truth #2: preserve warm C: shader cache when C: has >= 10 GiB free.
/// Only auto-redirect a brand-new install (no warm C: cache or C: < 25 GiB free)
/// onto a non-C: NTFS game drive that passes reparse and write probes.
/// Keeps `data_dir` (saves) and `activation-receipt.json` on `%LOCALAPPDATA%`.
fn maybe_relocate_shader_cache(port_root: &Path, config: &mut Config) -> Result<()> {
    use crate::preflight::DriveMediaProvider;
    const GIB: u64 = 1u64 << 30;
    let current_cache = config::resolve_v07_cache_dir(&config.paths.cache_dir);
    let on_c_drive = current_cache.as_os_str().is_empty()
        || current_cache
            .to_string_lossy()
            .to_ascii_lowercase()
            .starts_with("c:");
    let c_free = pcsetup::free_bytes(Path::new("C:\\"));
    let current_warm = shader_prep::shader_cache_has_entries(&current_cache);
    let current_free = if on_c_drive {
        c_free
    } else {
        pcsetup::free_bytes(&current_cache)
    };

    if current_warm && current_free.is_some_and(|b| b >= 10 * GIB) {
        return Ok(());
    }

    let should_redirect = !current_warm || current_free.is_some_and(|b| b < 25 * GIB);
    if !should_redirect {
        return Ok(());
    }

    let relocate_base = config
        .paths
        .game_dir
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .unwrap_or_else(|| port_root.to_path_buf());
    let relocate_raw = relocate_base.to_string_lossy();
    let relocate_clean = relocate_raw
        .strip_prefix(r"\\?\")
        .unwrap_or(&relocate_raw);
    let base_is_non_c_ssd_ntfs = relocate_base.is_absolute()
        && !relocate_clean.to_ascii_lowercase().starts_with("c:")
        && is_ntfs_volume(&relocate_base)
        && crate::preflight::OsSystemProvider.drive_media_kind(&relocate_base)
            == crate::preflight::DriveMediaKind::Ssd;
    if !base_is_non_c_ssd_ntfs {
        return Ok(());
    }

    let raw_candidate = relocate_base.join("cache-v08");
    let clean_str = raw_candidate
        .to_string_lossy()
        .trim_end_matches(['\\', '/'])
        .to_owned();
    let candidate = PathBuf::from(&clean_str);
    if !candidate.is_absolute() || crate::storage::has_reparse_component(&candidate) {
        return Ok(());
    }

    if fs::create_dir_all(&candidate).is_err() {
        return Ok(());
    }
    let probe = candidate.join(format!(".write-probe-{}", std::process::id()));
    if fs::write(&probe, b"ok").is_err() {
        return Ok(());
    }
    let _ = fs::remove_file(&probe);

    if candidate != current_cache {
        config.paths.cache_dir = candidate.clone();
        persist_lmb_meta_cache_dir(port_root, &candidate)?;
    }
    Ok(())
}

#[tauri::command]
pub fn complete_onboarding(
    state: State<'_, Launcher>,
    apply_optimize: bool,
    tier_id: Option<String>,
    create_shortcut: bool,
    add_to_steam: bool,
    overwrite_existing_lmb: Option<bool>,
) -> Reply<serde_json::Value> {
    reply((|| {
        let _lock = lock_unpoisoned(&state.settings_io);
        let mut config = Config::load(&state.base).unwrap_or_else(|_| Config::initial(&state.base));
        let port_root = runtime_root(&state, &config);
        let mut applied_tier: Option<String> = None;
        let mut cache_warning: Option<String> = None;

        if apply_optimize {
            let hw = hardware::detect();
            let is_new_lmb = !port_root.join("lmb.toml").is_file();
            if is_new_lmb || overwrite_existing_lmb.unwrap_or(false) {
                let requested = tier_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty() && *s != "auto");
                let preset_id = match requested {
                    Some(id) => id,
                    None => lmb_settings::recommend_preset(&hw),
                };
                let is_running = state.runner.is_running();
                let _ = lmb_settings::apply_preset(&port_root, preset_id, &hw, is_running)?;

                if is_new_lmb {
                    let overlay_defaults = [
                        lmb_settings::LmbValuePatch {
                            section: "ui".to_owned(),
                            key: "perf_overlay".to_owned(),
                            value: Some("mini".to_owned()),
                        },
                        lmb_settings::LmbValuePatch {
                            section: "ui".to_owned(),
                            key: "boot_hint".to_owned(),
                            value: Some("on".to_owned()),
                        },
                        lmb_settings::LmbValuePatch {
                            section: "ui".to_owned(),
                            key: "shader_toast".to_owned(),
                            value: Some("on".to_owned()),
                        },
                        lmb_settings::LmbValuePatch {
                            section: "ui".to_owned(),
                            key: "pad_chord".to_owned(),
                            value: Some("on".to_owned()),
                        },
                    ];
                    lmb_settings::set_values(&port_root, &overlay_defaults, &hw, is_running)?;
                }

                config.auto_tune_mode = preset_id.to_owned();
                config.hardware_tier = preset_id.to_owned();
                applied_tier = Some(preset_id.to_owned());
            }
        }

        if let Err(err) = maybe_relocate_shader_cache(&port_root, &mut config) {
            cache_warning = Some(format!("{err:#}"));
        }

        config.onboarding_completed = true;
        config.save(&state.base)?;

        let mut shortcuts = Vec::new();
        let mut steam_result: Option<steam::SteamShortcutResult> = None;
        let mut steam_warning: Option<String> = None;

        if create_shortcut || add_to_steam {
            let exe = std::env::current_exe().context("Resolving launcher executable")?;
            let icon = installer::ensure_game_icon_extracted(&state.base)?;
            if create_shortcut {
                shortcuts = installer::create_gta_quickplay_shortcut(&exe, &icon)?;
            }
            if add_to_steam {
                match steam::set_shortcut(&exe, &icon, true) {
                    Ok(res) => steam_result = Some(res),
                    Err(err) => steam_warning = Some(format!("{err:#}")),
                }
            }
        }

        Ok(serde_json::json!({
            "ok": true,
            "tierId": applied_tier.unwrap_or_else(|| config.hardware_tier.clone()),
            "shortcuts": shortcuts,
            "steam": steam_result,
            "steamWarning": steam_warning,
            "cacheWarning": cache_warning,
        }))
    })())
}

#[tauri::command]
pub async fn apply_quick_language(
    app: AppHandle,
    state: State<'_, Launcher>,
    lang: String,
    arabic_variant: Option<String>,
) -> Reply<serde_json::Value> {
    let state = state.inner().clone();
    async_runtime::spawn_blocking(move || {
        reply((|| {
            ensure!(
                !state.runner.busy(),
                "Close the game before changing the Arabic language pack."
            );
            let _op_guard = state
                .op_lock
                .try_acquire(crate::ops_lock::OpKind::ArabicSwitch)
                .map_err(|c| {
                    anyhow::anyhow!(
                        "Cannot change game language while {} is active",
                        c.blocked_by.label()
                    )
                })?;
            let _ops = state
                .operations
                .try_lock()
                .map_err(|_| anyhow::anyhow!("Another operation is already running"))?;
            let _lock = lock_unpoisoned(&state.settings_io);

            let normalized_lang = if lang.trim().to_ascii_lowercase().starts_with("ar") {
                "ar"
            } else {
                "en"
            };
            let _ = dukkan_config::update_language_default(normalized_lang);

            let mut config =
                Config::load(&state.base).unwrap_or_else(|_| Config::initial(&state.base));
            let arabic_mode = if normalized_lang == "en" {
                arabic_mod::MODE_OFF
            } else if matches!(arabic_variant.as_deref(), Some("subs") | Some("subtitles")) {
                arabic_mod::MODE_SUBTITLES
            } else {
                arabic_mod::MODE_FULL
            };
            let port_root = runtime_root(&state, &config);
            let mut mod_applied = false;
            let mut mod_warning: Option<String> = None;

            let game_valid = !config.paths.game_dir.as_os_str().is_empty()
                && config.paths.game_dir.is_dir();
            if arabic_mode == arabic_mod::MODE_OFF || game_valid {
                let _ = mods::migrate_mods_isolation_once(&port_root);
                let arabic_dir = mods::arabic_dir(&port_root);
                let op = if arabic_mode == arabic_mod::MODE_OFF {
                    arabic_mod::apply_mode_in_arabic_dir(
                        &arabic_dir,
                        arabic_mode,
                        &config.arabic_font,
                    )
                } else {
                    arabic_mod::ensure_in_arabic_dir(
                        &app,
                        &arabic_dir,
                        arabic_mode,
                        &config.arabic_font,
                        false,
                    )
                };
                match op {
                    Ok(status) => {
                        mod_applied = true;
                        config.arabic_font = status.active_font;
                        let vault_dir = mods::authoritative_mods_dir(&port_root);
                        if vault_dir != arabic_dir && vault_dir.is_dir() {
                            let _ =
                                arabic_mod::sync_mod_locales_for_mode_name(&vault_dir, arabic_mode);
                        }
                    }
                    Err(err) => mod_warning = Some(format!("{err:#}")),
                }
            }
            if mod_applied || arabic_mode == arabic_mod::MODE_OFF {
                config.arabic_mode = arabic_mode.to_owned();
                config.save(&state.base)?;
            }

            Ok(serde_json::json!({
                "language": normalized_lang,
                "arabicMode": arabic_mode,
                "modApplied": mod_applied,
                "modWarning": mod_warning,
            }))
        })())
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub fn get_engine_log_tail(
    state: State<'_, Launcher>,
    max_lines: Option<usize>,
) -> Reply<String> {
    use std::io::{Read, Seek, SeekFrom};

    let limit = max_lines.unwrap_or(160).clamp(1, 500);
    let recent = state.runner.recent_logs();
    if !recent.is_empty() {
        let skip = recent.len().saturating_sub(limit);
        let joined = recent[skip..]
            .iter()
            .map(|line| line.text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        return Ok(joined);
    }

    let logs_dir = state.base.join("logs");
    let stderr_log = logs_dir.join("engine-stderr.log");
    let stdout_log = logs_dir.join("engine-stdout.log");
    let read_tail = |path: &Path| -> Option<String> {
        const MAX_TAIL_BYTES: u64 = 128 * 1024;
        let mut file = fs::File::open(path).ok()?;
        let len = file.metadata().ok()?.len();
        let start = len.saturating_sub(MAX_TAIL_BYTES);
        file.seek(SeekFrom::Start(start)).ok()?;
        let mut buf = Vec::with_capacity((len - start) as usize);
        file.read_to_end(&mut buf).ok()?;
        Some(String::from_utf8_lossy(&buf).into_owned())
    };

    let mut combined = Vec::new();
    if let Some(out) = read_tail(&stdout_log) {
        if !out.trim().is_empty() {
            combined.push(out);
        }
    }
    if let Some(err) = read_tail(&stderr_log) {
        if !err.trim().is_empty() {
            combined.push(err);
        }
    }
    if !combined.is_empty() {
        let text = combined.join("\n");
        let lines: Vec<&str> = text.lines().collect();
        let skip = lines.len().saturating_sub(limit);
        return Ok(lines[skip..].join("\n"));
    }

    let candidates = [
        logs_dir.join("DukkanGamesEngine.log"),
        logs_dir.join("larp.log"),
        state.base.join("DukkanGamesEngine.log"),
        state.base.join("larp.log"),
    ];

    let mut chosen = candidates.into_iter().find(|p| p.is_file());
    if chosen.is_none()
        && logs_dir.is_dir()
        && let Ok(entries) = fs::read_dir(&logs_dir)
    {
        let mut latest: Option<(std::time::SystemTime, PathBuf)> = None;
        for entry in entries.flatten() {
            let path = entry.path();
            let is_log = path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("log"));
            if !is_log || !path.is_file() {
                continue;
            }
            if let Ok(meta) = entry.metadata()
                && let Ok(mtime) = meta.modified()
                && latest.as_ref().is_none_or(|(t, _)| mtime > *t)
            {
                latest = Some((mtime, path));
            }
        }
        chosen = latest.map(|(_, p)| p);
    }

    let Some(log_path) = chosen else {
        return Ok(String::new());
    };

    const MAX_TAIL_BYTES: u64 = 128 * 1024;
    let mut file = fs::File::open(&log_path).map_err(|e| format!("Opening log: {e}"))?;
    let len = file.metadata().map(|m| m.len()).unwrap_or(0);
    let start = len.saturating_sub(MAX_TAIL_BYTES);
    file.seek(SeekFrom::Start(start))
        .map_err(|e| format!("Seeking log: {e}"))?;
    let mut buf = Vec::with_capacity((len - start) as usize);
    file.read_to_end(&mut buf)
        .map_err(|e| format!("Reading log: {e}"))?;
    let text = String::from_utf8_lossy(&buf);
    let lines: Vec<&str> = text.lines().collect();
    let skip = lines.len().saturating_sub(limit);
    Ok(lines[skip..].join("\n"))
}
/// The build's identity (`build.rs`), kept in the executable as
/// `DUKKAN-PORT-BUILD-ID:<id>;` for scripts/build-release.ps1 to check.
#[used]
static BUILD_ID: &str = concat!("DUKKAN-PORT-BUILD-ID:", env!("DUKKAN_PORT_BUILD_ID"), ";");
