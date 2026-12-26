//! Port & Engine commands merged into unified DukkanGames Launcher v3.0.0.
//! Colliding commands (activate_code, get_audio_muted, set_audio_muted) live in main.rs.
use crate::{
    Launcher, Reply, arabic_mod, bindings, budget, config, dukkan_config,
    hardware, installer, lmb_settings, mods, ops_lock, pcsetup, process, profiles,
    receipt_gate, reply, rollback, runtimes, settings, shader_prep, steam, storage, updater,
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
    let larp_in_legacy_port = !config.paths.larp_exe.as_os_str().is_empty()
        && config
            .paths
            .larp_exe
            .parent()
            .is_some_and(config::is_legacy_port_dir)
        && !crate::engine_mgr::is_v3_compatible_engine(&config.paths.larp_exe);
    if config.paths.larp_exe.as_os_str().is_empty()
        || !config.paths.larp_exe.is_file()
        || larp_in_legacy_port
    {
        let exe_parent = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(Path::to_owned));
        let sibling_engine = config::sibling_engine_dir_for_game(&config.paths.game_dir);
        let base_engine = state.base.join("engine");
        let mut search_roots: Vec<&Path> = Vec::new();
        if let Some(ref s) = sibling_engine {
            search_roots.push(s.as_path());
        }
        search_roots.push(base_engine.as_path());
        if !config::is_legacy_port_dir(&state.base) {
            search_roots.push(state.base.as_path());
        }
        if let Some(ref p) = exe_parent
            && !config::is_legacy_port_dir(p)
        {
            search_roots.push(p.as_path());
        }
        if let Some(found_engine) = crate::engine_mgr::find_installed_engine(&search_roots)
            && crate::engine_mgr::is_v3_compatible_engine(&found_engine)
        {
            config.paths.larp_exe = found_engine;
            config_dirty = true;
        }
    }
    if !cfg!(test) && game_or_engine_dir_exists(&config) {
        let before_cache = config.paths.cache_dir.clone();
        let write_root = runtime_root_for_write(&state, &config);
        let _ = maybe_relocate_shader_cache(&write_root, &mut config);
        if config::norm_path_key(&config.paths.cache_dir) != config::norm_path_key(&before_cache) {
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

fn game_or_engine_dir_exists(config: &Config) -> bool {
    if config.paths.game_dir.as_os_str().is_empty() {
        return false;
    }
    if config.paths.game_dir.is_dir() {
        return true;
    }
    config::sibling_engine_dir_for_game(&config.paths.game_dir)
        .is_some_and(|engine_dir| engine_dir.is_dir())
}

fn default_cache_volume_eligible(gta_root: &Path) -> bool {
    use crate::preflight::DriveMediaProvider;
    gta_root.is_absolute()
        && config::is_ntfs_volume(gta_root)
        && crate::preflight::OsSystemProvider.drive_media_kind(gta_root)
            != crate::preflight::DriveMediaKind::Hdd
}

fn save_config_in_base_with<F, G>(
    base: &Path,
    mut config: Config,
    sync_dukkan_cfg: bool,
    is_eligible_root: F,
    free_bytes_fn: G,
) -> Result<Config>
where
    F: Fn(&Path) -> bool,
    G: Fn(&Path) -> Option<u64>,
{
    if game_or_engine_dir_exists(&config) {
        let write_root = config::resolve_runtime_root_for_write_with_probe(
            base,
            &config,
            |sibling| {
                let Some(parent) = sibling.parent() else {
                    return false;
                };
                if !is_eligible_root(parent) {
                    return false;
                }
                if fs::create_dir_all(sibling).is_err() {
                    return false;
                }
                installer::probe_dir_writable(sibling)
            },
        );
        let _ = maybe_relocate_shader_cache_with_probe(
            &write_root,
            &mut config,
            &is_eligible_root,
            &free_bytes_fn,
        );
    }
    config.save(base)?;
    if sync_dukkan_cfg {
        let _ = dukkan_config::sync_game_path_default(&config.paths.game_dir);
    }
    Ok(config)
}

fn save_config_in_base(base: &Path, config: Config, sync_dukkan_cfg: bool) -> Result<Config> {
    save_config_in_base_with(
        base,
        config,
        sync_dukkan_cfg,
        default_cache_volume_eligible,
        pcsetup::free_bytes,
    )
}

#[tauri::command]
pub fn save_config(state: State<'_, Launcher>, config: Config) -> Reply<Config> {
    let _lock = lock_unpoisoned(&state.settings_io);
    reply(save_config_in_base(&state.base, config, !cfg!(test)))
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
    let op_kind = match kind {
        process::Kind::Play => ops_lock::OpKind::Play,
        process::Kind::Shaders | process::Kind::Profile => ops_lock::OpKind::ShaderPrep,
    };
    let op_guard = ops_lock::try_acquire_owned(&state.op_lock, op_kind)
        .map_err(|conflict| format!("LAUNCHER_BUSY: {conflict}"))?;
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
        if kind == process::Kind::Play {
            ensure!(
                !is_legacy_compat_running(&state.legacy_compat_child),
                "Close Legacy Compatibility v0.8.0 before launching GTA VI."
            );
        }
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
    let root = runtime_root_for_write(&state, &cfg);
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
    let root = runtime_root_for_write(&state, &cfg);
    let hw = hardware::detect();
    let running = state.runner.is_running();
    reply(lmb_settings::set_values(&root, &patches, &hw, running))
}

#[tauri::command]
pub fn lmb_reset_to_recommended(state: State<'_, Launcher>) -> Reply<lmb_settings::LmbStateDto> {
    let _lock = lock_unpoisoned(&state.settings_io);
    let cfg = Config::load(&state.base).unwrap_or_else(|_| Config::initial(&state.base));
    let root = runtime_root_for_write(&state, &cfg);
    let hw = hardware::detect();
    let running = state.runner.is_running();
    reply(lmb_settings::reset_to_recommended(&root, &hw, running))
}

#[tauri::command]
pub fn lmb_config_fit(state: State<'_, Launcher>) -> Reply<budget::ConfigFit> {
    let _lock = lock_unpoisoned(&state.settings_io);
    let cfg = Config::load(&state.base).unwrap_or_else(|_| Config::initial(&state.base));
    let root = runtime_root(&state, &cfg);
    let hw = hardware::detect();
    reply(
        lmb_settings::load_doc(&root)
            .map(|doc| budget::evaluate_config_fit_from_lmb(&cfg, &hw, &doc)),
    )
}

fn resolve_exe_or_runtime_root(
    state: &Launcher,
    exe: &Path,
    for_write: bool,
) -> Result<PathBuf> {
    if !exe.as_os_str().is_empty() {
        let dir = process::runtime_dir(exe)?;
        if !config::is_legacy_port_dir(&dir) || crate::engine_mgr::is_v3_compatible_engine(exe) {
            return Ok(dir);
        }
    }
    let cfg = Config::load(&state.base).unwrap_or_else(|_| Config::initial(&state.base));
    Ok(if for_write {
        runtime_root_for_write(state, &cfg)
    } else {
        runtime_root(state, &cfg)
    })
}

#[tauri::command]
pub async fn runtime_status(state: State<'_, Launcher>, larp_exe: PathBuf) -> Reply<Vec<runtimes::Status>> {
    let state = state.inner().clone();
    async_runtime::spawn_blocking(move || {
        let root = resolve_exe_or_runtime_root(&state, &larp_exe, false).ok();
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
    let root = resolve_exe_or_runtime_root(state, exe, true)?;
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
    let state = state.inner().clone();
    async_runtime::spawn_blocking(move || {
        let port_root = resolve_exe_or_runtime_root(&state, &larp_exe, false)
            .unwrap_or_else(|_| state.base.clone());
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
            let port_root = resolve_exe_or_runtime_root(&state, &larp_exe, true)?;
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
    let root = runtime_root(&state, &cfg);
    reply(profiles::save_profile_with_port_root(
        &state.base,
        &cfg,
        &name,
        id.as_deref(),
        include_keybinds.unwrap_or(true),
        Some(&root),
    ))
}

#[tauri::command]
pub fn apply_profile(state: State<'_, Launcher>, id: String) -> Reply<profiles::ProfileApplyResult> {
    let _lock = lock_unpoisoned(&state.settings_io);
    let cfg = Config::load(&state.base).unwrap_or_else(|_| Config::initial(&state.base));
    let root = runtime_root_for_write(&state, &cfg);
    reply(profiles::apply_profile_with_port_root(&state.base, &cfg, &id, Some(&root)))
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
    let root = runtime_root_for_write(&state, &cfg);
    reply(profiles::undo_last_switch_with_port_root(&state.base, &cfg, Some(&root)))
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
            let port_root = runtime_root_for_write(&state, &cfg);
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
    ("guide", "https://dukkangames.com/launcher-guide"),
    ("rollback-guide", "https://dukkangames.com/launcher-guide#rollback"),
    ("previous-port-releases", "https://github.com/Lhbsh12/dukkangames-port/releases/latest"),
    ("dukkan-whatsapp", "https://wa.me/962776473265"),
    ("dukkan-discord", "https://discord.gg/qaqUWy6CqY"),
    ("spotify-radio", "https://github.com/alexguale0508/LARP-SpotifyRadio/releases/tag/v2.0.1"),
    ("nvidia-driver", "https://www.nvidia.com/en-us/geforce/drivers/"),
];

/// The folder `DukkanGamesEngine.exe` runs from (its runtimes, lmb.toml, mods vault), or the
/// sibling `<GTA 6>\DukkanGames Engine` / launcher state folder when the engine is not installed yet.
pub(crate) fn runtime_root(state: &Launcher, config: &Config) -> PathBuf {
    config::resolve_runtime_root(&state.base, config)
}

pub(crate) fn runtime_root_for_write(state: &Launcher, config: &Config) -> PathBuf {
    config::resolve_runtime_root_for_write(&state.base, config)
}

#[tauri::command]
pub fn previous_port_rollback_status(
    state: State<'_, Launcher>,
) -> rollback::PreviousPortRollbackStatus {
    let cfg = Config::load(&state.base).unwrap_or_else(|_| Config::initial(&state.base));
    rollback::inspect_previous_port_rollback(&state.base, &cfg)
}

#[tauri::command]
pub async fn rollback_to_previous_port(
    app: AppHandle,
    state: State<'_, Launcher>,
    options: Option<rollback::RollbackOptions>,
) -> Reply<rollback::RollbackResult> {
    let state = state.inner().clone();
    let opts = options.unwrap_or(rollback::RollbackOptions {
        restore_shortcuts: true,
        launch_now: true,
    });
    let app_for_exit = app.clone();
    let result = async_runtime::spawn_blocking(move || {
        reply((|| {
            ensure!(
                !state.runner.busy(),
                "Close GTA VI before switching back to the previous port."
            );
            let _op_guard = state
                .op_lock
                .try_acquire(ops_lock::OpKind::BackupRestore)
                .map_err(|c| {
                    anyhow::anyhow!(
                        "Cannot roll back while {} is active",
                        c.blocked_by.label()
                    )
                })?;
            let _ops = state
                .operations
                .try_lock()
                .map_err(|_| anyhow::anyhow!("Wait for the current operation to finish before rolling back."))?;
            let _io = lock_unpoisoned(&state.settings_io);
            let cfg = Config::load(&state.base).unwrap_or_else(|_| Config::initial(&state.base));
            rollback::execute_previous_port_rollback_with(
                &state.base,
                &cfg,
                &opts,
                installer::restore_previous_port_shortcuts,
                rollback::spawn_previous_port_clean,
            )
        })())
    })
    .await
    .map_err(|error| error.to_string())??;

    if result.launched {
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(650));
            app_for_exit.exit(0);
        });
    }
    Ok(result)
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpgraderPrefsSummary {
    pub save_file_count: usize,
    pub has_bindings_ini: bool,
    pub bindings_path: Option<String>,
    pub rollback: rollback::PreviousPortRollbackStatus,
    pub gpu_vram_gib: Option<f64>,
    pub recommended_preset_id: String,
    pub prefs_wizard_version: u32,
    pub current_prefs_wizard_version: u32,
    pub needs_prefs_sheet: bool,
}

const SAVE_TITLE_ID: &str = "7952987A";

fn count_save_files_in_dir(dir: &Path, max_depth: usize) -> usize {
    if max_depth == 0 || !dir.is_dir() || storage::has_reparse_component(dir) {
        return 0;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };
    let mut count = 0usize;
    for entry in entries.flatten() {
        let path = entry.path();
        if storage::is_reparse_point(&path) {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if meta.is_file() {
            count += 1;
        } else if meta.is_dir() {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if name.eq_ignore_ascii_case("save-backups")
                || name.to_ascii_lowercase().starts_with("saves-backup-")
            {
                continue;
            }
            count += count_save_files_in_dir(&path, max_depth - 1);
        }
    }
    count
}

fn count_active_saves(data_dir: &Path) -> usize {
    if data_dir.as_os_str().is_empty() {
        return 0;
    }
    let titled = data_dir.join(SAVE_TITLE_ID).join("saves");
    if titled.is_dir() {
        let count = count_save_files_in_dir(&titled, 6);
        if count > 0 {
            return count;
        }
    }
    let flat = data_dir.join("saves");
    if flat.is_dir() {
        return count_save_files_in_dir(&flat, 6);
    }
    0
}

#[tauri::command]
pub fn get_upgrader_prefs_summary(state: State<'_, Launcher>) -> UpgraderPrefsSummary {
    let cfg = Config::load(&state.base).unwrap_or_else(|_| Config::initial(&state.base));
    let mut save_file_count = count_active_saves(&cfg.paths.data_dir);
    // Avoid double-counting mirrored saves in SavesVault: only fall back to the
    // vault snapshot when the active data_dir currently has no save files.
    if save_file_count == 0 {
        let vault_latest = state.base.join("SavesVault").join("latest");
        if vault_latest.is_dir()
            && config::norm_path_key(&vault_latest) != config::norm_path_key(&cfg.paths.data_dir)
        {
            save_file_count = count_active_saves(&vault_latest);
        }
    }

    let bindings_candidates = [
        cfg.paths.game_dir.join("bindings.ini"),
        cfg.paths.data_dir.join("bindings.ini"),
    ];
    let found_bindings = bindings_candidates
        .into_iter()
        .find(|p| p.is_file() && !storage::is_reparse_point(p));
    let has_bindings_ini = found_bindings.is_some();
    let bindings_path = found_bindings.map(|p| p.to_string_lossy().into_owned());

    let rollback = rollback::inspect_previous_port_rollback(&state.base, &cfg);
    let hw = hardware::detect();
    let gpu_vram_gib = hw
        .vram_bytes
        .map(|b| ((b as f64) / (1024.0 * 1024.0 * 1024.0) * 10.0).round() / 10.0);
    let recommended_preset_id = lmb_settings::recommend_preset(&hw).to_owned();
    let prefs_wizard_version = cfg.prefs_wizard_version;
    let current_prefs_wizard_version = config::CURRENT_PREFS_WIZARD_VERSION;
    let needs_prefs_sheet =
        cfg.onboarding_completed && prefs_wizard_version < current_prefs_wizard_version;

    UpgraderPrefsSummary {
        save_file_count,
        has_bindings_ini,
        bindings_path,
        rollback,
        gpu_vram_gib,
        recommended_preset_id,
        prefs_wizard_version,
        current_prefs_wizard_version,
        needs_prefs_sheet,
    }
}

#[tauri::command]
pub fn mark_prefs_wizard_seen(state: State<'_, Launcher>) -> Reply<Config> {
    let _io = lock_unpoisoned(&state.settings_io);
    reply((|| {
        let mut cfg = Config::load(&state.base).unwrap_or_else(|_| Config::initial(&state.base));
        cfg.prefs_wizard_version = config::CURRENT_PREFS_WIZARD_VERSION;
        save_config_in_base(&state.base, cfg, false)
    })())
}

#[tauri::command]
pub fn legacy_compat_v080_status(state: State<'_, Launcher>) -> rollback::LegacyCompatStatus {
    let cfg = Config::load(&state.base).unwrap_or_else(|_| Config::initial(&state.base));
    rollback::inspect_legacy_compat_v080(&state.base, &cfg)
}

fn is_legacy_compat_running(slot: &std::sync::Mutex<Option<std::process::Child>>) -> bool {
    let mut guard = lock_unpoisoned(slot);
    match guard.as_mut() {
        Some(child) => match child.try_wait() {
            Ok(None) => true,
            Ok(Some(_)) | Err(_) => {
                *guard = None;
                false
            }
        },
        None => false,
    }
}

#[tauri::command]
pub async fn download_legacy_compat_v080(
    app: AppHandle,
    state: State<'_, Launcher>,
) -> Reply<rollback::LegacyCompatResult> {
    let state = state.inner().clone();
    async_runtime::spawn_blocking(move || {
        reply((|| {
            ensure!(
                !state.runner.busy(),
                "Close GTA VI before downloading Legacy Compatibility v0.8.0."
            );
            let _op_guard = state
                .op_lock
                .try_acquire(ops_lock::OpKind::BackupRestore)
                .map_err(|c| {
                    anyhow::anyhow!(
                        "Cannot download compatibility build while {} is active",
                        c.blocked_by.label()
                    )
                })?;
            let _ops = state
                .operations
                .try_lock()
                .map_err(|_| anyhow::anyhow!("Wait for the current operation to finish."))?;
            ensure!(
                !is_legacy_compat_running(&state.legacy_compat_child),
                "Close Legacy Compatibility v0.8.0 before reinstalling or updating it."
            );
            let cfg = Config::load(&state.base).unwrap_or_else(|_| Config::initial(&state.base));
            rollback::download_and_install_legacy_compat_v080_with_progress(
                &state.base,
                &cfg,
                &|progress| {
                    let _ = app.emit("legacy-compat-progress", progress);
                },
            )
        })())
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub async fn switch_to_classic_port(
    app: AppHandle,
    state: State<'_, Launcher>,
    options: Option<rollback::ClassicSwitchOptions>,
) -> Reply<rollback::ClassicSwitchResult> {
    let state = state.inner().clone();
    let opts = options.unwrap_or(rollback::ClassicSwitchOptions {
        restore_shortcuts: false,
        launch_now: true,
    });
    let app_for_exit = app.clone();
    let result = async_runtime::spawn_blocking(move || {
        reply((|| {
            ensure!(
                !state.runner.busy(),
                "Close GTA VI before switching to Classic Port."
            );
            let _op_guard = state
                .op_lock
                .try_acquire(ops_lock::OpKind::BackupRestore)
                .map_err(|c| {
                    anyhow::anyhow!(
                        "Cannot switch to Classic Port while {} is active",
                        c.blocked_by.label()
                    )
                })?;
            let _ops = state
                .operations
                .try_lock()
                .map_err(|_| {
                    anyhow::anyhow!("Wait for the current operation to finish before switching.")
                })?;
            let _io = lock_unpoisoned(&state.settings_io);
            ensure!(
                !is_legacy_compat_running(&state.legacy_compat_child),
                "Close Legacy Compatibility v0.8.0 before switching."
            );

            let cfg = Config::load(&state.base).unwrap_or_else(|_| Config::initial(&state.base));
            let branch = rollback::decide_classic_switch_branch(&state.base, &cfg);

            let (port_dir, port_exe, source_version, is_compat, mut saves_backup_zip) = match branch {
                rollback::ClassicSwitchBranch::PreviousPort => {
                    let status = rollback::inspect_previous_port_rollback(&state.base, &cfg);
                    ensure!(
                        status.available,
                        "{}",
                        status
                            .reason
                            .unwrap_or_else(|| "No intact previous DukkanGamesPort.exe installation found.".to_owned())
                    );
                    let dir = PathBuf::from(
                        status
                            .port_dir
                            .as_deref()
                            .context("Missing previous port directory")?,
                    );
                    let exe = PathBuf::from(
                        status
                            .port_exe
                            .as_deref()
                            .context("Missing previous port executable")?,
                    );
                    (dir, exe, status.source_version, false, None)
                }
                rollback::ClassicSwitchBranch::CompatInstalled => {
                    let status = rollback::inspect_legacy_compat_v080(&state.base, &cfg);
                    ensure!(
                        status.installed,
                        "Legacy Compatibility v0.8.0 is not installed."
                    );
                    let dir = PathBuf::from(
                        status
                            .install_dir
                            .as_deref()
                            .context("Missing Legacy Compatibility v0.8.0 install directory")?,
                    );
                    let exe = PathBuf::from(
                        status
                            .exe_path
                            .as_deref()
                            .context("Missing Legacy Compatibility v0.8.0 executable")?,
                    );
                    (dir, exe, Some(status.tag), true, None)
                }
                rollback::ClassicSwitchBranch::CompatDownloaded => {
                    ensure!(
                        !cfg.paths.game_dir.as_os_str().is_empty(),
                        "Set your GTA 6 Game Files folder before downloading Legacy Compatibility v0.8.0."
                    );
                    let dest = rollback::default_legacy_compat_dir(&state.base, &cfg);
                    rollback::check_legacy_compat_free_space(&dest)?;
                    let dl = rollback::download_and_install_legacy_compat_v080_with_progress(
                        &state.base,
                        &cfg,
                        &|progress| {
                            let _ = app.emit("legacy-compat-progress", progress);
                        },
                    )?;
                    (
                        PathBuf::from(dl.install_dir),
                        PathBuf::from(dl.exe_path),
                        Some(dl.tag),
                        true,
                        dl.saves_backup_zip,
                    )
                }
            };

            ensure!(
                !storage::has_reparse_component(&port_dir) && !storage::is_reparse_point(&port_exe),
                "Refusing to launch Classic Port through a reparse point or symlink"
            );
            ensure!(
                port_exe.is_file(),
                "Classic Port executable is missing: {}",
                port_exe.display()
            );

            let prep = rollback::prepare_classic_port_launch(
                &state.base,
                &cfg,
                &port_dir,
                &port_exe,
                is_compat,
                opts.restore_shortcuts,
                installer::restore_previous_port_shortcuts,
            )?;
            if saves_backup_zip.is_none() {
                saves_backup_zip = prep.saves_backup_zip;
            }

            let launched = if opts.launch_now {
                rollback::spawn_previous_port_clean(&port_exe, &port_dir)?;
                true
            } else {
                false
            };

            Ok(rollback::ClassicSwitchResult {
                ok: true,
                branch: branch.as_str().to_owned(),
                port_dir: port_dir.to_string_lossy().into_owned(),
                port_exe: port_exe.to_string_lossy().into_owned(),
                source_version,
                saves_backup_zip,
                restored_files: prep.restored_files,
                shortcuts_restored: prep.shortcuts_restored,
                launched,
                warnings: prep.warnings,
            })
        })())
    })
    .await
    .map_err(|error| error.to_string())??;

    if result.launched {
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(650));
            app_for_exit.exit(0);
        });
    }
    Ok(result)
}

#[tauri::command]
pub fn launch_legacy_compat_v080(state: State<'_, Launcher>) -> Reply<bool> {
    reply((|| {
        let _op_guard = state
            .op_lock
            .try_acquire(ops_lock::OpKind::Play)
            .map_err(|c| {
                anyhow::anyhow!(
                    "Cannot launch Legacy Compatibility v0.8.0 while {} is active",
                    c.blocked_by.label()
                )
            })?;
        ensure!(
            !state.runner.busy(),
            "Close GTA VI before launching Legacy Compatibility v0.8.0."
        );
        ensure!(
            !is_legacy_compat_running(&state.legacy_compat_child),
            "Legacy Compatibility v0.8.0 is already running."
        );
        let cfg = Config::load(&state.base).unwrap_or_else(|_| Config::initial(&state.base));
        let status = rollback::inspect_legacy_compat_v080(&state.base, &cfg);
        ensure!(
            status.installed,
            "Legacy Compatibility v0.8.0 is not installed yet."
        );
        let install_dir = PathBuf::from(
            status
                .install_dir
                .as_deref()
                .context("Missing Legacy Compatibility v0.8.0 install directory")?,
        );
        let exe_path = PathBuf::from(
            status
                .exe_path
                .as_deref()
                .context("Missing Legacy Compatibility v0.8.0 executable")?,
        );
        ensure!(
            !storage::has_reparse_component(&install_dir) && !storage::is_reparse_point(&exe_path),
            "Refusing to launch Legacy Compatibility v0.8.0 through a reparse point or symlink"
        );
        ensure!(
            exe_path.is_file(),
            "Legacy Compatibility v0.8.0 executable is missing: {}",
            exe_path.display()
        );
        let _prep = rollback::prepare_classic_port_launch(
            &state.base,
            &cfg,
            &install_dir,
            &exe_path,
            true,
            false,
            installer::restore_previous_port_shortcuts,
        )?;
        let child = rollback::spawn_previous_port_clean_handle(&exe_path, &install_dir)?;
        let mut child_slot = lock_unpoisoned(&state.legacy_compat_child);
        *child_slot = Some(child);
        Ok(true)
    })())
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
        let root = resolve_exe_or_runtime_root(&state, &larp_exe, false)
            .unwrap_or_else(|_| state.base.clone());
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
                let port_root = runtime_root_for_write(&state, &cfg);
                let _ = mods::migrate_mods_isolation_once(&port_root);
                let vault = mods::mods_vault_dir(&port_root);
                fs::create_dir_all(&vault).context("Creating the mods folder")?;
                vault
            }
            "engine" => {
                let port_root = runtime_root_for_write(&state, &cfg);
                fs::create_dir_all(&port_root).context("Creating the engine folder")?;
                port_root
            }
            "cache" => {
                let port_root = runtime_root_for_write(&state, &cfg);
                let eff = shader_prep::effective_cache_dir(&cfg, &port_root);
                let resolved = config::resolve_v07_cache_dir(&eff);
                if resolved.is_dir() {
                    resolved
                } else {
                    fs::create_dir_all(&resolved).context("Creating the shader cache folder")?;
                    resolved
                }
            }
            "previous-port" => {
                let status = rollback::inspect_previous_port_rollback(&state.base, &cfg);
                let dir = status
                    .port_dir
                    .map(PathBuf::from)
                    .context("No previous DukkanGames Port folder was detected on this PC")?;
                dir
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

/// Truth #2: preserve any existing warm `cache-v08` when its volume has >= 10 GiB free.
/// For brand-new unwarmed installs (or low C: space < 25 GiB), place `cache-v08` inside the
/// sibling `<GTA 6 Main Folder>\DukkanGames Engine\cache-v08` folder (outside `Game Files`,
/// inside the customer's GTA 6 main folder on their NTFS SSD) so the launcher itself can be
/// installed anywhere without consuming 6-8+ GB on C:.
/// Keeps `data_dir` (saves), `SavesVault`, and `activation-receipt.json` protected on `%LOCALAPPDATA%`.
pub fn maybe_relocate_shader_cache(port_root: &Path, config: &mut Config) -> Result<()> {
    maybe_relocate_shader_cache_with_probe(
        port_root,
        config,
        default_cache_volume_eligible,
        pcsetup::free_bytes,
    )
}

fn maybe_relocate_shader_cache_with_probe<F, G>(
    port_root: &Path,
    config: &mut Config,
    is_eligible_root: F,
    free_bytes_fn: G,
) -> Result<()>
where
    F: Fn(&Path) -> bool,
    G: Fn(&Path) -> Option<u64>,
{
    const GIB: u64 = 1u64 << 30;
    let current_cache = config::resolve_v07_cache_dir(&config.paths.cache_dir);
    let current_cache_raw = current_cache.to_string_lossy();
    let current_cache_clean = current_cache_raw
        .strip_prefix(r"\\?\")
        .unwrap_or(&current_cache_raw);
    let on_c_drive = current_cache.as_os_str().is_empty()
        || current_cache_clean
            .to_ascii_lowercase()
            .starts_with("c:");
    let c_free = free_bytes_fn(Path::new("C:\\"));
    let current_warm = shader_prep::shader_cache_has_entries(&current_cache);
    let current_free = if on_c_drive {
        c_free
    } else {
        free_bytes_fn(&current_cache)
    };

    if current_warm && current_free.is_some_and(|b| b >= 10 * GIB) {
        return Ok(());
    }

    let should_redirect = !current_warm || current_free.is_some_and(|b| b < 25 * GIB);
    if !should_redirect {
        return Ok(());
    }

    let Some(engine_dir) = config::sibling_engine_dir_for_game(&config.paths.game_dir) else {
        return Ok(());
    };
    let Some(gta_root) = engine_dir.parent() else {
        return Ok(());
    };
    if !is_eligible_root(gta_root) {
        if !current_warm && on_c_drive {
            eprintln!(
                "[shader-cache] relocation skipped: target root '{}' is not an eligible NTFS SSD volume (e.g., exFAT or HDD); keeping shader cache on C:\\ ({})",
                gta_root.display(),
                current_cache.display()
            );
        }
        return Ok(());
    }

    // Never redirect an unwarmed cache onto a full volume when the current volume has more room.
    if let Some(target_free) = free_bytes_fn(gta_root) {
        let enough_for_cache = target_free >= 10 * GIB;
        let strictly_more_free = current_free.is_some_and(|cur| target_free > cur);
        if !enough_for_cache && !strictly_more_free {
            return Ok(());
        }
    }

    let raw_candidate = engine_dir.join("cache-v08");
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
    if !installer::probe_dir_writable(&candidate) {
        return Ok(());
    }

    if config::norm_path_key(&candidate) != config::norm_path_key(&current_cache) {
        config.paths.cache_dir = candidate.clone();
        persist_lmb_meta_cache_dir(port_root, &candidate)?;
        if config::norm_path_key(&engine_dir) != config::norm_path_key(port_root)
            && engine_dir.is_dir()
        {
            let _ = persist_lmb_meta_cache_dir(&engine_dir, &candidate);
        }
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
        let port_root = runtime_root_for_write(&state, &config);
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
        config.prefs_wizard_version = config
            .prefs_wizard_version
            .max(config::CURRENT_PREFS_WIZARD_VERSION);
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
            "cacheDir": config.paths.cache_dir.to_string_lossy(),
            "larpExe": config.paths.larp_exe.to_string_lossy(),
            "config": config,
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
            let port_root = runtime_root_for_write(&state, &config);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn save_config_never_creates_folders_on_nonexistent_preview_drive() {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path().join("launcher-base");
        fs::create_dir_all(&base).unwrap();

        let preview_gta = tmp.path().join("PreviewDrive").join("GTA 6");
        let preview_game = preview_gta.join("Game Files");
        let preview_engine = preview_gta.join(config::ENGINE_SUBDIR_NAME);

        let mut cfg = Config::initial(&base);
        let orig_cache = base.join("cache-v08");
        cfg.paths.game_dir = preview_game.clone();
        cfg.paths.cache_dir = orig_cache.clone();

        let returned = save_config_in_base_with(
            &base,
            cfg,
            false,
            |_| true,
            |_| Some(100 * (1u64 << 30)),
        )
        .unwrap();

        assert!(
            !preview_gta.exists(),
            "save_config must never create GTA 6 folder on a nonexistent preview drive"
        );
        assert!(
            !preview_engine.exists(),
            "save_config must never create DukkanGames Engine on a nonexistent preview drive"
        );
        assert_eq!(returned.paths.game_dir, preview_game);
        assert_eq!(returned.paths.cache_dir, orig_cache);

        let on_disk = Config::load(&base).unwrap();
        assert_eq!(on_disk.paths.cache_dir, orig_cache);
    }

    #[test]
    fn save_config_relocates_cache_and_returns_updated_config_when_game_or_engine_dir_exists() {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path().join("launcher-base");
        let gta = tmp.path().join("GameDrive").join("GTA 6");
        let game = gta.join("Game Files");
        let engine_dir = gta.join(config::ENGINE_SUBDIR_NAME);
        let expected_cache = engine_dir.join("cache-v08");
        fs::create_dir_all(&base).unwrap();
        fs::create_dir_all(&game).unwrap();

        let mut cfg = Config::initial(&base);
        cfg.paths.game_dir = game.clone();
        cfg.paths.cache_dir = base.join("cache-v08");

        let returned = save_config_in_base_with(
            &base,
            cfg,
            false,
            |_| true,
            |_| Some(120 * (1u64 << 30)),
        )
        .unwrap();

        assert_eq!(
            config::norm_path_key(&returned.paths.cache_dir),
            config::norm_path_key(&expected_cache),
            "save_config must return the relocated cache_dir"
        );
        assert!(expected_cache.is_dir());
        assert!(engine_dir.join("lmb.toml").is_file());

        let on_disk = Config::load(&base).unwrap();
        assert_eq!(
            config::norm_path_key(&on_disk.paths.cache_dir),
            config::norm_path_key(&expected_cache)
        );

        // Subsequent save using the returned config keeps the relocated cache_dir intact.
        let mut follow_up = returned;
        follow_up.theme.preset = "vice-dusk".to_owned();
        let returned_again = save_config_in_base_with(
            &base,
            follow_up,
            false,
            |_| true,
            |_| Some(120 * (1u64 << 30)),
        )
        .unwrap();
        assert_eq!(
            config::norm_path_key(&returned_again.paths.cache_dir),
            config::norm_path_key(&expected_cache)
        );

        // Also relocates when only sibling DukkanGames Engine already exists on disk.
        let gta_eng_only = tmp.path().join("EngineOnly").join("GTA 6");
        let eng_only = gta_eng_only.join(config::ENGINE_SUBDIR_NAME);
        fs::create_dir_all(&eng_only).unwrap();
        let mut eng_cfg = Config::initial(&base);
        eng_cfg.paths.game_dir = gta_eng_only.join("Game Files");
        eng_cfg.paths.cache_dir = base.join("cache-v08");
        let eng_returned = save_config_in_base_with(
            &base,
            eng_cfg,
            false,
            |_| true,
            |_| Some(120 * (1u64 << 30)),
        )
        .unwrap();
        assert_eq!(
            config::norm_path_key(&eng_returned.paths.cache_dir),
            config::norm_path_key(&eng_only.join("cache-v08"))
        );
    }

    #[test]
    fn count_active_saves_excludes_metadata_and_backups() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().join("data");
        let saves_dir = data_dir.join(SAVE_TITLE_ID).join("saves");
        fs::create_dir_all(saves_dir.join("SARC0001")).unwrap();
        fs::write(saves_dir.join("SARC0001/0"), b"save-slot").unwrap();
        fs::write(saves_dir.join("SARC0001/1"), b"save-meta").unwrap();
        // Top-level config/metadata files must not be counted.
        fs::write(data_dir.join("settings.ini"), b"[a]\n").unwrap();
        fs::write(data_dir.join("profile.json"), b"{}").unwrap();
        fs::write(data_dir.join("old.bak"), b"bak").unwrap();
        // Backup directories must not be counted even if nested inside saves.
        fs::create_dir_all(data_dir.join("save-backups")).unwrap();
        fs::write(data_dir.join("save-backups/pre-v3.zip"), b"zip").unwrap();
        fs::create_dir_all(saves_dir.join("save-backups")).unwrap();
        fs::write(saves_dir.join("save-backups/inner.zip"), b"zip").unwrap();
        fs::create_dir_all(saves_dir.join("saves-backup-20260101")).unwrap();
        fs::write(saves_dir.join("saves-backup-20260101/0"), b"old").unwrap();

        assert_eq!(count_active_saves(&data_dir), 2);
    }
}
