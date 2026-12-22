//! Signed, allowlisted 1-click mod catalog and hidden auto-managed mod-engine reconciliation.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::{self, ErrorKind, Read, Write},
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
    time::Duration,
};

use anyhow::{Context, Result, anyhow, bail, ensure};
use reqwest::blocking::Client;
use reqwest::redirect::Policy;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tauri::{AppHandle, Emitter, State};

use crate::{Launcher, config::Config, mods, settings};

const SEED_CATALOG_JSON: &str =
    include_str!("../../presets/mod-catalog/mods-catalog.seed.json");
const REMOTE_CATALOG_URL: &str =
    "https://cdn.dukkangames.com/mods/catalog/mods-catalog-v3.json";
const REMOTE_CATALOG_SIG_URL: &str =
    "https://cdn.dukkangames.com/mods/catalog/mods-catalog-v3.json.sig";

const CATALOG_STATE_FILE: &str = ".catalog-state.json";
const CATALOG_STASH_DIR: &str = "disabled/.catalog";
const DOWNLOADS_DIR: &str = ".downloads";
const MODS_VAULT_DIR_NAME: &str = "mods-vault";
const MIGRATED_V3_ISOLATION_MARKER: &str = ".migrated-v3-isolation";
const COMPANIONS_STASH_DIR: &str = "disabled/.companions/vise-host";
const RETIRED_V3_DIR: &str = "disabled/retired-v3";

const RETIRED_V3_CATALOG_IDS: &[&str] = &[
    "modmee",
    "modmee-editor",
];

const RETIRED_V3_FILES: &[&str] = &[];

const MAX_ARCHIVE_BYTES: u64 = 128 * 1024 * 1024;
const MAX_ENTRIES: usize = 4096;
const MAX_ENTRY_BYTES: u64 = 128 * 1024 * 1024;
const MAX_TOTAL_BYTES: u64 = 512 * 1024 * 1024;

const ALLOWLIST_HOSTS: &[&str] = &[
    "cdn.dukkangames.com",
    "github.com",
    "release-assets.githubusercontent.com",
    "objects.githubusercontent.com",
];

pub const HIDDEN_ENGINE_FILES: &[&str] = &[
    "xinput1_4.dll",
    "plugins/vise-luau.asi",
    "vise-luau.asi",
    "ViceHook.dll",
    "vise_core.dll",
    "vise-bundle.json",
    "vise.ini",
    "profiles/1.0.2.1.json",
    "profiles/natives.1.0.2.1.json",
];

const HOST_RUNTIME_FILES: &[&str] = &[
    "ViceHook.dll",
    "vise_core.dll",
    "vise-bundle.json",
    "profiles/1.0.2.1.json",
    "profiles/natives.1.0.2.1.json",
];

const HOST_SEED_FILES: &[&str] = &["vise.ini"];

const LUAU_STDLIB_FILES: &[&str] = &[
    "scripts/lib/anim_graph.luau",
    "scripts/lib/audio.luau",
    "scripts/lib/body_prop.luau",
    "scripts/lib/debug_draw.luau",
    "scripts/lib/debug_inspect.luau",
    "scripts/lib/entity_meta.luau",
    "scripts/lib/game_ui.luau",
    "scripts/lib/game_ui_icons.luau",
    "scripts/lib/game_ui_native.luau",
    "scripts/lib/game_ui_sprites.luau",
    "scripts/lib/game_ui_styles.luau",
    "scripts/lib/list_menu_helpers.luau",
    "scripts/lib/math_helpers.luau",
    "scripts/lib/menu_bridge.luau",
    "scripts/lib/mission_flow.luau",
    "scripts/lib/npc_director.luau",
    "scripts/lib/phone_app.luau",
    "scripts/lib/prompt_helpers.luau",
    "scripts/lib/prompt_hub.luau",
    "scripts/lib/shop.luau",
    "scripts/lib/spawn_hooks.luau",
    "scripts/lib/ui_kit.luau",
    "scripts/lib/ui_kit_alert.luau",
    "scripts/lib/ui_kit_atlas.png",
    "scripts/lib/ui_kit_cards.luau",
    "scripts/lib/ui_kit_draw.luau",
    "scripts/lib/ui_kit_extras.luau",
    "scripts/lib/ui_kit_font.luau",
    "scripts/lib/ui_kit_game.luau",
    "scripts/lib/ui_kit_input.luau",
    "scripts/lib/ui_kit_look.luau",
    "scripts/lib/ui_kit_page.luau",
    "scripts/lib/ui_kit_parts.luau",
    "scripts/lib/ui_kit_pause.luau",
    "scripts/lib/ui_kit_pieces.luau",
    "scripts/lib/ui_kit_world.luau",
    "scripts/lib/vehicle_helpers.luau",
    "scripts/lib/vise_helpers.luau",
    "scripts/lib/vise_test.luau",
    "scripts/lib/world_helpers.luau",
    "scripts/lib/world_nav.luau",
];

const BUNDLED_VISE_DUPLICATES: &[&str] = &[
    "ViceHook.dll",
    "vise_core.dll",
    "xinput1_4.dll",
    "plugins/vise-luau.asi",
    "vise-luau.asi",
    "plugins/vise-menu.asi",
    "vise-menu.asi",
    "plugins/vise-mnk.asi",
    "vise-mnk.asi",
    "plugins/vise-vfs.asi",
    "vise-vfs.asi",
];

const PRESERVED_USER_CONFIGS: &[&str] = &[
    "MangoMenu/settings.ini",
    "MangoMenu/vehicles.txt",
    "MangoMenu/peds.txt",
    "MangoMenu/locations.txt",
    "vise-menu-settings.json",
    "plugins/vise-menu-settings.json",
    "NativeQuit.ini",
    "modmee.ini",
];

const SKIP_TOP_DIRS: &[&str] = &[
    "docs",
    "source",
    "tests",
    "research",
    "tools",
    "licenses",
];

const SKIP_EXTENSIONS: &[&str] = &["exe", "cmd", "ps1", "bat", "sh", "pdb", "md"];

const SKIP_DOC_PREFIXES: &[&str] = &[
    "readme",
    "license",
    "notice",
    "changelog",
    "third-party",
    "install",
    "research",
];

type Reply<T> = std::result::Result<T, String>;

fn reply<T>(result: Result<T>) -> Reply<T> {
    result.map_err(|error| format!("{error:#}"))
}

fn default_schema_version() -> u32 {
    1
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CatalogManifest {
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    #[serde(default)]
    pub min_launcher_version: Option<String>,
    pub generated_at: String,
    pub catalog_version: String,
    pub mods: Vec<CatalogModEntry>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CatalogModEntry {
    pub id: String,
    pub file_name: String,
    pub layout: String,
    #[serde(default)]
    pub strip_prefix: String,
    pub category: String,
    pub version: String,
    pub author: String,
    pub license: String,
    pub source_url: String,
    pub delivery: String,
    pub download_url: String,
    pub sha256: String,
    pub size_bytes: u64,
    #[serde(default)]
    pub requires_engines: Vec<String>,
    #[serde(default)]
    pub exclusive_group: Option<String>,
    pub hotkey_en: String,
    pub hotkey_ar: String,
    pub arabic_status: String,
    pub name_en: String,
    pub name_ar: String,
    pub desc_en: String,
    pub desc_ar: String,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CatalogState {
    #[serde(default)]
    pub installed: BTreeMap<String, InstalledCatalogMod>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InstalledCatalogMod {
    pub version: String,
    pub enabled: bool,
    pub files: Vec<String>,
    #[serde(default)]
    pub requires_engines: Vec<String>,
    #[serde(default)]
    pub exclusive_group: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CatalogModView {
    #[serde(flatten)]
    pub entry: CatalogModEntry,
    pub installed: bool,
    pub enabled: bool,
    pub installed_version: Option<String>,
    pub update_available: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CatalogSnapshot {
    pub catalog_version: String,
    pub source: String,
    pub warning: Option<String>,
    pub mods: Vec<CatalogModView>,
    pub active_engines: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProgressPayload {
    pub id: String,
    pub downloaded: u64,
    pub total: u64,
    pub phase: &'static str,
}

struct CatalogLoadResult {
    manifest: CatalogManifest,
    source: String,
    warning: Option<String>,
}

static LAST_REMOTE_MANIFEST: OnceLock<Mutex<Option<CatalogManifest>>> = OnceLock::new();

fn cache_remote_manifest(manifest: &CatalogManifest) {
    let slot = LAST_REMOTE_MANIFEST.get_or_init(|| Mutex::new(None));
    let mut guard = slot.lock().unwrap_or_else(|p| p.into_inner());
    *guard = Some(manifest.clone());
}

fn cached_remote_manifest() -> Option<CatalogManifest> {
    let slot = LAST_REMOTE_MANIFEST.get_or_init(|| Mutex::new(None));
    slot.lock().unwrap_or_else(|p| p.into_inner()).clone()
}

pub fn validate_catalog_id(id: &str) -> Result<()> {
    ensure!(
        !id.is_empty()
            && id.len() <= 80
            && id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'),
        "Invalid catalog mod id: '{id}'"
    );
    Ok(())
}

pub fn is_hidden_engine(name: &str) -> bool {
    let norm = normalize_rel(name.trim());
    let lower = norm.to_ascii_lowercase();
    if HIDDEN_ENGINE_FILES
        .iter()
        .any(|engine| engine.eq_ignore_ascii_case(&norm))
    {
        return true;
    }
    if lower.starts_with("scripts/lib/") {
        return true;
    }
    if lower.starts_with("profiles/") && lower.ends_with(".json") {
        return true;
    }
    false
}

fn is_loopback_host(host: &str) -> bool {
    host.eq_ignore_ascii_case("127.0.0.1") || host.eq_ignore_ascii_case("localhost")
}

fn validate_download_url(raw: &str, allow_loopback: bool) -> Result<reqwest::Url> {
    let url = reqwest::Url::parse(raw).with_context(|| format!("Invalid download URL: {raw}"))?;
    ensure!(
        url.username().is_empty() && url.password().is_none(),
        "Download URL must not contain credentials"
    );
    let host = url
        .host_str()
        .context("Download URL is missing a host")?;

    match url.scheme() {
        "https" => {
            ensure!(
                ALLOWLIST_HOSTS
                    .iter()
                    .any(|allowed| allowed.eq_ignore_ascii_case(host)),
                "Download host is not allowlisted: {host}"
            );
            Ok(url)
        }
        "http" if allow_loopback && is_loopback_host(host) => Ok(url),
        scheme => bail!("Disallowed download URL scheme '{scheme}' for host '{host}'"),
    }
}

fn decode_hex_exact(hex_str: &str, expected_len: usize) -> Result<Vec<u8>> {
    let trimmed = hex_str.trim();
    ensure!(
        trimmed.len() == expected_len * 2 && trimmed.bytes().all(|b| b.is_ascii_hexdigit()),
        "Invalid hex string (expected {} hex chars)",
        expected_len * 2
    );
    (0..trimmed.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&trimmed[i..i + 2], 16).map_err(|e| anyhow!("{e}")))
        .collect()
}

fn bytes_to_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn validate_manifest_entries(
    manifest: &CatalogManifest,
    allow_loopback: bool,
    require_v2: bool,
) -> Result<()> {
    if require_v2 {
        ensure!(
            manifest.schema_version == 2,
            "Unsupported catalog schemaVersion {} (expected 2)",
            manifest.schema_version
        );
        let min_ver = manifest
            .min_launcher_version
            .as_deref()
            .map(str::trim)
            .unwrap_or("");
        ensure!(
            !min_ver.is_empty(),
            "Catalog v2 manifest must specify a non-empty minLauncherVersion"
        );
    }
    for entry in &manifest.mods {
        if entry.delivery == "direct" {
            let _ = decode_hex_exact(&entry.sha256, 32)
                .with_context(|| format!("Invalid sha256 for catalog mod '{}'", entry.id))?;
            let _ = validate_download_url(&entry.download_url, allow_loopback)
                .with_context(|| format!("Invalid downloadUrl for catalog mod '{}'", entry.id))?;
        }
    }
    Ok(())
}

pub fn verify_manifest_ed25519(
    raw_json: &[u8],
    sig_hex: &str,
    pub_key: &[u8; 32],
) -> Result<CatalogManifest> {
    verify_manifest_ed25519_inner(raw_json, sig_hex, pub_key, false)
}

fn verify_manifest_ed25519_inner(
    raw_json: &[u8],
    sig_hex: &str,
    pub_key: &[u8; 32],
    allow_loopback: bool,
) -> Result<CatalogManifest> {
    use ring::signature::{ED25519, UnparsedPublicKey};

    let sig_bytes = decode_hex_exact(sig_hex, 64)
        .context("Catalog Ed25519 signature must be 128 hex characters")?;
    UnparsedPublicKey::new(&ED25519, pub_key.as_slice())
        .verify(raw_json, &sig_bytes)
        .map_err(|_| anyhow!("Catalog Ed25519 signature verification failed"))?;

    let manifest: CatalogManifest =
        serde_json::from_slice(raw_json).context("Parsing verified catalog manifest JSON")?;
    validate_manifest_entries(&manifest, allow_loopback, true)?;
    Ok(manifest)
}

fn load_seed_manifest() -> Result<CatalogManifest> {
    let manifest: CatalogManifest =
        serde_json::from_str(SEED_CATALOG_JSON).context("Parsing embedded seed mod catalog")?;
    validate_manifest_entries(&manifest, false, false)?;
    Ok(manifest)
}

fn redirect_policy(allow_loopback: bool) -> Policy {
    Policy::custom(move |attempt| {
        if attempt.previous().len() >= 10 {
            return attempt.error(io::Error::new(
                ErrorKind::Other,
                "Too many HTTP redirects",
            ));
        }
        match validate_download_url(attempt.url().as_str(), allow_loopback) {
            Ok(_) => attempt.follow(),
            Err(err) => attempt.error(io::Error::new(
                ErrorKind::PermissionDenied,
                format!("{err:#}"),
            )),
        }
    })
}

fn build_http_client(timeout_secs: u64, allow_loopback: bool) -> Result<Client> {
    Client::builder()
        .timeout(Duration::from_secs(timeout_secs))
        .redirect(redirect_policy(allow_loopback))
        .build()
        .context("Building HTTP client for mod catalog")
}

fn fetch_remote_manifest(
    manifest_url: &str,
    sig_url: &str,
    allow_loopback: bool,
) -> Result<CatalogManifest> {
    let parsed_manifest = validate_download_url(manifest_url, allow_loopback)?;
    let parsed_sig = validate_download_url(sig_url, allow_loopback)?;
    let client = build_http_client(15, allow_loopback)?;

    let json_bytes = client
        .get(parsed_manifest)
        .send()
        .context("Fetching remote mod catalog")?
        .error_for_status()
        .context("Remote mod catalog returned error status")?
        .bytes()
        .context("Reading remote mod catalog body")?;
    let sig_text = client
        .get(parsed_sig)
        .send()
        .context("Fetching remote mod catalog signature")?
        .error_for_status()
        .context("Remote mod catalog signature returned error status")?
        .text()
        .context("Reading remote mod catalog signature")?;

    verify_manifest_ed25519_inner(
        &json_bytes,
        &sig_text,
        crate::updater::UPDATE_PUBLIC_KEY,
        allow_loopback,
    )
}

fn load_catalog(force_refresh: bool) -> Result<CatalogLoadResult> {
    let test_url = std::env::var("DUKKAN_TEST_CATALOG_URL").ok();
    if let Some(raw_test_url) = test_url.as_deref() {
        if let Ok(parsed) = validate_download_url(raw_test_url, true) {
            if parsed.scheme() == "http" {
                let sig_url = format!("{raw_test_url}.sig");
                match fetch_remote_manifest(raw_test_url, &sig_url, true) {
                    Ok(manifest) => {
                        return Ok(CatalogLoadResult {
                            manifest,
                            source: "remote".into(),
                            warning: None,
                        });
                    }
                    Err(err) => {
                        let manifest = load_seed_manifest()?;
                        return Ok(CatalogLoadResult {
                            manifest,
                            source: "embedded".into(),
                            warning: Some(format!(
                                "Using offline catalog (test feed failed: {err:#})"
                            )),
                        });
                    }
                }
            }
        }
    }

    if force_refresh {
        match fetch_remote_manifest(REMOTE_CATALOG_URL, REMOTE_CATALOG_SIG_URL, false) {
            Ok(manifest) => {
                cache_remote_manifest(&manifest);
                return Ok(CatalogLoadResult {
                    manifest,
                    source: "remote".into(),
                    warning: None,
                });
            }
            Err(err) => {
                let manifest = load_seed_manifest()?;
                return Ok(CatalogLoadResult {
                    manifest,
                    source: "embedded".into(),
                    warning: Some(format!("Using offline catalog ({err:#})")),
                });
            }
        }
    }

    if let Some(cached) = cached_remote_manifest() {
        return Ok(CatalogLoadResult {
            manifest: cached,
            source: "remote".into(),
            warning: None,
        });
    }

    Ok(CatalogLoadResult {
        manifest: load_seed_manifest()?,
        source: "embedded".into(),
        warning: None,
    })
}

fn resolve_catalog_mods_dir(mods_dir: &Path) -> PathBuf {
    let is_mods_dir = mods_dir
        .file_name()
        .is_some_and(|name| name.eq_ignore_ascii_case("mods"));
    if is_mods_dir {
        if let Some(port_root) = mods_dir.parent() {
            let vault_dir = port_root.join(MODS_VAULT_DIR_NAME);
            if vault_dir.join(MIGRATED_V3_ISOLATION_MARKER).exists() {
                return vault_dir;
            }
        }
    }
    mods_dir.to_path_buf()
}

fn state_path(mods_dir: &Path) -> PathBuf {
    resolve_catalog_mods_dir(mods_dir).join(CATALOG_STATE_FILE)
}

fn read_state(mods_dir: &Path) -> CatalogState {
    let path = state_path(mods_dir);
    let Ok(bytes) = fs::read(&path) else {
        return CatalogState::default();
    };
    serde_json::from_slice(&bytes).unwrap_or_default()
}

fn write_state(mods_dir: &Path, state: &CatalogState) -> Result<()> {
    let data = serde_json::to_vec_pretty(state).context("Serializing catalog state")?;
    settings::atomic_write(&state_path(mods_dir), &data)
}

fn copy_file_atomic(src: &Path, dst: &Path) -> io::Result<()> {
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp_name = format!(
        "{}.part",
        dst.file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "file".into())
    );
    let tmp = dst.with_file_name(tmp_name);
    fs::copy(src, &tmp)?;
    if let Err(err) = fs::rename(&tmp, dst) {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    Ok(())
}

fn move_file_replace(src: &Path, dst: &Path) -> io::Result<()> {
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent)?;
    }
    if dst.is_file() {
        fs::remove_file(dst)?;
    }
    if fs::rename(src, dst).is_ok() {
        return Ok(());
    }
    copy_file_atomic(src, dst)?;
    fs::remove_file(src)
}

fn prune_empty_parents(path: &Path, stop_at: &Path) {
    let mut cur = path.parent();
    while let Some(dir) = cur {
        if dir == stop_at || !dir.starts_with(stop_at) {
            break;
        }
        if dir
            .file_name()
            .is_some_and(|n| n.eq_ignore_ascii_case("scripts"))
        {
            break;
        }
        if fs::remove_dir(dir).is_err() {
            break;
        }
        cur = dir.parent();
    }
}

fn has_active_luau_scripts(dir: &Path) -> bool {
    let Ok(entries) = fs::read_dir(dir) else {
        return false;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if path
                .file_name()
                .is_some_and(|n| n.eq_ignore_ascii_case("lib"))
                && dir
                    .file_name()
                    .is_some_and(|n| n.eq_ignore_ascii_case("scripts"))
            {
                continue;
            }
            if has_active_luau_scripts(&path) {
                return true;
            }
        } else if path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("luau"))
        {
            return true;
        }
    }
    false
}

fn has_active_non_engine_plugin(mods_dir: &Path) -> bool {
    for (dir, prefix) in [(mods_dir.to_path_buf(), ""), (mods_dir.join("plugins"), "plugins/")] {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let Some(ext) = path.extension() else {
                continue;
            };
            if !ext.eq_ignore_ascii_case("asi") && !ext.eq_ignore_ascii_case("dll") {
                continue;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            let rel = if prefix.is_empty() {
                name.clone()
            } else {
                format!("{prefix}{name}")
            };
            if !is_hidden_engine(&rel) && !larp_modman::is_arabic_managed(&name) {
                return true;
            }
        }
    }
    false
}

fn strip_inline_ini_comment(value: &str) -> &str {
    let mut end = value.len();
    for (idx, ch) in value.char_indices() {
        if ch == ';' || ch == '#' {
            end = idx;
            break;
        }
    }
    value[..end].trim()
}

fn set_luau_watch_enabled(ini_path: &Path, enabled: bool) -> Result<()> {
    let raw = if ini_path.is_file() {
        fs::read_to_string(ini_path)
            .with_context(|| format!("Reading {}", ini_path.display()))?
    } else if enabled {
        String::new()
    } else {
        return Ok(());
    };
    let (has_bom, existing) = match raw.strip_prefix('\u{feff}') {
        Some(rest) => (true, rest),
        None => (false, raw.as_str()),
    };
    let line_ending = if existing.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    let target_str = if enabled { "true" } else { "false" };
    let mut in_vise = false;
    let mut found = false;
    let mut changed = false;
    let mut out = Vec::new();
    for line in existing.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            in_vise = trimmed.eq_ignore_ascii_case("[vise]");
            out.push(line.to_owned());
            continue;
        }
        if in_vise && !trimmed.starts_with(';') && !trimmed.starts_with('#') {
            if let Some((k, v)) = trimmed.split_once('=') {
                if k.trim().eq_ignore_ascii_case("enable_luau_watch") {
                    found = true;
                    let clean_val = strip_inline_ini_comment(v);
                    let already_matches = if enabled {
                        clean_val.eq_ignore_ascii_case("true") || clean_val == "1"
                    } else {
                        clean_val.eq_ignore_ascii_case("false") || clean_val == "0"
                    };
                    if already_matches {
                        out.push(line.to_owned());
                    } else {
                        out.push(format!("enable_luau_watch = {target_str}"));
                        changed = true;
                    }
                    continue;
                }
            }
        }
        out.push(line.to_owned());
    }
    if !found && enabled {
        let mut inserted = false;
        let mut with_key = Vec::with_capacity(out.len() + 2);
        for line in out {
            let is_vise = line.trim().eq_ignore_ascii_case("[vise]");
            with_key.push(line);
            if is_vise && !inserted {
                with_key.push(format!("enable_luau_watch = {target_str}"));
                inserted = true;
            }
        }
        if !inserted {
            with_key.push("[vise]".to_owned());
            with_key.push(format!("enable_luau_watch = {target_str}"));
        }
        out = with_key;
        changed = true;
    }
    if changed {
        let mut body = String::new();
        if has_bom {
            body.push('\u{feff}');
        }
        body.push_str(&out.join(line_ending));
        body.push_str(line_ending);
        settings::atomic_write(ini_path, body.as_bytes()).with_context(|| {
            format!("Setting enable_luau_watch = {target_str} in vise.ini")
        })?;
    }
    Ok(())
}

#[cfg(test)]
fn ensure_luau_watch_enabled(ini_path: &Path) -> Result<()> {
    set_luau_watch_enabled(ini_path, true)
}

#[cfg(test)]
fn copy_profile_jsons_missing(src_dir: &Path, dst_dir: &Path) -> io::Result<()> {
    if !src_dir.is_dir() {
        return Ok(());
    }
    for entry in fs::read_dir(src_dir)? {
        let entry = entry?;
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let is_json = path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("json"));
        if !is_json {
            continue;
        }
        let Some(name) = path.file_name() else {
            continue;
        };
        let dst = dst_dir.join(name);
        if !dst.is_file() {
            copy_file_atomic(&path, &dst)?;
        }
    }
    Ok(())
}

/// Ensures `vise_core.dll` host runtime files, `profiles/*.json`, and seed `vise.ini` are staged.
/// Never overwrites an existing user-customized `vise.ini`.
#[cfg(test)]
pub(crate) fn ensure_vise_core_files(mods_dir: &Path, presets_dir: &Path) -> io::Result<()> {
    let master_host = presets_dir.join("companions").join("vise-host");
    let stash_host = mods_dir.join(COMPANIONS_STASH_DIR);

    let xinput_active = mods_dir.join("xinput1_4.dll");
    if !xinput_active.is_file() {
        let xinput_stashed = mods_dir
            .join(larp_modman::DISABLED_DIR)
            .join("xinput1_4.dll");
        let xinput_preset = presets_dir.join("xinput1_4.dll");
        if xinput_stashed.is_file() {
            move_file_replace(&xinput_stashed, &xinput_active)?;
        } else if xinput_preset.is_file() {
            copy_file_atomic(&xinput_preset, &xinput_active)?;
        }
    }

    for rel in HOST_RUNTIME_FILES {
        let active = mods_dir.join(rel);
        if active.is_file() {
            continue;
        }
        let stashed = stash_host.join(rel);
        let preset = master_host.join(rel);
        if stashed.is_file() {
            move_file_replace(&stashed, &active)?;
        } else if preset.is_file() {
            copy_file_atomic(&preset, &active)?;
        }
    }

    // Stage all profiles/*.json from stash or master preset so 1.0.2.1.json / natives.1.0.2.1.json
    // (and any future profile files) are always present when vise_core.dll is active.
    copy_profile_jsons_missing(&stash_host.join("profiles"), &mods_dir.join("profiles"))?;
    copy_profile_jsons_missing(&master_host.join("profiles"), &mods_dir.join("profiles"))?;

    // Never overwrite an existing user-customized vise.ini.
    for rel in HOST_SEED_FILES {
        let active = mods_dir.join(rel);
        if active.is_file() {
            continue;
        }
        let preset = master_host.join(rel);
        if preset.is_file() {
            copy_file_atomic(&preset, &active)?;
        }
    }
    Ok(())
}

/// Removes `vise_core.dll` host runtime files and `profiles/*.json` while preserving `vise.ini`.
#[cfg(test)]
pub(crate) fn remove_vise_core_files(mods_dir: &Path) -> io::Result<()> {
    let xinput_active = mods_dir.join("xinput1_4.dll");
    if xinput_active.is_file() {
        fs::remove_file(&xinput_active)?;
    }
    for rel in HOST_RUNTIME_FILES {
        let active = mods_dir.join(rel);
        if active.is_file() {
            fs::remove_file(&active)?;
            prune_empty_parents(&active, mods_dir);
        }
    }
    let profiles_dir = mods_dir.join("profiles");
    if profiles_dir.is_dir() {
        for entry in fs::read_dir(&profiles_dir)? {
            let entry = entry?;
            let path = entry.path();
            if path.is_file()
                && path
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("json"))
            {
                fs::remove_file(&path)?;
            }
        }
        let _ = fs::remove_dir(&profiles_dir);
    }
    // Intentionally preserve vise.ini so user settings survive disable/uninstall.
    Ok(())
}

fn move_file_non_destructive(src: &Path, dst: &Path) -> io::Result<()> {
    if !dst.exists() {
        return move_file_replace(src, dst);
    }
    let stem = dst
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "file".into());
    let ext = dst
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy()))
        .unwrap_or_default();
    let parent = dst.parent().unwrap_or_else(|| Path::new("."));
    for idx in 1..=999u32 {
        let candidate = parent.join(format!("{stem}.{idx}{ext}"));
        if !candidate.exists() {
            return move_file_replace(src, &candidate);
        }
    }
    Ok(())
}

/// Non-destructively moves retired/dropped mods into `mods/disabled/retired-v3/` on upgrade.
/// Never deletes user files.
fn is_safe_catalog_rel_path(rel: &str) -> bool {
    if rel.is_empty() || rel.starts_with('/') || rel.starts_with('\\') {
        return false;
    }
    let p = Path::new(rel);
    if p.is_absolute() {
        return false;
    }
    let mut has_component = false;
    for comp in p.components() {
        match comp {
            std::path::Component::Normal(_) => has_component = true,
            _ => return false,
        }
    }
    has_component
}

pub(crate) fn quarantine_retired_v3_mods(mods_dir: &Path) -> Result<Vec<String>> {
    let mods_dir = resolve_catalog_mods_dir(mods_dir);
    let mods_dir = mods_dir.as_path();
    let quarantine_root = mods_dir.join(RETIRED_V3_DIR);
    let mut moved: Vec<String> = Vec::new();

    if state_path(mods_dir).is_file() {
        let mut state = read_state(mods_dir);
        let retired_ids: Vec<String> = state
            .installed
            .keys()
            .filter(|id| {
                RETIRED_V3_CATALOG_IDS
                    .iter()
                    .any(|r| r.eq_ignore_ascii_case(id))
            })
            .cloned()
            .collect();
        if !retired_ids.is_empty() {
            for id in &retired_ids {
                if let Some(rec) = state.installed.remove(id) {
                    let stash_root = mods_dir.join(CATALOG_STASH_DIR).join(id);
                    for rel in &rec.files {
                        if !is_safe_catalog_rel_path(rel) {
                            eprintln!(
                                "Skipping unsafe path '{rel}' while quarantining retired catalog mod '{id}'"
                            );
                            continue;
                        }
                        let dst = quarantine_root.join(id).join(rel);
                        let active = mods_dir.join(rel);
                        if active.is_file() {
                            move_file_non_destructive(&active, &dst)
                                .with_context(|| format!("Quarantining '{rel}'"))?;
                            prune_empty_parents(&active, mods_dir);
                            moved.push(rel.clone());
                        }
                        let stashed = stash_root.join(rel);
                        if stashed.is_file() {
                            move_file_non_destructive(&stashed, &dst)
                                .with_context(|| format!("Quarantining stashed '{rel}'"))?;
                            prune_empty_parents(&stashed, &mods_dir.join(CATALOG_STASH_DIR));
                            moved.push(rel.clone());
                        }
                    }
                    let _ = fs::remove_dir(&stash_root);
                }
            }
            write_state(mods_dir, &state)?;
        }
    }

    for rel in RETIRED_V3_FILES {
        let active = mods_dir.join(rel);
        if active.is_file() {
            let dst = quarantine_root.join(rel);
            move_file_non_destructive(&active, &dst)
                .with_context(|| format!("Quarantining retired file '{rel}'"))?;
            prune_empty_parents(&active, mods_dir);
            moved.push((*rel).to_owned());
        }
    }

    Ok(moved)
}

fn ensure_native_quit_no_update_check(ini_path: &Path) -> Result<()> {
    if !ini_path.is_file() {
        return Ok(());
    }
    let raw = fs::read_to_string(ini_path)
        .with_context(|| format!("Reading {}", ini_path.display()))?;
    let (has_bom, existing) = match raw.strip_prefix('\u{feff}') {
        Some(rest) => (true, rest),
        None => (false, raw.as_str()),
    };
    let line_ending = if existing.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    let mut found = false;
    let mut changed = false;
    let mut out = Vec::new();
    for line in existing.lines() {
        let trimmed = line.trim();
        if !trimmed.starts_with(';') && !trimmed.starts_with('#') {
            if let Some((k, v)) = trimmed.split_once('=') {
                if k.trim().eq_ignore_ascii_case("check_updates") {
                    found = true;
                    let clean_val = strip_inline_ini_comment(v);
                    if clean_val.eq_ignore_ascii_case("false") || clean_val == "0" {
                        out.push(line.to_owned());
                    } else {
                        out.push("check_updates = false".to_owned());
                        changed = true;
                    }
                    continue;
                }
            }
        }
        out.push(line.to_owned());
    }
    if !found {
        out.push("check_updates = false".to_owned());
        changed = true;
    }
    if changed {
        let mut body = String::new();
        if has_bom {
            body.push('\u{feff}');
        }
        body.push_str(&out.join(line_ending));
        body.push_str(line_ending);
        settings::atomic_write(ini_path, body.as_bytes())
            .context("Disabling check_updates in NativeQuit.ini")?;
    }
    Ok(())
}

enum EngineRollbackAction {
    RemoveCopied(PathBuf),
    MoveBack { from: PathBuf, to: PathBuf },
}

fn rollback_engine_actions(mods_dir: &Path, actions: Vec<EngineRollbackAction>) {
    for action in actions.into_iter().rev() {
        match action {
            EngineRollbackAction::RemoveCopied(path) => {
                let _ = fs::remove_file(&path);
                prune_empty_parents(&path, mods_dir);
            }
            EngineRollbackAction::MoveBack { from, to } => {
                let _ = move_file_replace(&from, &to);
                prune_empty_parents(&from, mods_dir);
            }
        }
    }
}

pub(crate) fn reconcile_engines(mods_dir: &Path, presets_dir: &Path) -> Result<Vec<String>> {
    let state = read_state(mods_dir);
    let any_enabled_catalog = state.installed.values().any(|m| m.enabled);
    let catalog_needs_luau = state.installed.values().any(|m| {
        m.enabled
            && m.requires_engines
                .iter()
                .any(|e| e.eq_ignore_ascii_case("vise-luau"))
    });
    let active_luau = has_active_luau_scripts(&mods_dir.join("scripts"));
    let active_plugin = has_active_non_engine_plugin(mods_dir);

    let all_off = larp_modman::is_all_off(mods_dir);
    let need_luau = !all_off && (active_luau || catalog_needs_luau);
    let need_host =
        !all_off && (active_plugin || active_luau || any_enabled_catalog || need_luau);

    let master_host = presets_dir.join("companions").join("vise-host");
    let stash_host = mods_dir.join(COMPANIONS_STASH_DIR);
    let mut active_engines = Vec::new();
    let mut rollback: Vec<EngineRollbackAction> = Vec::new();

    let result = (|| -> Result<()> {
        if need_host {
            let xinput_active = mods_dir.join("xinput1_4.dll");
            if !xinput_active.is_file() {
                let xinput_stashed = mods_dir
                    .join(larp_modman::DISABLED_DIR)
                    .join("xinput1_4.dll");
                let xinput_preset = presets_dir.join("xinput1_4.dll");
                if xinput_stashed.is_file() {
                    move_file_replace(&xinput_stashed, &xinput_active)
                        .context("Restoring xinput1_4.dll")?;
                    rollback.push(EngineRollbackAction::MoveBack {
                        from: xinput_active,
                        to: xinput_stashed,
                    });
                } else if xinput_preset.is_file() {
                    copy_file_atomic(&xinput_preset, &xinput_active)
                        .context("Copying xinput1_4.dll")?;
                    rollback.push(EngineRollbackAction::RemoveCopied(xinput_active));
                }
            }
            for rel in HOST_RUNTIME_FILES {
                let active = mods_dir.join(rel);
                if active.is_file() {
                    continue;
                }
                let stashed = stash_host.join(rel);
                let preset = master_host.join(rel);
                if stashed.is_file() {
                    move_file_replace(&stashed, &active)
                        .with_context(|| format!("Restoring {rel}"))?;
                    rollback.push(EngineRollbackAction::MoveBack {
                        from: active,
                        to: stashed,
                    });
                } else if preset.is_file() {
                    copy_file_atomic(&preset, &active)
                        .with_context(|| format!("Copying {rel}"))?;
                    rollback.push(EngineRollbackAction::RemoveCopied(active));
                }
            }
            if let Ok(entries) = fs::read_dir(master_host.join("profiles")) {
                for entry in entries.flatten() {
                    let preset = entry.path();
                    if !preset.is_file()
                        || !preset
                            .extension()
                            .is_some_and(|e| e.eq_ignore_ascii_case("json"))
                    {
                        continue;
                    }
                    let Some(name) = preset.file_name().and_then(|n| n.to_str()) else {
                        continue;
                    };
                    let rel = format!("profiles/{name}");
                    let active = mods_dir.join(&rel);
                    if active.is_file() {
                        continue;
                    }
                    let stashed = stash_host.join(&rel);
                    if stashed.is_file() {
                        move_file_replace(&stashed, &active)
                            .with_context(|| format!("Restoring {rel}"))?;
                        rollback.push(EngineRollbackAction::MoveBack {
                            from: active,
                            to: stashed,
                        });
                    } else {
                        copy_file_atomic(&preset, &active)
                            .with_context(|| format!("Copying {rel}"))?;
                        rollback.push(EngineRollbackAction::RemoveCopied(active));
                    }
                }
            }
            for rel in HOST_SEED_FILES {
                let active = mods_dir.join(rel);
                if active.is_file() {
                    continue;
                }
                let preset = master_host.join(rel);
                if preset.is_file() {
                    copy_file_atomic(&preset, &active)
                        .with_context(|| format!("Seeding {rel}"))?;
                    rollback.push(EngineRollbackAction::RemoveCopied(active));
                }
            }
            active_engines.push("vise-host".to_owned());
            if mods_dir.join("ViceHook.dll").is_file() && vise_uses_plugins_dir(mods_dir) {
                let mut state_mut = state.clone();
                if relocate_root_asi_to_plugins(mods_dir, &mut state_mut)? {
                    write_state(mods_dir, &state_mut)?;
                }
            }
        } else {
            let xinput_active = mods_dir.join("xinput1_4.dll");
            if xinput_active.is_file() {
                let xinput_stashed = mods_dir
                    .join(larp_modman::DISABLED_DIR)
                    .join("xinput1_4.dll");
                move_file_replace(&xinput_active, &xinput_stashed)
                    .context("Stashing xinput1_4.dll")?;
                rollback.push(EngineRollbackAction::MoveBack {
                    from: xinput_stashed,
                    to: xinput_active,
                });
            }
            for rel in HOST_RUNTIME_FILES {
                let active = mods_dir.join(rel);
                if active.is_file() {
                    let stashed = stash_host.join(rel);
                    move_file_replace(&active, &stashed)
                        .with_context(|| format!("Stashing {rel}"))?;
                    rollback.push(EngineRollbackAction::MoveBack {
                        from: stashed,
                        to: active.clone(),
                    });
                    prune_empty_parents(&active, mods_dir);
                }
            }
        }

        let luau_rel = "plugins/vise-luau.asi";
        let luau_active = mods_dir.join(luau_rel);
        let luau_stashed = stash_host.join(luau_rel);
        let luau_preset = master_host.join(luau_rel);
        let luau_legacy_preset = master_host.join("vise-luau.asi");
        if need_luau {
            if !luau_active.is_file() {
                if luau_stashed.is_file() {
                    move_file_replace(&luau_stashed, &luau_active)
                        .context("Restoring plugins/vise-luau.asi")?;
                    rollback.push(EngineRollbackAction::MoveBack {
                        from: luau_active.clone(),
                        to: luau_stashed.clone(),
                    });
                } else if luau_preset.is_file() {
                    copy_file_atomic(&luau_preset, &luau_active)
                        .context("Copying plugins/vise-luau.asi")?;
                    rollback.push(EngineRollbackAction::RemoveCopied(luau_active.clone()));
                } else if luau_legacy_preset.is_file() {
                    copy_file_atomic(&luau_legacy_preset, &luau_active)
                        .context("Copying vise-luau.asi into plugins/")?;
                    rollback.push(EngineRollbackAction::RemoveCopied(luau_active.clone()));
                }
            }
            for rel in LUAU_STDLIB_FILES {
                let active = mods_dir.join(rel);
                if active.is_file() {
                    continue;
                }
                let stashed = stash_host.join(rel);
                let preset = master_host.join(rel);
                if stashed.is_file() {
                    move_file_replace(&stashed, &active)
                        .with_context(|| format!("Restoring {rel}"))?;
                    rollback.push(EngineRollbackAction::MoveBack {
                        from: active,
                        to: stashed,
                    });
                } else if preset.is_file() {
                    copy_file_atomic(&preset, &active)
                        .with_context(|| format!("Copying {rel}"))?;
                    rollback.push(EngineRollbackAction::RemoveCopied(active));
                }
            }
            set_luau_watch_enabled(&mods_dir.join("vise.ini"), true)?;
            active_engines.push("vise-luau".to_owned());
        } else {
            if luau_active.is_file() {
                move_file_replace(&luau_active, &luau_stashed)
                    .context("Stashing plugins/vise-luau.asi")?;
                rollback.push(EngineRollbackAction::MoveBack {
                    from: luau_stashed,
                    to: luau_active.clone(),
                });
                prune_empty_parents(&luau_active, mods_dir);
            }
            for rel in LUAU_STDLIB_FILES {
                let active = mods_dir.join(rel);
                if active.is_file() {
                    let stashed = stash_host.join(rel);
                    move_file_replace(&active, &stashed)
                        .with_context(|| format!("Stashing {rel}"))?;
                    rollback.push(EngineRollbackAction::MoveBack {
                        from: stashed,
                        to: active.clone(),
                    });
                    prune_empty_parents(&active, mods_dir);
                }
            }
            set_luau_watch_enabled(&mods_dir.join("vise.ini"), false)?;
        }
        Ok(())
    })();

    if let Err(err) = result {
        rollback_engine_actions(mods_dir, rollback);
        return Err(err);
    }

    Ok(active_engines)
}

fn normalize_rel(raw: &str) -> String {
    let mut s = raw.replace('\\', "/");
    while let Some(stripped) = s.strip_prefix("./") {
        s = stripped.to_owned();
    }
    s
}

fn should_skip_archive_entry(rel: &str) -> bool {
    let norm = normalize_rel(rel);
    if norm.is_empty() || norm.ends_with('/') {
        return true;
    }
    let lower = norm.to_ascii_lowercase();
    if let Some(first) = lower.split('/').next() {
        if SKIP_TOP_DIRS.contains(&first) {
            return true;
        }
    }
    let file_name = lower.rsplit('/').next().unwrap_or(&lower);
    if SKIP_DOC_PREFIXES
        .iter()
        .any(|prefix| file_name.starts_with(prefix))
    {
        return true;
    }
    if let Some((_, ext)) = file_name.rsplit_once('.') {
        if SKIP_EXTENSIONS.contains(&ext) {
            return true;
        }
        if ext == "txt" {
            let in_mango_menu =
                lower.starts_with("mangomenu/") || lower.contains("/mangomenu/");
            return !in_mango_menu;
        }
    }
    false
}

fn vise_uses_plugins_dir(mods_dir: &Path) -> bool {
    fs::read_to_string(mods_dir.join("vise.ini"))
        .map(|raw| {
            raw.lines().any(|line| {
                let trimmed = line.trim();
                if let Some((k, v)) = trimmed.split_once('=') {
                    k.trim().eq_ignore_ascii_case("plugins_dir")
                        && v.trim().trim_matches('"').eq_ignore_ascii_case("plugins")
                } else {
                    false
                }
            })
        })
        .unwrap_or(false)
}

fn is_bare_root_asi(rel: &str) -> bool {
    !rel.contains('/')
        && Path::new(rel)
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("asi"))
}

fn is_builtin_menu_asi_name(name: &str) -> bool {
    name.eq_ignore_ascii_case("MangoMenu.asi") || name.eq_ignore_ascii_case("vise-menu.asi")
}

/// When `ViceHook.dll` is present beside `vise_core.dll` with `plugins_dir = plugins`,
/// DukkanGamesEngine skips root `mods/*.asi` files assuming ViceHook loads them, while
/// VISE only scans `mods/plugins/*.asi`. Relocate non-builtin root `.asi` plugins (and
/// copy any matching root `<stem>.ini`) into `mods/plugins/`, updating `.catalog-state.json`.
fn relocate_root_asi_to_plugins(mods_dir: &Path, state: &mut CatalogState) -> Result<bool> {
    let entries = match fs::read_dir(mods_dir) {
        Ok(e) => e,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(false),
        Err(err) => return Err(err).context("Scanning mods dir for root .asi plugins"),
    };
    let plugins_dir = mods_dir.join("plugins");
    let mut moved_map: Vec<(String, String)> = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if !is_bare_root_asi(name) || is_builtin_menu_asi_name(name) || is_hidden_engine(name) {
            continue;
        }
        let dest = plugins_dir.join(name);
        if dest.is_file() {
            continue;
        }
        fs::create_dir_all(&plugins_dir).context("Creating mods/plugins directory")?;
        move_file_replace(&path, &dest)
            .with_context(|| format!("Relocating {name} to mods/plugins/"))?;
        if let Some((stem, _)) = name.rsplit_once('.') {
            let root_ini = mods_dir.join(format!("{stem}.ini"));
            let plugin_ini = plugins_dir.join(format!("{stem}.ini"));
            if root_ini.is_file() && !plugin_ini.is_file() {
                let _ = copy_file_atomic(&root_ini, &plugin_ini);
            }
        }
        moved_map.push((name.to_owned(), format!("plugins/{name}")));
    }
    if moved_map.is_empty() {
        return Ok(false);
    }
    let mut state_changed = false;
    for rec in state.installed.values_mut() {
        for f in &mut rec.files {
            if let Some((_, new_rel)) = moved_map
                .iter()
                .find(|(old_name, _)| f.eq_ignore_ascii_case(old_name))
            {
                *f = new_rel.clone();
                state_changed = true;
            }
        }
    }
    Ok(state_changed)
}

fn map_archive_dest(
    rel: &str,
    layout: &str,
    route_root_asi_to_plugins: bool,
) -> Result<Option<String>> {
    match layout {
        "root" => {
            if route_root_asi_to_plugins && is_bare_root_asi(rel) && !is_builtin_menu_asi_name(rel)
            {
                Ok(Some(format!("plugins/{rel}")))
            } else {
                Ok(Some(rel.to_owned()))
            }
        }
        "vise_tree" => {
            let lower = rel.to_ascii_lowercase();
            if lower.starts_with("plugins/") {
                if rel["plugins/".len()..].is_empty() {
                    Ok(None)
                } else {
                    Ok(Some(rel.to_owned()))
                }
            } else if lower.starts_with("scripts/") {
                Ok(Some(rel.to_owned()))
            } else if !rel.contains('/') {
                if route_root_asi_to_plugins && is_bare_root_asi(rel) {
                    return Ok(Some(format!("plugins/{rel}")));
                }
                let has_plugin_ext = Path::new(rel)
                    .extension()
                    .is_some_and(|e| {
                        e.eq_ignore_ascii_case("asi")
                            || e.eq_ignore_ascii_case("dll")
                            || e.eq_ignore_ascii_case("ini")
                    });
                if has_plugin_ext {
                    Ok(Some(rel.to_owned()))
                } else {
                    Ok(None)
                }
            } else {
                Ok(None)
            }
        }
        "vise_root_luau" => Ok(Some(format!("scripts/{rel}"))),
        other => bail!("Unsupported catalog mod layout: {other}"),
    }
}

fn is_preserved_user_config(rel: &str) -> bool {
    let norm = normalize_rel(rel);
    if PRESERVED_USER_CONFIGS
        .iter()
        .any(|cfg| cfg.eq_ignore_ascii_case(&norm))
    {
        return true;
    }
    let lower = norm.to_ascii_lowercase();
    lower.starts_with("mangomenu/locales/")
        || lower.starts_with("scripts/lib/dukkan_locale")
        || (lower.starts_with("locales/") && lower.ends_with(".json"))
}

fn is_bundled_vise_duplicate(rel: &str) -> bool {
    let norm = normalize_rel(rel);
    let base = norm.rsplit('/').next().unwrap_or(&norm);
    BUNDLED_VISE_DUPLICATES
        .iter()
        .any(|dup| dup.eq_ignore_ascii_case(&norm) || dup.eq_ignore_ascii_case(base))
}

fn write_catalog_manifest(mods_dir: &Path, id: &str, files: &[String]) -> Result<()> {
    validate_catalog_id(id)?;
    let mods_dir = resolve_catalog_mods_dir(mods_dir);
    let mods_dir = mods_dir.as_path();
    let manifest_dir = mods_dir.join(larp_modman::MANIFESTS_DIR);
    fs::create_dir_all(&manifest_dir)?;
    let path = manifest_dir.join(format!("catalog-{id}.txt"));
    let body = files.join("\n");
    settings::atomic_write(&path, body.as_bytes())
}

fn dest_touches_hidden_engine(dest_rel: &str) -> bool {
    let base = dest_rel.rsplit('/').next().unwrap_or(dest_rel);
    is_hidden_engine(dest_rel) || is_hidden_engine(base)
}

pub(crate) fn extract_catalog_artifact(
    artifact_path: &Path,
    entry: &CatalogModEntry,
    mods_dir: &Path,
) -> Result<Vec<String>> {
    validate_catalog_id(&entry.id)?;
    let mods_dir = resolve_catalog_mods_dir(mods_dir);
    let mods_dir = mods_dir.as_path();
    fs::create_dir_all(mods_dir)?;

    if entry.layout == "single_luau" {
        let validated = larp_modman::validate_archive_rel_path(&entry.file_name)
            .with_context(|| format!("Invalid single_luau filename: {}", entry.file_name))?;
        ensure!(
            validated.components().count() == 1,
            "single_luau fileName must be a bare filename"
        );
        ensure!(
            !dest_touches_hidden_engine(&entry.file_name),
            "Refusing to overwrite hidden engine file '{}'",
            entry.file_name
        );
        let rel = format!("scripts/{}", entry.file_name);
        let dst = mods_dir.join(&rel);
        let backup_path = mods_dir
            .join(DOWNLOADS_DIR)
            .join(format!("bak-{}", entry.id))
            .join(&rel);
        let had_prev = dst.is_file();
        if had_prev {
            copy_file_atomic(&dst, &backup_path).context("Backing up existing single_luau script")?;
        }
        if let Err(err) = copy_file_atomic(artifact_path, &dst) {
            if had_prev {
                let _ = move_file_replace(&backup_path, &dst);
                let _ = fs::remove_dir_all(mods_dir.join(DOWNLOADS_DIR).join(format!("bak-{}", entry.id)));
            }
            return Err(err).context("Installing single_luau script");
        }
        let installed_files = vec![rel];
        if let Err(err) = write_catalog_manifest(mods_dir, &entry.id, &installed_files) {
            if had_prev {
                let _ = move_file_replace(&backup_path, &dst);
            } else {
                let _ = fs::remove_file(&dst);
                prune_empty_parents(&dst, mods_dir);
            }
            let _ = fs::remove_dir_all(mods_dir.join(DOWNLOADS_DIR).join(format!("bak-{}", entry.id)));
            return Err(err);
        }
        if had_prev {
            let _ = fs::remove_dir_all(mods_dir.join(DOWNLOADS_DIR).join(format!("bak-{}", entry.id)));
        }
        return Ok(installed_files);
    }

    let file = File::open(artifact_path).context("Opening downloaded mod archive")?;
    let mut archive = zip::ZipArchive::new(file).context("Reading mod ZIP archive")?;
    ensure!(
        archive.len() <= MAX_ENTRIES,
        "Mod archive exceeds maximum entry count ({MAX_ENTRIES})"
    );

    let downloads_root = mods_dir.join(DOWNLOADS_DIR);
    let stage_root = downloads_root.join(format!("stage-{}", entry.id));
    let backup_root = downloads_root.join(format!("bak-{}", entry.id));
    let _ = fs::remove_dir_all(&stage_root);
    let _ = fs::remove_dir_all(&backup_root);

    let prefix = normalize_rel(&entry.strip_prefix);
    let prefix_lower = prefix.to_ascii_lowercase();
    let mut total_bytes: u64 = 0;
    let mut seen_lower: BTreeSet<String> = BTreeSet::new();
    let mut installed_files: Vec<String> = Vec::new();
    let mut staged_to_commit: Vec<String> = Vec::new();

    let route_root_asi_to_plugins = vise_uses_plugins_dir(mods_dir)
        || entry
            .requires_engines
            .iter()
            .any(|e| e.eq_ignore_ascii_case("vise-host"));
    let mut routed_asi_stems: BTreeSet<String> = BTreeSet::new();
    if route_root_asi_to_plugins {
        for i in 0..archive.len() {
            let Ok(item) = archive.by_index(i) else {
                continue;
            };
            if item.is_dir() {
                continue;
            }
            let mut rel = normalize_rel(item.name());
            if !prefix_lower.is_empty() {
                let rel_lower = rel.to_ascii_lowercase();
                if rel_lower.starts_with(&prefix_lower) {
                    rel = rel[prefix.len()..].to_owned();
                } else {
                    continue;
                }
            }
            if is_bare_root_asi(&rel) && !is_builtin_menu_asi_name(&rel) {
                if let Some((stem, _)) = rel.rsplit_once('.') {
                    routed_asi_stems.insert(stem.to_ascii_lowercase());
                }
            }
        }
    }

    let stage_res = (|| -> Result<()> {
        for i in 0..archive.len() {
            let mut item = archive
                .by_index(i)
                .with_context(|| format!("Reading archive entry #{i}"))?;
            if let Some(mode) = item.unix_mode() {
                ensure!(
                    (mode & 0o170000) != 0o120000,
                    "Mod archive contains a symlink entry"
                );
            }
            if item.is_dir() {
                continue;
            }
            let mut rel = normalize_rel(item.name());
            if rel.is_empty() || rel.ends_with('/') {
                continue;
            }
            if !prefix_lower.is_empty() {
                let rel_lower = rel.to_ascii_lowercase();
                if rel_lower.starts_with(&prefix_lower) {
                    rel = rel[prefix.len()..].to_owned();
                } else {
                    continue;
                }
            }
            if rel.is_empty() {
                continue;
            }
            let _ = larp_modman::validate_archive_rel_path(&rel)
                .with_context(|| format!("Unsafe entry in archive: {rel}"))?;

            if should_skip_archive_entry(&rel) {
                continue;
            }
            let mut dest_rel = match map_archive_dest(&rel, &entry.layout, route_root_asi_to_plugins)?
            {
                Some(d) => d,
                None => continue,
            };
            if route_root_asi_to_plugins && !rel.contains('/') {
                if let Some((stem, ext)) = rel.rsplit_once('.') {
                    if ext.eq_ignore_ascii_case("ini")
                        && routed_asi_stems.contains(&stem.to_ascii_lowercase())
                        && !(is_preserved_user_config(&rel) && mods_dir.join(&rel).exists())
                    {
                        dest_rel = format!("plugins/{rel}");
                    }
                }
            }
            let _ = larp_modman::validate_archive_rel_path(&dest_rel)
                .with_context(|| format!("Unsafe destination path: {dest_rel}"))?;
            if entry.layout == "vise_tree" && is_bundled_vise_duplicate(&dest_rel) {
                continue;
            }
            if entry.id == "modmee-editor" && dest_touches_hidden_engine(&dest_rel) {
                continue;
            }
            ensure!(
                !dest_touches_hidden_engine(&dest_rel),
                "Archive attempted to overwrite managed engine file '{dest_rel}'"
            );

            let dest_path = mods_dir.join(&dest_rel);
            if (is_preserved_user_config(&dest_rel) && dest_path.exists())
                || (is_preserved_user_config(&rel) && mods_dir.join(&rel).exists())
            {
                continue;
            }

            let key_lower = dest_rel.to_ascii_lowercase();
            let is_new_entry = seen_lower.insert(key_lower);
            if !is_new_entry {
                continue;
            }
            installed_files.push(dest_rel.clone());

            ensure!(
                item.size() <= MAX_ENTRY_BYTES,
                "Archive entry '{dest_rel}' exceeds maximum size"
            );
            let staged_path = stage_root.join(&dest_rel);
            if let Some(parent) = staged_path.parent() {
                fs::create_dir_all(parent)?;
            }
            let mut out_file = File::create(&staged_path)
                .with_context(|| format!("Staging extracted file '{dest_rel}'"))?;
            let entry_len = io::copy(&mut item.by_ref().take(MAX_ENTRY_BYTES + 1), &mut out_file)
                .with_context(|| format!("Extracting '{dest_rel}'"))?;
            out_file
                .flush()
                .with_context(|| format!("Flushing staged file '{dest_rel}'"))?;
            drop(out_file);

            ensure!(
                entry_len <= MAX_ENTRY_BYTES,
                "Archive entry '{dest_rel}' expanded beyond maximum size"
            );
            total_bytes = total_bytes
                .checked_add(entry_len)
                .context("Archive total size overflow")?;
            ensure!(
                total_bytes <= MAX_TOTAL_BYTES,
                "Mod archive exceeded total extracted size limit"
            );
            staged_to_commit.push(dest_rel);
        }

        ensure!(
            !installed_files.is_empty(),
            "No installable mod files found in archive for '{}'",
            entry.id
        );
        Ok(())
    })();

    if let Err(err) = stage_res {
        let _ = fs::remove_dir_all(&stage_root);
        let _ = fs::remove_dir_all(&backup_root);
        return Err(err);
    }

    let mut backed_up: Vec<String> = Vec::new();
    let mut created: Vec<String> = Vec::new();
    let commit_res = (|| -> Result<()> {
        for dest_rel in &staged_to_commit {
            let staged_path = stage_root.join(dest_rel);
            let dest_path = mods_dir.join(dest_rel);
            if dest_path.is_file() {
                move_file_replace(&dest_path, &backup_root.join(dest_rel))
                    .with_context(|| format!("Backing up existing '{dest_rel}'"))?;
                backed_up.push(dest_rel.clone());
            } else {
                created.push(dest_rel.clone());
            }
            move_file_replace(&staged_path, &dest_path)
                .with_context(|| format!("Committing extracted file '{dest_rel}'"))?;
        }
        write_catalog_manifest(mods_dir, &entry.id, &installed_files)?;
        Ok(())
    })();

    if let Err(err) = commit_res {
        for rel in created.iter().rev() {
            let active = mods_dir.join(rel);
            let _ = fs::remove_file(&active);
            prune_empty_parents(&active, mods_dir);
        }
        for rel in backed_up.iter().rev() {
            let _ = move_file_replace(&backup_root.join(rel), &mods_dir.join(rel));
        }
        let _ = fs::remove_dir_all(&stage_root);
        let _ = fs::remove_dir_all(&backup_root);
        return Err(err);
    }

    let _ = fs::remove_dir_all(&stage_root);
    let _ = fs::remove_dir_all(&backup_root);
    Ok(installed_files)
}

fn download_and_verify(
    url: &str,
    expected_sha256: &str,
    dest_part: &Path,
    allow_loopback: bool,
    mut on_progress: impl FnMut(u64, u64),
) -> Result<()> {
    let expected = expected_sha256.trim().to_ascii_lowercase();
    let _ = decode_hex_exact(&expected, 32)?;
    let parsed = validate_download_url(url, allow_loopback)?;

    if let Some(parent) = dest_part.parent() {
        fs::create_dir_all(parent)?;
    }

    let result = (|| -> Result<()> {
        let client = build_http_client(90, allow_loopback)?;
        let mut resp = client
            .get(parsed)
            .send()
            .with_context(|| format!("Downloading {url}"))?
            .error_for_status()
            .with_context(|| format!("Server returned error for {url}"))?;

        let total = resp.content_length().unwrap_or(0);
        ensure!(
            total <= MAX_ARCHIVE_BYTES,
            "Download exceeds maximum allowed size ({MAX_ARCHIVE_BYTES} bytes)"
        );

        let mut file = File::create(dest_part).context("Creating partial download file")?;
        let mut hasher = Sha256::new();
        let mut downloaded: u64 = 0;
        let mut buf = [0u8; 64 * 1024];

        loop {
            let n = resp.read(&mut buf).context("Reading download stream")?;
            if n == 0 {
                break;
            }
            downloaded = downloaded
                .checked_add(n as u64)
                .context("Download size overflow")?;
            ensure!(
                downloaded <= MAX_ARCHIVE_BYTES,
                "Download exceeded maximum allowed size ({MAX_ARCHIVE_BYTES} bytes)"
            );
            file.write_all(&buf[..n])
                .context("Writing partial download file")?;
            hasher.update(&buf[..n]);
            on_progress(downloaded, total);
        }
        file.flush().context("Flushing partial download file")?;
        drop(file);

        let actual = bytes_to_hex(&hasher.finalize());
        ensure!(
            actual == expected,
            "SHA-256 mismatch (expected {expected}, got {actual})"
        );
        Ok(())
    })();

    if result.is_err() {
        let _ = fs::remove_file(dest_part);
    }
    result
}

fn move_mod_files_to_state(mods_dir: &Path, id: &str, files: &[String], enable: bool) -> Result<()> {
    validate_catalog_id(id)?;
    let mods_dir = resolve_catalog_mods_dir(mods_dir);
    let mods_dir = mods_dir.as_path();
    let stash_root = mods_dir.join(CATALOG_STASH_DIR).join(id);
    for rel in files {
        let active = mods_dir.join(rel);
        let stashed = stash_root.join(rel);
        if enable {
            if stashed.is_file() {
                move_file_replace(&stashed, &active)
                    .with_context(|| format!("Enabling catalog file '{rel}'"))?;
                prune_empty_parents(&stashed, &mods_dir.join(CATALOG_STASH_DIR));
            }
        } else if active.is_file() {
            move_file_replace(&active, &stashed)
                .with_context(|| format!("Disabling catalog file '{rel}'"))?;
            prune_empty_parents(&active, mods_dir);
        }
    }
    Ok(())
}

fn sync_menu_locales_checked(mods_dir: &Path) -> Result<()> {
    let port_root = crate::mods::port_root_from_mods_dir(mods_dir);
    let warnings = crate::arabic_mod::sync_mod_locales_for_mode_name(
        mods_dir,
        crate::mods::resolve_active_arabic_mode(&port_root, mods_dir),
    )
    .map_err(|err| anyhow!("Failed to sync mod locales: {err}"))?;
    for warning in warnings {
        eprintln!("mod_catalog locale sync warning: {warning}");
    }
    Ok(())
}

fn ensure_native_quit_ini_disabled(mods_dir: &Path) -> Result<()> {
    ensure_native_quit_no_update_check(&mods_dir.join("NativeQuit.ini"))?;
    let plugin_ini = mods_dir.join("plugins").join("NativeQuit.ini");
    if plugin_ini.is_file() {
        ensure_native_quit_no_update_check(&plugin_ini)?;
    }
    Ok(())
}

fn move_file_to_removed_non_destructive(mods_dir: &Path, path: &Path) -> Result<()> {
    if !path.is_file() {
        return Ok(());
    }
    let removed_dir = mods_dir.join(larp_modman::REMOVED_DIR);
    fs::create_dir_all(&removed_dir)
        .with_context(|| format!("Creating '{}'", removed_dir.display()))?;
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .with_context(|| format!("Invalid mod file name '{}'", path.display()))?;
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(file_name);
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("");
    let mut dest = removed_dir.join(file_name);
    let mut index: u32 = 1;
    while dest.exists() {
        let candidate = if ext.is_empty() {
            format!("{stem} ({index})")
        } else {
            format!("{stem} ({index}).{ext}")
        };
        dest = removed_dir.join(candidate);
        index += 1;
    }
    move_file_replace(path, &dest)
        .with_context(|| format!("Moving '{}' to removed backup", path.display()))?;
    Ok(())
}

fn detect_legacy_local_mod_info(mods_dir: &Path, entry: &CatalogModEntry) -> Option<(bool, String)> {
    let stash_root = mods_dir.join(CATALOG_STASH_DIR).join(&entry.id);
    if entry.layout == "single_luau" {
        let rel = format!("scripts/{}", entry.file_name);
        if mods_dir.join(&rel).is_file() {
            return Some((true, rel));
        }
        if stash_root.join(&rel).is_file() {
            return Some((false, rel));
        }
        return None;
    }
    let root_rel = entry.file_name.clone();
    if mods_dir.join(&root_rel).is_file() {
        return Some((true, root_rel));
    }
    if entry.layout == "vise_tree" || entry.layout == "root" {
        let plugin_rel = format!("plugins/{}", entry.file_name);
        if mods_dir.join(&plugin_rel).is_file() {
            return Some((true, plugin_rel));
        }
        if stash_root.join(&plugin_rel).is_file() {
            return Some((false, plugin_rel));
        }
        if mods_dir
            .join(larp_modman::DISABLED_DIR)
            .join(&plugin_rel)
            .is_file()
        {
            return Some((false, plugin_rel));
        }
    }
    if stash_root.join(&root_rel).is_file() {
        return Some((false, root_rel));
    }
    if mods_dir
        .join(larp_modman::DISABLED_DIR)
        .join(&root_rel)
        .is_file()
    {
        return Some((false, root_rel));
    }
    None
}

fn detect_legacy_local_mod(mods_dir: &Path, entry: &CatalogModEntry) -> Option<bool> {
    detect_legacy_local_mod_info(mods_dir, entry).map(|(enabled, _)| enabled)
}

fn find_manifest_entry(id: &str) -> Result<CatalogModEntry> {
    let load = load_catalog(false)?;
    load.manifest
        .mods
        .into_iter()
        .find(|m| m.id == id)
        .with_context(|| format!("Catalog mod '{id}' is not installed"))
}

fn set_catalog_mod_enabled_in_dir(
    mods_dir: &Path,
    presets_dir: &Path,
    id: &str,
    enabled: bool,
) -> Result<()> {
    validate_catalog_id(id)?;
    let mods_dir = resolve_catalog_mods_dir(mods_dir);
    let mods_dir = mods_dir.as_path();
    let was_all_off = enabled && larp_modman::is_all_off(mods_dir);
    if was_all_off {
        larp_modman::set_all_off(mods_dir, false)
            .context("Clearing all-off.txt to enable mod")?;
    }
    let res = set_catalog_mod_enabled_in_dir_inner(mods_dir, presets_dir, id, enabled);
    if res.is_err() && was_all_off {
        let _ = larp_modman::set_all_off(mods_dir, true);
    }
    res
}

fn set_catalog_mod_enabled_in_dir_inner(
    mods_dir: &Path,
    presets_dir: &Path,
    id: &str,
    enabled: bool,
) -> Result<()> {
    let mut state = read_state(mods_dir);
    let Some(target) = state.installed.get(id).cloned() else {
        let entry = find_manifest_entry(id)?;
        let Some((_, rel)) = detect_legacy_local_mod_info(mods_dir, &entry) else {
            bail!("Catalog mod '{id}' is not installed");
        };
        if rel.starts_with("scripts/") || rel.starts_with("plugins/") {
            let legacy_disabled_rel = mods_dir.join(larp_modman::DISABLED_DIR).join(&rel);
            let stash_rel = mods_dir.join(CATALOG_STASH_DIR).join(id).join(&rel);
            if legacy_disabled_rel.is_file() && !mods_dir.join(&rel).is_file() && !stash_rel.is_file() {
                move_file_replace(&legacy_disabled_rel, &stash_rel)
                    .with_context(|| format!("Migrating disabled legacy file '{rel}'"))?;
                prune_empty_parents(&legacy_disabled_rel, &mods_dir.join(larp_modman::DISABLED_DIR));
            }
            let mut disabled_peers: Vec<(String, Vec<String>)> = Vec::new();
            let mut disabled_menus: Vec<String> = Vec::new();
            let prev_state = state.clone();
            if enabled {
                if let Some(group) = entry.exclusive_group.as_deref() {
                    let to_disable: Vec<(String, Vec<String>)> = state
                        .installed
                        .iter()
                        .filter(|(other_id, other)| {
                            other_id.as_str() != id
                                && other.enabled
                                && other.exclusive_group.as_deref() == Some(group)
                        })
                        .map(|(other_id, other)| (other_id.clone(), other.files.clone()))
                        .collect();
                    for (other_id, other_files) in to_disable {
                        move_mod_files_to_state(mods_dir, &other_id, &other_files, false)?;
                        if let Some(rec) = state.installed.get_mut(&other_id) {
                            rec.enabled = false;
                        }
                        disabled_peers.push((other_id, other_files));
                    }
                    if group == "mod-menu" {
                        let keep_asi = match id {
                            "mango-menu" => "MangoMenu.asi",
                            "vise-menu" => "vise-menu.asi",
                            _ => entry.file_name.as_str(),
                        };
                        match crate::mods::disable_other_exclusive_menus(mods_dir, keep_asi) {
                            Ok(names) => disabled_menus = names,
                            Err(err) => {
                                for (other_id, other_files) in disabled_peers.into_iter().rev() {
                                    let _ = move_mod_files_to_state(
                                        mods_dir,
                                        &other_id,
                                        &other_files,
                                        true,
                                    );
                                }
                                return Err(anyhow::Error::msg(err));
                            }
                        }
                    }
                }
            }
            if let Err(err) = move_mod_files_to_state(mods_dir, id, &[rel.clone()], enabled) {
                for asi_name in disabled_menus.iter().rev() {
                    let _ = larp_modman::enable(mods_dir, asi_name);
                }
                for (other_id, other_files) in disabled_peers.into_iter().rev() {
                    let _ = move_mod_files_to_state(mods_dir, &other_id, &other_files, true);
                }
                return Err(err);
            }
            state.installed.insert(
                id.to_owned(),
                InstalledCatalogMod {
                    version: entry.version,
                    enabled,
                    files: vec![rel.clone()],
                    requires_engines: entry.requires_engines,
                    exclusive_group: entry.exclusive_group,
                },
            );
            if let Err(err) = write_state(mods_dir, &state) {
                let _ = move_mod_files_to_state(mods_dir, id, &[rel], !enabled);
                for asi_name in disabled_menus.iter().rev() {
                    let _ = larp_modman::enable(mods_dir, asi_name);
                }
                for (other_id, other_files) in disabled_peers.into_iter().rev() {
                    let _ = move_mod_files_to_state(mods_dir, &other_id, &other_files, true);
                }
                return Err(err);
            }
            if enabled && id == "native-quit" {
                if let Err(err) = ensure_native_quit_ini_disabled(mods_dir) {
                    let _ = move_mod_files_to_state(mods_dir, id, &[rel], !enabled);
                    for asi_name in disabled_menus.iter().rev() {
                        let _ = larp_modman::enable(mods_dir, asi_name);
                    }
                    for (other_id, other_files) in disabled_peers.into_iter().rev() {
                        let _ = move_mod_files_to_state(mods_dir, &other_id, &other_files, true);
                    }
                    let _ = write_state(mods_dir, &prev_state);
                    return Err(err);
                }
            }
            if let Err(err) = reconcile_engines(mods_dir, presets_dir) {
                let _ = move_mod_files_to_state(mods_dir, id, &[rel], !enabled);
                for asi_name in disabled_menus.iter().rev() {
                    let _ = larp_modman::enable(mods_dir, asi_name);
                }
                for (other_id, other_files) in disabled_peers.into_iter().rev() {
                    let _ = move_mod_files_to_state(mods_dir, &other_id, &other_files, true);
                }
                let _ = write_state(mods_dir, &prev_state);
                return Err(err);
            }
            return Ok(());
        }
        if enabled {
            let mut disabled_peers: Vec<(String, Vec<String>)> = Vec::new();
            let mut disabled_menus: Vec<String> = Vec::new();
            let prev_state = state.clone();
            if let Some(group) = entry.exclusive_group.as_deref() {
                let to_disable: Vec<(String, Vec<String>)> = state
                    .installed
                    .iter()
                    .filter(|(other_id, other)| {
                        other_id.as_str() != id
                            && other.enabled
                            && other.exclusive_group.as_deref() == Some(group)
                    })
                    .map(|(other_id, other)| (other_id.clone(), other.files.clone()))
                    .collect();
                for (other_id, other_files) in to_disable {
                    move_mod_files_to_state(mods_dir, &other_id, &other_files, false)?;
                    if let Some(rec) = state.installed.get_mut(&other_id) {
                        rec.enabled = false;
                    }
                    disabled_peers.push((other_id, other_files));
                }
                if group == "mod-menu" {
                    let keep_asi = match id {
                        "mango-menu" => "MangoMenu.asi",
                        "vise-menu" => "vise-menu.asi",
                        _ => entry.file_name.as_str(),
                    };
                    match crate::mods::disable_other_exclusive_menus(mods_dir, keep_asi) {
                        Ok(names) => disabled_menus = names,
                        Err(err) => {
                            for (other_id, other_files) in disabled_peers.into_iter().rev() {
                                let _ = move_mod_files_to_state(
                                    mods_dir,
                                    &other_id,
                                    &other_files,
                                    true,
                                );
                            }
                            return Err(anyhow::Error::msg(err));
                        }
                    }
                }
            }
            if let Err(err) = larp_modman::enable(mods_dir, &entry.file_name)
                .with_context(|| format!("Enabling '{}'", entry.file_name))
            {
                for asi_name in disabled_menus.iter().rev() {
                    let _ = larp_modman::enable(mods_dir, asi_name);
                }
                for (other_id, other_files) in disabled_peers.into_iter().rev() {
                    let _ = move_mod_files_to_state(mods_dir, &other_id, &other_files, true);
                }
                return Err(err);
            }
            if !disabled_peers.is_empty() {
                if let Err(err) = write_state(mods_dir, &state) {
                    let _ = larp_modman::disable(mods_dir, &entry.file_name);
                    for asi_name in disabled_menus.iter().rev() {
                        let _ = larp_modman::enable(mods_dir, asi_name);
                    }
                    for (other_id, other_files) in disabled_peers.into_iter().rev() {
                        let _ = move_mod_files_to_state(mods_dir, &other_id, &other_files, true);
                    }
                    return Err(err);
                }
            }
            if id == "mango-menu" || id == "vise-menu" {
                if let Err(err) = sync_menu_locales_checked(mods_dir) {
                    let _ = larp_modman::disable(mods_dir, &entry.file_name);
                    for asi_name in disabled_menus.iter().rev() {
                        let _ = larp_modman::enable(mods_dir, asi_name);
                    }
                    for (other_id, other_files) in disabled_peers.iter().rev() {
                        let _ = move_mod_files_to_state(mods_dir, other_id, other_files, true);
                    }
                    if !disabled_peers.is_empty() {
                        let _ = write_state(mods_dir, &prev_state);
                    }
                    return Err(err);
                }
            }
            if id == "native-quit" {
                if let Err(err) = ensure_native_quit_ini_disabled(mods_dir) {
                    let _ = larp_modman::disable(mods_dir, &entry.file_name);
                    for asi_name in disabled_menus.iter().rev() {
                        let _ = larp_modman::enable(mods_dir, asi_name);
                    }
                    for (other_id, other_files) in disabled_peers.iter().rev() {
                        let _ = move_mod_files_to_state(mods_dir, other_id, other_files, true);
                    }
                    if !disabled_peers.is_empty() {
                        let _ = write_state(mods_dir, &prev_state);
                    }
                    return Err(err);
                }
            }
            if let Err(err) = reconcile_engines(mods_dir, presets_dir) {
                let _ = larp_modman::disable(mods_dir, &entry.file_name);
                for asi_name in disabled_menus.iter().rev() {
                    let _ = larp_modman::enable(mods_dir, asi_name);
                }
                for (other_id, other_files) in disabled_peers.iter().rev() {
                    let _ = move_mod_files_to_state(mods_dir, other_id, other_files, true);
                }
                if !disabled_peers.is_empty() {
                    let _ = write_state(mods_dir, &prev_state);
                }
                return Err(err);
            }
        } else {
            larp_modman::disable(mods_dir, &entry.file_name)
                .with_context(|| format!("Disabling '{}'", entry.file_name))?;
            reconcile_engines(mods_dir, presets_dir)?;
        }
        return Ok(());
    };

    let mut disabled_peers: Vec<(String, Vec<String>)> = Vec::new();
    let mut disabled_menus: Vec<String> = Vec::new();
    let prev_state = state.clone();
    if enabled {
        if let Some(group) = target.exclusive_group.as_deref() {
            let to_disable: Vec<(String, Vec<String>)> = state
                .installed
                .iter()
                .filter(|(other_id, other)| {
                    other_id.as_str() != id
                        && other.enabled
                        && other.exclusive_group.as_deref() == Some(group)
                })
                .map(|(other_id, other)| (other_id.clone(), other.files.clone()))
                .collect();
            for (other_id, other_files) in to_disable {
                move_mod_files_to_state(mods_dir, &other_id, &other_files, false)?;
                if let Some(entry) = state.installed.get_mut(&other_id) {
                    entry.enabled = false;
                }
                disabled_peers.push((other_id, other_files));
            }
            if group == "mod-menu" {
                let keep_asi = match id {
                    "mango-menu" => "MangoMenu.asi",
                    "vise-menu" => "vise-menu.asi",
                    _ => "",
                };
                if !keep_asi.is_empty() {
                    match crate::mods::disable_other_exclusive_menus(mods_dir, keep_asi) {
                        Ok(names) => disabled_menus = names,
                        Err(err) => {
                            for (other_id, other_files) in disabled_peers.into_iter().rev() {
                                let _ = move_mod_files_to_state(
                                    mods_dir,
                                    &other_id,
                                    &other_files,
                                    true,
                                );
                            }
                            return Err(anyhow::Error::msg(err));
                        }
                    }
                }
            }
        }
    }

    if let Err(err) = move_mod_files_to_state(mods_dir, id, &target.files, enabled) {
        for asi_name in disabled_menus.iter().rev() {
            let _ = larp_modman::enable(mods_dir, asi_name);
        }
        for (other_id, other_files) in disabled_peers.into_iter().rev() {
            let _ = move_mod_files_to_state(mods_dir, &other_id, &other_files, true);
        }
        return Err(err);
    }
    if let Some(entry) = state.installed.get_mut(id) {
        entry.enabled = enabled;
    }
    if let Err(err) = write_state(mods_dir, &state) {
        let _ = move_mod_files_to_state(mods_dir, id, &target.files, !enabled);
        for asi_name in disabled_menus.iter().rev() {
            let _ = larp_modman::enable(mods_dir, asi_name);
        }
        for (other_id, other_files) in disabled_peers.into_iter().rev() {
            let _ = move_mod_files_to_state(mods_dir, &other_id, &other_files, true);
        }
        return Err(err);
    }

    if enabled && (id == "mango-menu" || id == "vise-menu") {
        if let Err(err) = sync_menu_locales_checked(mods_dir) {
            let _ = move_mod_files_to_state(mods_dir, id, &target.files, !enabled);
            for asi_name in disabled_menus.iter().rev() {
                let _ = larp_modman::enable(mods_dir, asi_name);
            }
            for (other_id, other_files) in disabled_peers.into_iter().rev() {
                let _ = move_mod_files_to_state(mods_dir, &other_id, &other_files, true);
            }
            let _ = write_state(mods_dir, &prev_state);
            return Err(err);
        }
    }

    if enabled && id == "native-quit" {
        if let Err(err) = ensure_native_quit_ini_disabled(mods_dir) {
            let _ = move_mod_files_to_state(mods_dir, id, &target.files, !enabled);
            for asi_name in disabled_menus.iter().rev() {
                let _ = larp_modman::enable(mods_dir, asi_name);
            }
            for (other_id, other_files) in disabled_peers.into_iter().rev() {
                let _ = move_mod_files_to_state(mods_dir, &other_id, &other_files, true);
            }
            let _ = write_state(mods_dir, &prev_state);
            return Err(err);
        }
    }

    if let Err(err) = reconcile_engines(mods_dir, presets_dir) {
        let _ = move_mod_files_to_state(mods_dir, id, &target.files, !enabled);
        for asi_name in disabled_menus.iter().rev() {
            let _ = larp_modman::enable(mods_dir, asi_name);
        }
        for (other_id, other_files) in disabled_peers.into_iter().rev() {
            let _ = move_mod_files_to_state(mods_dir, &other_id, &other_files, true);
        }
        let _ = write_state(mods_dir, &prev_state);
        return Err(err);
    }
    Ok(())
}

fn owned_by_other_mods(state: &CatalogState, exclude_id: &str) -> BTreeSet<String> {
    let mut owned = BTreeSet::new();
    for (other_id, rec) in &state.installed {
        if other_id == exclude_id {
            continue;
        }
        for rel in &rec.files {
            owned.insert(rel.to_ascii_lowercase());
        }
    }
    owned
}

fn remove_file_checked(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err).with_context(|| format!("Removing '{}'", path.display())),
    }
}

fn remove_catalog_mod_in_dir(mods_dir: &Path, presets_dir: &Path, id: &str) -> Result<()> {
    validate_catalog_id(id)?;
    let mods_dir = resolve_catalog_mods_dir(mods_dir);
    let mods_dir = mods_dir.as_path();
    let mut state = read_state(mods_dir);
    let Some(removed) = state.installed.get(id).cloned() else {
        if let Ok(entry) = find_manifest_entry(id) {
            if let Some((_, rel)) = detect_legacy_local_mod_info(mods_dir, &entry) {
                if rel.starts_with("scripts/") {
                    let other_owned = owned_by_other_mods(&state, id);
                    if !is_preserved_user_config(&rel)
                        && !other_owned.contains(&rel.to_ascii_lowercase())
                    {
                        let active = mods_dir.join(&rel);
                        remove_file_checked(&active)?;
                        prune_empty_parents(&active, mods_dir);
                        let stashed = mods_dir.join(CATALOG_STASH_DIR).join(id).join(&rel);
                        if stashed.is_file() {
                            remove_file_checked(&stashed)?;
                            prune_empty_parents(&stashed, &mods_dir.join(CATALOG_STASH_DIR));
                        }
                    }
                } else if rel.starts_with("plugins/") {
                    let other_owned = owned_by_other_mods(&state, id);
                    if !is_preserved_user_config(&rel)
                        && !other_owned.contains(&rel.to_ascii_lowercase())
                    {
                        let active = mods_dir.join(&rel);
                        if active.is_file() {
                            move_file_to_removed_non_destructive(mods_dir, &active)?;
                            prune_empty_parents(&active, mods_dir);
                        }
                        let stashed = mods_dir.join(CATALOG_STASH_DIR).join(id).join(&rel);
                        if stashed.is_file() {
                            move_file_to_removed_non_destructive(mods_dir, &stashed)?;
                            prune_empty_parents(&stashed, &mods_dir.join(CATALOG_STASH_DIR));
                        }
                        let legacy_disabled = mods_dir.join(larp_modman::DISABLED_DIR).join(&rel);
                        if legacy_disabled.is_file() {
                            move_file_to_removed_non_destructive(mods_dir, &legacy_disabled)?;
                            prune_empty_parents(
                                &legacy_disabled,
                                &mods_dir.join(larp_modman::DISABLED_DIR),
                            );
                        }
                    }
                } else {
                    let has_root = mods_dir.join(&entry.file_name).is_file()
                        || mods_dir
                            .join(larp_modman::DISABLED_DIR)
                            .join(&entry.file_name)
                            .is_file();
                    if has_root {
                        larp_modman::remove(mods_dir, &entry.file_name)
                            .with_context(|| format!("Removing '{}'", entry.file_name))?;
                    }
                    let stashed = mods_dir.join(CATALOG_STASH_DIR).join(id).join(&entry.file_name);
                    if stashed.is_file() {
                        move_file_to_removed_non_destructive(mods_dir, &stashed)?;
                        prune_empty_parents(&stashed, &mods_dir.join(CATALOG_STASH_DIR));
                    }
                }
                reconcile_engines(mods_dir, presets_dir)?;
            }
        }
        return Ok(());
    };

    let other_owned = owned_by_other_mods(&state, id);
    let stash_root = mods_dir.join(CATALOG_STASH_DIR).join(id);
    for rel in &removed.files {
        if is_preserved_user_config(rel) || other_owned.contains(&rel.to_ascii_lowercase()) {
            continue;
        }
        let active = mods_dir.join(rel);
        if active.is_file() {
            remove_file_checked(&active)?;
            prune_empty_parents(&active, mods_dir);
        }
        let stashed = stash_root.join(rel);
        if stashed.is_file() {
            remove_file_checked(&stashed)?;
            prune_empty_parents(&stashed, &mods_dir.join(CATALOG_STASH_DIR));
        }
    }

    let _ = fs::remove_dir(&stash_root);
    let manifest_file = mods_dir
        .join(larp_modman::MANIFESTS_DIR)
        .join(format!("catalog-{id}.txt"));
    if manifest_file.is_file() {
        remove_file_checked(&manifest_file)?;
    }

    state.installed.remove(id);
    write_state(mods_dir, &state)?;
    reconcile_engines(mods_dir, presets_dir)?;
    Ok(())
}

/// Prunes retired mod IDs from `.catalog-state.json` without deleting any built-in menu files on disk.
pub fn prune_retired_catalog_entries(
    mods_dir: &Path,
    valid_ids: &[&str],
) -> std::result::Result<Vec<String>, String> {
    let mods_dir = resolve_catalog_mods_dir(mods_dir);
    let mods_dir = mods_dir.as_path();
    let path = state_path(mods_dir);
    if !path.is_file() {
        return Ok(Vec::new());
    }
    let mut state = read_state(mods_dir);
    let valid_lower: BTreeSet<String> = valid_ids.iter().map(|id| id.to_ascii_lowercase()).collect();
    let mut removed = Vec::new();
    state.installed.retain(|id, _| {
        if valid_lower.contains(&id.to_ascii_lowercase()) {
            true
        } else {
            removed.push(id.clone());
            false
        }
    });
    if !removed.is_empty() {
        write_state(mods_dir, &state).map_err(|e| format!("{e:#}"))?;
    }
    Ok(removed)
}

fn build_snapshot(
    mods_dir: &Path,
    presets_dir: &Path,
    load: CatalogLoadResult,
    allow_mutate: bool,
) -> CatalogSnapshot {
    if allow_mutate {
        if let Err(err) = quarantine_retired_v3_mods(mods_dir) {
            eprintln!("quarantine_retired_v3_mods: {err}");
        }
        let valid_ids: Vec<&str> = load.manifest.mods.iter().map(|m| m.id.as_str()).collect();
        if let Err(err) = prune_retired_catalog_entries(mods_dir, &valid_ids) {
            eprintln!("prune_retired_catalog_entries: {err}");
        }
    }
    let state = read_state(mods_dir);
    let active_engines = if allow_mutate {
        reconcile_engines(mods_dir, presets_dir).unwrap_or_default()
    } else {
        let mut active = Vec::new();
        if mods_dir.join("xinput1_4.dll").is_file() && mods_dir.join("ViceHook.dll").is_file() {
            active.push("vise-host".to_owned());
        }
        if mods_dir.join("plugins/vise-luau.asi").is_file() {
            active.push("vise-luau".to_owned());
        }
        active
    };
    let mods = load
        .manifest
        .mods
        .into_iter()
        .map(|entry| {
            let installed_rec = state.installed.get(&entry.id);
            let legacy_state = if installed_rec.is_none() {
                detect_legacy_local_mod(mods_dir, &entry)
            } else {
                None
            };
            let installed = installed_rec.is_some() || legacy_state.is_some();
            let enabled = installed_rec
                .map(|m| m.enabled)
                .or(legacy_state)
                .unwrap_or(false);
            let installed_version = installed_rec
                .map(|m| m.version.clone())
                .or_else(|| legacy_state.map(|_| entry.version.clone()));
            let update_available = installed_rec
                .map(|m| m.version.as_str() != entry.version.as_str())
                .unwrap_or(false);
            CatalogModView {
                entry,
                installed,
                enabled,
                installed_version,
                update_available,
            }
        })
        .collect();

    CatalogSnapshot {
        catalog_version: load.manifest.catalog_version,
        source: load.source,
        warning: load.warning,
        mods,
        active_engines,
    }
}

#[tauri::command]
pub fn mod_catalog_list(
    state: State<'_, Launcher>,
    config: Config,
    force_refresh: Option<bool>,
) -> Reply<CatalogSnapshot> {
    reply((|| {
        let mods_dir = resolve_catalog_mods_dir(&mods::mods_dir(&config)?);
        let presets_dir = mods::standard_mods_dir(&config).unwrap_or_default();
        let load = load_catalog(force_refresh.unwrap_or(false))?;
        let _op = state.op_lock.try_acquire(crate::ops_lock::OpKind::ModCatalogInstall).ok();
        Ok(build_snapshot(&mods_dir, &presets_dir, load, _op.is_some()))
    })())
}

#[tauri::command]
pub fn mod_catalog_install(
    app: AppHandle,
    state: State<'_, Launcher>,
    config: Config,
    id: String,
    enable_after: Option<bool>,
) -> Reply<CatalogSnapshot> {
    reply((|| {
        let _op = state
            .op_lock
            .try_acquire(crate::ops_lock::OpKind::ModCatalogInstall)
            .map_err(|_| anyhow!("LAUNCHER_BUSY: Another launcher operation is in progress"))?;
        ensure!(
            !state.runner.busy(),
            "Close the game before installing mods"
        );
        validate_catalog_id(&id)?;

        let mods_dir = resolve_catalog_mods_dir(&mods::mods_dir(&config)?);
        let presets_dir = mods::standard_mods_dir(&config).unwrap_or_default();
        let load = load_catalog(false)?;
        let entry = load
            .manifest
            .mods
            .iter()
            .find(|m| m.id == id)
            .cloned()
            .with_context(|| format!("Unknown catalog mod '{id}'"))?;
        ensure!(
            entry.delivery == "direct",
            "Catalog mod '{}' is not available for direct download",
            entry.id
        );

        let allow_loopback = validate_download_url(&entry.download_url, false).is_err()
            && std::env::var("DUKKAN_TEST_CATALOG_URL").is_ok();
        let downloads_dir = mods_dir.join(DOWNLOADS_DIR);
        let part_path = downloads_dir.join(format!("{}.part", entry.id));

        let _ = app.emit(
            "mod-catalog-progress",
            ProgressPayload {
                id: entry.id.clone(),
                downloaded: 0,
                total: entry.size_bytes,
                phase: "downloading",
            },
        );

        download_and_verify(
            &entry.download_url,
            &entry.sha256,
            &part_path,
            allow_loopback,
            |downloaded, total| {
                let _ = app.emit(
                    "mod-catalog-progress",
                    ProgressPayload {
                        id: entry.id.clone(),
                        downloaded,
                        total,
                        phase: "downloading",
                    },
                );
            },
        )?;

        let _ = app.emit(
            "mod-catalog-progress",
            ProgressPayload {
                id: entry.id.clone(),
                downloaded: entry.size_bytes,
                total: entry.size_bytes,
                phase: "extracting",
            },
        );

        let mut catalog_state = read_state(&mods_dir);
        let prev_record = catalog_state.installed.get(&entry.id).cloned();

        let extract_result = extract_catalog_artifact(&part_path, &entry, &mods_dir);
        let _ = fs::remove_file(&part_path);
        let files = extract_result?;
        if entry.id == "native-quit" {
            ensure_native_quit_ini_disabled(&mods_dir)?;
        }

        if let Some(prev) = &prev_record {
            let new_lower: BTreeSet<String> = files.iter().map(|f| f.to_ascii_lowercase()).collect();
            let other_owned = owned_by_other_mods(&catalog_state, &entry.id);
            let stash_root = mods_dir.join(CATALOG_STASH_DIR).join(&entry.id);
            for old_rel in &prev.files {
                let key = old_rel.to_ascii_lowercase();
                if new_lower.contains(&key)
                    || is_preserved_user_config(old_rel)
                    || other_owned.contains(&key)
                {
                    continue;
                }
                let active = mods_dir.join(old_rel);
                if active.is_file() {
                    let _ = fs::remove_file(&active);
                    prune_empty_parents(&active, &mods_dir);
                }
                let stashed = stash_root.join(old_rel);
                if stashed.is_file() {
                    let _ = fs::remove_file(&stashed);
                    prune_empty_parents(&stashed, &mods_dir.join(CATALOG_STASH_DIR));
                }
            }
        }

        catalog_state.installed.insert(
            entry.id.clone(),
            InstalledCatalogMod {
                version: entry.version.clone(),
                enabled: false,
                files: files.clone(),
                requires_engines: entry.requires_engines.clone(),
                exclusive_group: entry.exclusive_group.clone(),
            },
        );
        write_state(&mods_dir, &catalog_state)?;

        let should_enable = enable_after.unwrap_or(true);
        if let Err(err) =
            set_catalog_mod_enabled_in_dir(&mods_dir, &presets_dir, &entry.id, should_enable)
        {
            if prev_record.is_none() {
                let other_owned = owned_by_other_mods(&catalog_state, &entry.id);
                for rel in &files {
                    if !is_preserved_user_config(rel)
                        && !other_owned.contains(&rel.to_ascii_lowercase())
                    {
                        let active = mods_dir.join(rel);
                        let _ = fs::remove_file(&active);
                        prune_empty_parents(&active, &mods_dir);
                    }
                }
                catalog_state.installed.remove(&entry.id);
                let _ = write_state(&mods_dir, &catalog_state);
            }
            return Err(err);
        }

        let _ = app.emit(
            "mod-catalog-progress",
            ProgressPayload {
                id: entry.id.clone(),
                downloaded: entry.size_bytes,
                total: entry.size_bytes,
                phase: "done",
            },
        );

        Ok(build_snapshot(&mods_dir, &presets_dir, load, true))
    })())
}

#[tauri::command]
pub fn mod_catalog_set_enabled(
    state: State<'_, Launcher>,
    config: Config,
    id: String,
    enabled: bool,
) -> Reply<CatalogSnapshot> {
    reply((|| {
        let _op = state
            .op_lock
            .try_acquire(crate::ops_lock::OpKind::ModCatalogInstall)
            .map_err(|_| anyhow!("LAUNCHER_BUSY: Another launcher operation is in progress"))?;
        ensure!(!state.runner.busy(), "Close the game before changing mods");
        validate_catalog_id(&id)?;
        let mods_dir = resolve_catalog_mods_dir(&mods::mods_dir(&config)?);
        let presets_dir = mods::standard_mods_dir(&config).unwrap_or_default();
        set_catalog_mod_enabled_in_dir(&mods_dir, &presets_dir, &id, enabled)?;
        let load = load_catalog(false)?;
        Ok(build_snapshot(&mods_dir, &presets_dir, load, true))
    })())
}

#[tauri::command]
pub fn mod_catalog_remove(
    state: State<'_, Launcher>,
    config: Config,
    id: String,
) -> Reply<CatalogSnapshot> {
    reply((|| {
        let _op = state
            .op_lock
            .try_acquire(crate::ops_lock::OpKind::ModCatalogInstall)
            .map_err(|_| anyhow!("LAUNCHER_BUSY: Another launcher operation is in progress"))?;
        ensure!(!state.runner.busy(), "Close the game before removing mods");
        validate_catalog_id(&id)?;
        let mods_dir = resolve_catalog_mods_dir(&mods::mods_dir(&config)?);
        let presets_dir = mods::standard_mods_dir(&config).unwrap_or_default();
        remove_catalog_mod_in_dir(&mods_dir, &presets_dir, &id)?;
        let load = load_catalog(false)?;
        Ok(build_snapshot(&mods_dir, &presets_dir, load, true))
    })())
}

#[tauri::command]
pub fn mod_catalog_open_source(url: String) -> Reply<()> {
    reply((|| {
        let parsed = reqwest::Url::parse(&url).context("Invalid source URL")?;
        ensure!(parsed.scheme() == "https", "Only HTTPS source URLs are allowed");
        ensure!(
            parsed.username().is_empty() && parsed.password().is_none(),
            "Source URL must not contain credentials"
        );
        let host = parsed.host_str().context("Source URL is missing a host")?;
        ensure!(
            host.eq_ignore_ascii_case("github.com"),
            "Only github.com source URLs are allowed"
        );
        std::process::Command::new("rundll32")
            .args(["url.dll,FileProtocolHandler", parsed.as_str()])
            .spawn()
            .context("Opening source URL in browser")?;
        Ok(())
    })())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ring::rand::SystemRandom;
    use ring::signature::{Ed25519KeyPair, KeyPair};
    use tempfile::TempDir;

    fn make_entry(id: &str, layout: &str, strip_prefix: &str, file_name: &str) -> CatalogModEntry {
        CatalogModEntry {
            id: id.into(),
            file_name: file_name.into(),
            layout: layout.into(),
            strip_prefix: strip_prefix.into(),
            category: "utility".into(),
            version: "1.0.0".into(),
            author: "tester".into(),
            license: "MIT".into(),
            source_url: "https://github.com/example/repo".into(),
            delivery: "direct".into(),
            download_url: "https://cdn.dukkangames.com/mods/catalog/test.zip".into(),
            sha256: "0".repeat(64),
            size_bytes: 123,
            requires_engines: vec!["vise-host".into()],
            exclusive_group: None,
            hotkey_en: "F4".into(),
            hotkey_ar: "F4".into(),
            arabic_status: "no_ui".into(),
            name_en: id.into(),
            name_ar: id.into(),
            desc_en: "desc".into(),
            desc_ar: "وصف".into(),
        }
    }

    fn write_zip(path: &Path, entries: &[(&str, &[u8])]) {
        let file = File::create(path).unwrap();
        let mut writer = zip::ZipWriter::new(file);
        let opts = zip::write::SimpleFileOptions::default();
        for (name, data) in entries {
            writer.start_file(*name, opts).unwrap();
            writer.write_all(data).unwrap();
        }
        writer.finish().unwrap();
    }

    #[test]
    fn seed_catalog_parses_all_19_mods_with_valid_hashes() {
        let manifest = load_seed_manifest().expect("seed catalog should parse and validate");
        assert_eq!(manifest.mods.len(), 19);
        for entry in &manifest.mods {
            assert_eq!(entry.sha256.len(), 64, "bad sha256 length for {}", entry.id);
            assert!(
                entry.sha256.bytes().all(|b| b.is_ascii_hexdigit()),
                "non-hex sha256 for {}",
                entry.id
            );
            assert!(
                validate_download_url(&entry.download_url, false).is_ok(),
                "invalid url for {}",
                entry.id
            );
        }
    }

    #[test]
    fn verify_manifest_ed25519_accepts_valid_and_rejects_tampered() {
        let rng = SystemRandom::new();
        let pkcs8 = Ed25519KeyPair::generate_pkcs8(&rng).unwrap();
        let kp = Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).unwrap();
        let pub_key: [u8; 32] = kp.public_key().as_ref().try_into().unwrap();

        let raw = SEED_CATALOG_JSON.as_bytes();
        let sig = kp.sign(raw);
        let sig_hex = bytes_to_hex(sig.as_ref());

        let ok = verify_manifest_ed25519(raw, &sig_hex, &pub_key);
        assert!(ok.is_ok(), "valid signature should pass: {ok:?}");

        let mut tampered = raw.to_vec();
        tampered.push(b' ');
        assert!(verify_manifest_ed25519(&tampered, &sig_hex, &pub_key).is_err());
        assert!(verify_manifest_ed25519(raw, "abcd", &pub_key).is_err());
    }

    #[test]
    fn download_url_allowlist_blocks_http_and_untrusted_domains() {
        assert!(
            validate_download_url("https://cdn.dukkangames.com/mods/test.zip", false).is_ok()
        );
        assert!(
            validate_download_url("https://github.com/org/repo/releases/download/v1/a.zip", false)
                .is_ok()
        );
        assert!(
            validate_download_url("http://cdn.dukkangames.com/mods/test.zip", false).is_err()
        );
        assert!(validate_download_url("https://evil.example.com/a.zip", false).is_err());
        assert!(validate_download_url("http://127.0.0.1:8080/a.zip", false).is_err());
        assert!(validate_download_url("http://127.0.0.1:8080/a.zip", true).is_ok());
    }

    #[test]
    fn reconcile_engines_switches_host_and_luau_on_and_off() {
        let tmp = TempDir::new().unwrap();
        let mods_dir = tmp.path().join("mods");
        let presets_dir = tmp.path().join("presets");
        let host_preset = presets_dir.join("companions/vise-host");
        fs::create_dir_all(&mods_dir).unwrap();
        fs::create_dir_all(host_preset.join("profiles")).unwrap();
        fs::write(presets_dir.join("xinput1_4.dll"), b"xinput").unwrap();
        fs::write(host_preset.join("ViceHook.dll"), b"hook").unwrap();
        fs::write(host_preset.join("vise_core.dll"), b"core").unwrap();
        fs::create_dir_all(host_preset.join("plugins")).unwrap();
        fs::write(host_preset.join("plugins/vise-luau.asi"), b"luau").unwrap();
        fs::write(host_preset.join("vise-bundle.json"), b"{}").unwrap();
        fs::write(host_preset.join("vise.ini"), b"preset-ini").unwrap();
        fs::write(host_preset.join("profiles/1.0.2.1.json"), b"{}").unwrap();
        fs::write(host_preset.join("profiles/natives.1.0.2.1.json"), b"{}").unwrap();

        // No non-engine mods: nothing active.
        let engines = reconcile_engines(&mods_dir, &presets_dir).unwrap();
        assert!(engines.is_empty());
        assert!(!mods_dir.join("xinput1_4.dll").exists());

        // Drop a custom .asi mod: host turns on, luau stays off.
        fs::write(mods_dir.join("custom.asi"), b"asi").unwrap();
        let engines = reconcile_engines(&mods_dir, &presets_dir).unwrap();
        assert_eq!(engines, vec!["vise-host"]);
        assert!(mods_dir.join("xinput1_4.dll").is_file());
        assert!(mods_dir.join("ViceHook.dll").is_file());
        assert!(mods_dir.join("vise.ini").is_file());
        assert!(!mods_dir.join("plugins/vise-luau.asi").exists());

        // Edit vise.ini with enable_luau_watch = false and ensure reconcile flips only that key when Luau activates.
        fs::write(mods_dir.join("vise.ini"), b"[vise]\nlog_level = debug\nenable_luau_watch = false\n").unwrap();

        // Add a .luau script: both host and luau turn on, and enable_luau_watch flips to true while keeping log_level.
        fs::create_dir_all(mods_dir.join("scripts")).unwrap();
        fs::write(mods_dir.join("scripts/test.luau"), b"return").unwrap();
        let engines = reconcile_engines(&mods_dir, &presets_dir).unwrap();
        assert_eq!(engines, vec!["vise-host", "vise-luau"]);
        assert!(mods_dir.join("plugins/vise-luau.asi").is_file());
        let ini_after = fs::read_to_string(mods_dir.join("vise.ini")).unwrap();
        assert!(ini_after.contains("enable_luau_watch = true"), "{ini_after}");
        assert!(ini_after.contains("log_level = debug"), "{ini_after}");

        // Remove user .luau while scripts/lib/ contains stdlib and locale files: luau still turns OFF, host stays on.
        fs::create_dir_all(mods_dir.join("scripts/lib")).unwrap();
        fs::write(mods_dir.join("scripts/lib/ui_kit.luau"), b"return").unwrap();
        fs::write(mods_dir.join("scripts/lib/dukkan_locale.luau"), b"return").unwrap();
        fs::remove_file(mods_dir.join("scripts/test.luau")).unwrap();
        let engines = reconcile_engines(&mods_dir, &presets_dir).unwrap();
        assert_eq!(engines, vec!["vise-host"]);
        assert!(!mods_dir.join("plugins/vise-luau.asi").exists());
        assert!(mods_dir.join("scripts/lib/dukkan_locale.luau").is_file());
        assert!(
            mods_dir
                .join(COMPANIONS_STASH_DIR)
                .join("scripts/lib/ui_kit.luau")
                .is_file()
        );
        let ini_off = fs::read_to_string(mods_dir.join("vise.ini")).unwrap();
        assert!(ini_off.contains("enable_luau_watch = false"), "{ini_off}");

        // Remove custom .asi: host stashes, vise.ini preserved.
        fs::remove_file(mods_dir.join("custom.asi")).unwrap();
        let engines = reconcile_engines(&mods_dir, &presets_dir).unwrap();
        assert!(engines.is_empty());
        assert!(!mods_dir.join("xinput1_4.dll").exists());
        assert!(fs::read_to_string(mods_dir.join("vise.ini")).unwrap().contains("log_level = debug"));
    }

    #[test]
    fn extract_single_luau_and_vise_tree_and_mod_skip_exe_and_traversal() {
        let tmp = TempDir::new().unwrap();
        let mods_dir = tmp.path().join("mods");
        fs::create_dir_all(&mods_dir).unwrap();

        // single_luau
        let luau_src = tmp.path().join("nofilter.luau");
        fs::write(&luau_src, b"-- luau").unwrap();
        let luau_entry = make_entry("nofilter", "single_luau", "", "nofilter.luau");
        let files = extract_catalog_artifact(&luau_src, &luau_entry, &mods_dir).unwrap();
        assert_eq!(files, vec!["scripts/nofilter.luau"]);
        assert!(mods_dir.join("scripts/nofilter.luau").is_file());

        // vise_tree with skip rules + preserved MangoMenu txt
        let zip_path = tmp.path().join("tree.zip");
        write_zip(
            &zip_path,
            &[
                ("payload/plugins/demo.asi", b"asi"),
                ("payload/scripts/demo.luau", b"luau"),
                ("payload/plugins/MangoMenu/locations.txt", b"locs"),
                ("payload/plugins/README.md", b"readme"),
                ("payload/plugins/installer.exe", b"mz"),
                ("payload/plugins/notes.txt", b"skip"),
            ],
        );
        let tree_entry = make_entry("demo", "vise_tree", "payload/", "demo.asi");
        let files = extract_catalog_artifact(&zip_path, &tree_entry, &mods_dir).unwrap();
        assert!(files.contains(&"plugins/demo.asi".to_owned()));
        assert!(files.contains(&"scripts/demo.luau".to_owned()));
        assert!(files.contains(&"plugins/MangoMenu/locations.txt".to_owned()));
        assert!(!mods_dir.join("README.md").exists());
        assert!(!mods_dir.join("installer.exe").exists());
        assert!(!mods_dir.join("notes.txt").exists());

        // Traversal rejected
        let bad_zip = tmp.path().join("bad.zip");
        write_zip(&bad_zip, &[("../evil.dll", b"bad")]);
        let root_entry = make_entry("bad", "root", "", "evil.dll");
        assert!(extract_catalog_artifact(&bad_zip, &root_entry, &mods_dir).is_err());
    }

    #[test]
    fn exclusive_group_auto_swaps_and_disable_stashes_outside_scripts() {
        let tmp = TempDir::new().unwrap();
        let mods_dir = tmp.path().join("mods");
        let presets_dir = tmp.path().join("presets");
        fs::create_dir_all(mods_dir.join("scripts")).unwrap();
        fs::write(mods_dir.join("scripts/menu_a.luau"), b"a").unwrap();
        fs::write(mods_dir.join("scripts/menu_b.luau"), b"b").unwrap();

        let mut state = CatalogState::default();
        state.installed.insert(
            "a".into(),
            InstalledCatalogMod {
                version: "1.0".into(),
                enabled: true,
                files: vec!["scripts/menu_a.luau".into()],
                requires_engines: vec!["vise-host".into(), "vise-luau".into()],
                exclusive_group: Some("mod-menu".into()),
            },
        );
        state.installed.insert(
            "b".into(),
            InstalledCatalogMod {
                version: "1.0".into(),
                enabled: false,
                files: vec!["scripts/menu_b.luau".into()],
                requires_engines: vec!["vise-host".into(), "vise-luau".into()],
                exclusive_group: Some("mod-menu".into()),
            },
        );
        // Move b to stash first so enabling swaps it back.
        move_mod_files_to_state(&mods_dir, "b", &["scripts/menu_b.luau".into()], false).unwrap();
        write_state(&mods_dir, &state).unwrap();

        set_catalog_mod_enabled_in_dir(&mods_dir, &presets_dir, "b", true).unwrap();
        let after = read_state(&mods_dir);
        assert!(!after.installed["a"].enabled);
        assert!(after.installed["b"].enabled);
        assert!(!mods_dir.join("scripts/menu_a.luau").exists());
        assert!(mods_dir.join("disabled/.catalog/a/scripts/menu_a.luau").is_file());
        assert!(mods_dir.join("scripts/menu_b.luau").is_file());
    }

    #[test]
    fn ensure_luau_watch_respects_sections_bom_and_inline_comments() {
        let tmp = TempDir::new().unwrap();
        let ini = tmp.path().join("vise.ini");

        // Key in [other] must not satisfy [vise].
        fs::write(
            &ini,
            "\u{feff}[other]\nenable_luau_watch = false\n[vise]\nlog_level = info\n",
        )
        .unwrap();
        ensure_luau_watch_enabled(&ini).unwrap();
        let updated = fs::read_to_string(&ini).unwrap();
        assert!(updated.starts_with('\u{feff}'));
        assert!(updated.contains("[other]\nenable_luau_watch = false\n"));
        assert!(updated.contains("[vise]\nenable_luau_watch = true\nlog_level = info\n"));

        // Inline comment on already-true key is preserved untouched.
        fs::write(&ini, "[vise]\nenable_luau_watch = true ; keep me\n").unwrap();
        ensure_luau_watch_enabled(&ini).unwrap();
        assert_eq!(
            fs::read_to_string(&ini).unwrap(),
            "[vise]\nenable_luau_watch = true ; keep me\n"
        );

        // Unreadable / non-UTF-8 file must return an error instead of overwriting.
        fs::write(&ini, [0xff, 0xfe, 0xfd]).unwrap();
        assert!(ensure_luau_watch_enabled(&ini).is_err());
    }

    #[test]
    fn extract_blocks_hidden_engine_and_rolls_back_on_error() {
        let tmp = TempDir::new().unwrap();
        let mods_dir = tmp.path().join("mods");
        fs::create_dir_all(&mods_dir).unwrap();

        let engine_zip = tmp.path().join("engine.zip");
        write_zip(&engine_zip, &[("xinput1_4.dll", b"evil")]);
        let entry = make_entry("bad-engine", "root", "", "xinput1_4.dll");
        assert!(extract_catalog_artifact(&engine_zip, &entry, &mods_dir).is_err());
        assert!(!mods_dir.join("xinput1_4.dll").exists());

        let partial_zip = tmp.path().join("partial.zip");
        write_zip(&partial_zip, &[("good.asi", b"ok"), ("../evil.dll", b"bad")]);
        let partial_entry = make_entry("partial", "root", "", "good.asi");
        assert!(extract_catalog_artifact(&partial_zip, &partial_entry, &mods_dir).is_err());
        assert!(!mods_dir.join("good.asi").exists());
        assert!(!mods_dir.join(".manifests/catalog-partial.txt").exists());
    }

    #[test]
    fn remove_preserves_user_configs_and_shared_files() {
        let tmp = TempDir::new().unwrap();
        let mods_dir = tmp.path().join("mods");
        let presets_dir = tmp.path().join("presets");
        fs::create_dir_all(mods_dir.join("MangoMenu")).unwrap();
        fs::write(mods_dir.join("MangoMenu/settings.ini"), b"lang=ar\n").unwrap();
        fs::write(mods_dir.join("shared.dll"), b"shared").unwrap();
        fs::write(mods_dir.join("only_a.asi"), b"a").unwrap();

        let mut state = CatalogState::default();
        state.installed.insert(
            "a".into(),
            InstalledCatalogMod {
                version: "1.0".into(),
                enabled: true,
                files: vec![
                    "MangoMenu/settings.ini".into(),
                    "shared.dll".into(),
                    "only_a.asi".into(),
                ],
                requires_engines: vec!["vise-host".into()],
                exclusive_group: None,
            },
        );
        state.installed.insert(
            "b".into(),
            InstalledCatalogMod {
                version: "1.0".into(),
                enabled: true,
                files: vec!["shared.dll".into()],
                requires_engines: vec!["vise-host".into()],
                exclusive_group: None,
            },
        );
        write_state(&mods_dir, &state).unwrap();

        remove_catalog_mod_in_dir(&mods_dir, &presets_dir, "a").unwrap();
        assert!(!mods_dir.join("only_a.asi").exists());
        assert!(mods_dir.join("MangoMenu/settings.ini").is_file());
        assert!(mods_dir.join("shared.dll").is_file());
        assert!(!read_state(&mods_dir).installed.contains_key("a"));
    }

    #[test]
    fn v2_manifest_requires_schema_2_and_min_launcher_version() {
        let mut manifest = CatalogManifest {
            schema_version: 1,
            min_launcher_version: Some("0.7.0".into()),
            generated_at: "2026-12-20T00:00:00Z".into(),
            catalog_version: "2026.12.20.2".into(),
            mods: vec![make_entry("demo", "root", "", "demo.asi")],
        };
        assert!(validate_manifest_entries(&manifest, false, true).is_err());

        manifest.schema_version = 2;
        manifest.min_launcher_version = None;
        assert!(validate_manifest_entries(&manifest, false, true).is_err());

        manifest.min_launcher_version = Some("   ".into());
        assert!(validate_manifest_entries(&manifest, false, true).is_err());

        manifest.min_launcher_version = Some("0.7.0".into());
        assert!(validate_manifest_entries(&manifest, false, true).is_ok());

        // Cached legacy v1 manifest omitting schemaVersion defaults to 1.
        let legacy_json = r#"{"generatedAt":"2026-12-20T00:00:00Z","catalogVersion":"1","mods":[]}"#;
        let parsed: CatalogManifest = serde_json::from_str(legacy_json).unwrap();
        assert_eq!(parsed.schema_version, 1);
        assert!(parsed.min_launcher_version.is_none());
    }

    #[test]
    fn vise_tree_preserves_plugins_directory() {
        let tmp = TempDir::new().unwrap();
        let mods_dir = tmp.path().join("mods");
        fs::create_dir_all(&mods_dir).unwrap();

        let zip_path = tmp.path().join("vicelife.zip");
        write_zip(
            &zip_path,
            &[
                ("plugins/vicelife_wallet.asi", b"wallet"),
                ("scripts/vicelife/main.luau", b"return"),
            ],
        );
        let entry = make_entry("vice-life", "vise_tree", "", "vicelife_wallet.asi");
        let files = extract_catalog_artifact(&zip_path, &entry, &mods_dir).unwrap();
        assert!(files.contains(&"plugins/vicelife_wallet.asi".to_owned()));
        assert!(files.contains(&"scripts/vicelife/main.luau".to_owned()));
        assert!(mods_dir.join("plugins/vicelife_wallet.asi").is_file());
        assert!(!mods_dir.join("vicelife_wallet.asi").exists());
    }

    #[test]
    fn preserved_user_configs_skipped_are_excluded_from_installed_files() {
        let tmp = TempDir::new().unwrap();
        let mods_dir = tmp.path().join("mods");
        fs::create_dir_all(mods_dir.join("MangoMenu")).unwrap();
        fs::write(mods_dir.join("MangoMenu/settings.ini"), b"user=1\n").unwrap();
        fs::write(mods_dir.join("modmee.ini"), b"user=2\n").unwrap();

        let zip_path = tmp.path().join("mod.zip");
        write_zip(
            &zip_path,
            &[
                ("MangoMenu/settings.ini", b"default=0\n"),
                ("modmee.ini", b"default=0\n"),
                ("modmee.asi", b"asi"),
            ],
        );
        let entry = make_entry("modmee-editor", "root", "", "modmee.asi");
        let files = extract_catalog_artifact(&zip_path, &entry, &mods_dir).unwrap();
        assert_eq!(files, vec!["plugins/modmee.asi"]);
        assert!(mods_dir.join("plugins/modmee.asi").is_file());
        assert!(!mods_dir.join("plugins/modmee.ini").exists());
        assert_eq!(
            fs::read_to_string(mods_dir.join("MangoMenu/settings.ini")).unwrap(),
            "user=1\n"
        );
        assert_eq!(
            fs::read_to_string(mods_dir.join("modmee.ini")).unwrap(),
            "user=2\n"
        );
    }

    #[test]
    fn prune_retired_catalog_entries_removes_menus_without_deleting_asi() {
        let tmp = TempDir::new().unwrap();
        let mods_dir = tmp.path().join("mods");
        fs::create_dir_all(&mods_dir).unwrap();
        fs::write(mods_dir.join("MangoMenu.asi"), b"builtin").unwrap();

        let mut state = CatalogState::default();
        for id in ["mango-menu", "vise-menu", "nofilter"] {
            state.installed.insert(
                id.into(),
                InstalledCatalogMod {
                    version: "1.0".into(),
                    enabled: true,
                    files: vec![format!("{id}.asi")],
                    requires_engines: vec!["vise-host".into()],
                    exclusive_group: None,
                },
            );
        }
        write_state(&mods_dir, &state).unwrap();

        let pruned = prune_retired_catalog_entries(&mods_dir, &["nofilter"]).unwrap();
        assert!(pruned.contains(&"mango-menu".to_owned()));
        assert!(pruned.contains(&"vise-menu".to_owned()));
        assert_eq!(pruned.len(), 2);

        let after = read_state(&mods_dir);
        assert!(after.installed.contains_key("nofilter"));
        assert!(!after.installed.contains_key("mango-menu"));
        assert!(!after.installed.contains_key("vise-menu"));
        assert!(mods_dir.join("MangoMenu.asi").is_file());
    }

    #[test]
    fn ensure_vise_core_files_copies_all_profile_jsons_and_preserves_ini() {
        let tmp = TempDir::new().unwrap();
        let mods_dir = tmp.path().join("mods");
        let presets_dir = tmp.path().join("presets");
        let host_preset = presets_dir.join("companions/vise-host");
        fs::create_dir_all(&mods_dir).unwrap();
        fs::create_dir_all(host_preset.join("profiles")).unwrap();
        fs::write(presets_dir.join("xinput1_4.dll"), b"xinput").unwrap();
        fs::write(host_preset.join("ViceHook.dll"), b"hook").unwrap();
        fs::write(host_preset.join("vise_core.dll"), b"core").unwrap();
        fs::write(host_preset.join("vise-bundle.json"), b"{\"version\":\"0.9.1\"}").unwrap();
        fs::write(host_preset.join("vise.ini"), b"[vise]\nplugins_dir = plugins\n").unwrap();
        fs::write(host_preset.join("profiles/1.0.2.1.json"), b"{\"build\":\"1.0.2.1\"}").unwrap();
        fs::write(host_preset.join("profiles/natives.1.0.2.1.json"), b"{\"natives\":[]}").unwrap();
        fs::write(host_preset.join("profiles/extra.json"), b"{}").unwrap();

        // Pre-existing user vise.ini must not be overwritten.
        fs::write(mods_dir.join("vise.ini"), b"[vise]\nlog_level = trace\n").unwrap();

        ensure_vise_core_files(&mods_dir, &presets_dir).unwrap();

        assert!(mods_dir.join("xinput1_4.dll").is_file());
        assert!(mods_dir.join("ViceHook.dll").is_file());
        assert!(mods_dir.join("vise_core.dll").is_file());
        assert!(mods_dir.join("vise-bundle.json").is_file());
        assert!(mods_dir.join("profiles/1.0.2.1.json").is_file());
        assert!(mods_dir.join("profiles/natives.1.0.2.1.json").is_file());
        assert!(mods_dir.join("profiles/extra.json").is_file());
        assert_eq!(
            fs::read_to_string(mods_dir.join("vise.ini")).unwrap(),
            "[vise]\nlog_level = trace\n"
        );
    }

    #[test]
    fn remove_vise_core_files_preserves_user_vise_ini() {
        let tmp = TempDir::new().unwrap();
        let mods_dir = tmp.path().join("mods");
        fs::create_dir_all(mods_dir.join("profiles")).unwrap();
        fs::write(mods_dir.join("xinput1_4.dll"), b"xinput").unwrap();
        fs::write(mods_dir.join("ViceHook.dll"), b"hook").unwrap();
        fs::write(mods_dir.join("vise_core.dll"), b"core").unwrap();
        fs::write(mods_dir.join("vise-bundle.json"), b"{}").unwrap();
        fs::write(mods_dir.join("profiles/1.0.2.1.json"), b"{}").unwrap();
        fs::write(mods_dir.join("profiles/natives.1.0.2.1.json"), b"{}").unwrap();
        fs::write(mods_dir.join("vise.ini"), b"[vise]\ncustom_user = keep\n").unwrap();

        remove_vise_core_files(&mods_dir).unwrap();

        assert!(!mods_dir.join("xinput1_4.dll").exists());
        assert!(!mods_dir.join("ViceHook.dll").exists());
        assert!(!mods_dir.join("vise_core.dll").exists());
        assert!(!mods_dir.join("vise-bundle.json").exists());
        assert!(!mods_dir.join("profiles/1.0.2.1.json").exists());
        assert!(!mods_dir.join("profiles/natives.1.0.2.1.json").exists());
        assert!(mods_dir.join("vise.ini").is_file());
        assert_eq!(
            fs::read_to_string(mods_dir.join("vise.ini")).unwrap(),
            "[vise]\ncustom_user = keep\n"
        );
    }

    #[test]
    fn luau_companions_stashed_per_file_and_restored_cleanly() {
        let tmp = TempDir::new().unwrap();
        let mods_dir = tmp.path().join("mods");
        let presets_dir = tmp.path().join("presets");
        let host_preset = presets_dir.join("companions/vise-host");
        fs::create_dir_all(host_preset.join("plugins")).unwrap();
        fs::create_dir_all(host_preset.join("scripts/lib")).unwrap();
        fs::write(presets_dir.join("xinput1_4.dll"), b"xinput").unwrap();
        fs::write(host_preset.join("ViceHook.dll"), b"hook").unwrap();
        fs::write(host_preset.join("vise_core.dll"), b"core").unwrap();
        fs::write(host_preset.join("plugins/vise-luau.asi"), b"luau-asi").unwrap();
        fs::write(host_preset.join("vise.ini"), b"[vise]\nplugins_dir = plugins\nenable_luau_watch = false\n").unwrap();
        for rel in LUAU_STDLIB_FILES {
            let p = host_preset.join(rel);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(&p, rel.as_bytes()).unwrap();
        }

        // Enable a Luau mod: plugins/vise-luau.asi + all stdlib files copied, watch = true.
        fs::create_dir_all(mods_dir.join("scripts")).unwrap();
        fs::write(mods_dir.join("scripts/user_mod.luau"), b"return").unwrap();
        let active = reconcile_engines(&mods_dir, &presets_dir).unwrap();
        assert_eq!(active, vec!["vise-host", "vise-luau"]);
        assert!(mods_dir.join("plugins/vise-luau.asi").is_file());
        for rel in LUAU_STDLIB_FILES {
            assert!(mods_dir.join(rel).is_file(), "missing active stdlib {rel}");
        }
        assert!(
            fs::read_to_string(mods_dir.join("vise.ini"))
                .unwrap()
                .contains("enable_luau_watch = true")
        );

        // Disable Luau mod (0 Luau mods active): stashed per-file into disabled/.companions/, watch = false.
        fs::remove_file(mods_dir.join("scripts/user_mod.luau")).unwrap();
        fs::write(mods_dir.join("custom.asi"), b"keep-host").unwrap();
        let active = reconcile_engines(&mods_dir, &presets_dir).unwrap();
        assert_eq!(active, vec!["vise-host"]);
        assert!(!mods_dir.join("plugins/vise-luau.asi").exists());
        assert!(
            mods_dir
                .join(COMPANIONS_STASH_DIR)
                .join("plugins/vise-luau.asi")
                .is_file()
        );
        for rel in LUAU_STDLIB_FILES {
            assert!(!mods_dir.join(rel).exists(), "stdlib {rel} should be stashed");
            assert!(
                mods_dir.join(COMPANIONS_STASH_DIR).join(rel).is_file(),
                "missing stashed stdlib {rel}"
            );
        }
        assert!(
            fs::read_to_string(mods_dir.join("vise.ini"))
                .unwrap()
                .contains("enable_luau_watch = false")
        );

        // Re-enable a Luau mod: restored cleanly from stash, watch = true.
        fs::write(mods_dir.join("scripts/user_mod.luau"), b"return").unwrap();
        let active = reconcile_engines(&mods_dir, &presets_dir).unwrap();
        assert_eq!(active, vec!["vise-host", "vise-luau"]);
        assert!(mods_dir.join("plugins/vise-luau.asi").is_file());
        for rel in LUAU_STDLIB_FILES {
            assert!(mods_dir.join(rel).is_file(), "stdlib {rel} should be restored");
        }
        assert!(
            fs::read_to_string(mods_dir.join("vise.ini"))
                .unwrap()
                .contains("enable_luau_watch = true")
        );
    }

    #[test]
    fn quarantine_retired_v3_mods_moves_non_destructively() {
        let tmp = TempDir::new().unwrap();
        let mods_dir = tmp.path().join("mods");
        fs::create_dir_all(mods_dir.join("plugins")).unwrap();
        fs::create_dir_all(mods_dir.join("scripts")).unwrap();

        // Loose kept files must stay untouched
        fs::write(mods_dir.join("NativeFirstPerson.asi"), b"nfp").unwrap();
        fs::write(mods_dir.join("plugins/gtavi_minimap_speedometer.asi"), b"speedo").unwrap();

        // Catalog-tracked retired mod (active) + kept mods (one active, one stashed)
        fs::write(mods_dir.join("scripts/modmee.luau"), b"modmee").unwrap();
        fs::write(mods_dir.join("scripts/spotify_radio.luau"), b"spotify").unwrap();
        let stashed_nq = mods_dir
            .join(CATALOG_STASH_DIR)
            .join("native-quit/NativeQuit.asi");
        fs::create_dir_all(stashed_nq.parent().unwrap()).unwrap();
        fs::write(&stashed_nq, b"nq").unwrap();

        // Non-retired mod must stay untouched
        fs::write(mods_dir.join("scripts/keep_me.luau"), b"keep").unwrap();

        let mut state = CatalogState::default();
        state.installed.insert(
            "modmee".into(),
            InstalledCatalogMod {
                version: "1.0".into(),
                enabled: true,
                files: vec!["scripts/modmee.luau".into()],
                requires_engines: vec!["vise-host".into(), "vise-luau".into()],
                exclusive_group: None,
            },
        );
        state.installed.insert(
            "spotify-radio".into(),
            InstalledCatalogMod {
                version: "1.0".into(),
                enabled: true,
                files: vec!["scripts/spotify_radio.luau".into()],
                requires_engines: vec!["vise-host".into(), "vise-luau".into()],
                exclusive_group: None,
            },
        );
        state.installed.insert(
            "native-quit".into(),
            InstalledCatalogMod {
                version: "1.0".into(),
                enabled: false,
                files: vec!["NativeQuit.asi".into()],
                requires_engines: vec!["vise-host".into()],
                exclusive_group: None,
            },
        );
        state.installed.insert(
            "keep-me".into(),
            InstalledCatalogMod {
                version: "1.0".into(),
                enabled: true,
                files: vec!["scripts/keep_me.luau".into()],
                requires_engines: vec!["vise-host".into(), "vise-luau".into()],
                exclusive_group: None,
            },
        );
        write_state(&mods_dir, &state).unwrap();

        let moved = quarantine_retired_v3_mods(&mods_dir).unwrap();
        assert_eq!(moved.len(), 1);

        let q = mods_dir.join(RETIRED_V3_DIR);
        assert!(!mods_dir.join("scripts/modmee.luau").exists());
        assert_eq!(
            fs::read(q.join("modmee/scripts/modmee.luau")).unwrap(),
            b"modmee"
        );

        // Kept mods and loose ASIs remain intact
        assert!(mods_dir.join("NativeFirstPerson.asi").is_file());
        assert!(mods_dir.join("plugins/gtavi_minimap_speedometer.asi").is_file());
        assert!(mods_dir.join("scripts/spotify_radio.luau").is_file());
        assert!(stashed_nq.is_file());
        assert!(mods_dir.join("scripts/keep_me.luau").is_file());
        let after = read_state(&mods_dir);
        assert!(after.installed.contains_key("keep-me"));
        assert!(after.installed.contains_key("spotify-radio"));
        assert!(after.installed.contains_key("native-quit"));
        assert!(!after.installed.contains_key("modmee"));
    }

    #[test]
    fn quarantine_retired_v3_mods_skips_path_traversal_entries() {
        let temp = tempfile::tempdir().unwrap();
        let mods_dir = temp.path().join("mods");
        fs::create_dir_all(&mods_dir).unwrap();
        let outside = temp.path().join("outside.txt");
        fs::write(&outside, b"do-not-move").unwrap();

        let mut state = CatalogState::default();
        state.installed.insert(
            "native-quit".into(),
            InstalledCatalogMod {
                version: "1.0".into(),
                enabled: true,
                files: vec!["../outside.txt".into()],
                requires_engines: vec!["vise-host".into()],
                exclusive_group: None,
            },
        );
        write_state(&mods_dir, &state).unwrap();

        let moved = quarantine_retired_v3_mods(&mods_dir).unwrap();
        assert!(moved.is_empty());
        assert_eq!(fs::read(&outside).unwrap(), b"do-not-move");
        assert!(!mods_dir.join(RETIRED_V3_DIR).exists());
    }

    #[test]
    fn root_asi_routes_to_plugins_under_vise_host_while_dll_stays_root() {
        assert_eq!(
            map_archive_dest("NativeFirstPerson.asi", "root", true).unwrap(),
            Some("plugins/NativeFirstPerson.asi".into())
        );
        assert_eq!(
            map_archive_dest("gtavi_minimap_speedometer.asi", "root", true).unwrap(),
            Some("plugins/gtavi_minimap_speedometer.asi".into())
        );
        assert_eq!(
            map_archive_dest("load-where-saved.asi", "vise_tree", true).unwrap(),
            Some("plugins/load-where-saved.asi".into())
        );
        assert_eq!(
            map_archive_dest("companion-pets.dll", "root", true).unwrap(),
            Some("companion-pets.dll".into())
        );
        assert_eq!(
            map_archive_dest("MangoMenu.asi", "root", true).unwrap(),
            Some("MangoMenu.asi".into())
        );
        assert_eq!(
            map_archive_dest("NativeFirstPerson.asi", "root", false).unwrap(),
            Some("NativeFirstPerson.asi".into())
        );
    }

    #[test]
    fn reconcile_engines_relocates_root_asi_to_plugins_and_updates_state() {
        let temp = tempfile::tempdir().unwrap();
        let mods_dir = temp.path().join("mods");
        let presets_dir = temp.path().join("presets");
        let host_preset = presets_dir.join("companions").join("vise-host");
        fs::create_dir_all(&host_preset).unwrap();
        fs::create_dir_all(&mods_dir).unwrap();

        fs::write(mods_dir.join("xinput1_4.dll"), b"xi").unwrap();
        fs::write(mods_dir.join("ViceHook.dll"), b"vh").unwrap();
        fs::write(mods_dir.join("vise_core.dll"), b"vc").unwrap();
        fs::write(mods_dir.join("vise.ini"), b"[vise]\nplugins_dir = plugins\n").unwrap();
        fs::write(mods_dir.join("NativeFirstPerson.asi"), b"nfp").unwrap();
        fs::write(mods_dir.join("NativeFirstPerson.ini"), b"fov=90").unwrap();
        fs::write(mods_dir.join("companion-pets.dll"), b"pets").unwrap();
        fs::write(mods_dir.join("MangoMenu.asi"), b"mango").unwrap();

        let mut state = CatalogState::default();
        state.installed.insert(
            "native-first-person".into(),
            InstalledCatalogMod {
                version: "0.2.2".into(),
                enabled: true,
                files: vec!["NativeFirstPerson.asi".into(), "NativeFirstPerson.ini".into()],
                requires_engines: vec!["vise-host".into()],
                exclusive_group: None,
            },
        );
        write_state(&mods_dir, &state).unwrap();

        let active = reconcile_engines(&mods_dir, &presets_dir).unwrap();
        assert!(active.iter().any(|e| e == "vise-host"));
        assert!(!mods_dir.join("NativeFirstPerson.asi").exists());
        assert!(mods_dir.join("plugins/NativeFirstPerson.asi").is_file());
        assert!(mods_dir.join("plugins/NativeFirstPerson.ini").is_file());
        assert!(mods_dir.join("companion-pets.dll").is_file());
        assert!(mods_dir.join("MangoMenu.asi").is_file());

        let updated = read_state(&mods_dir);
        let files = &updated.installed["native-first-person"].files;
        assert!(files.iter().any(|f| f == "plugins/NativeFirstPerson.asi"));
    }

    #[test]
    fn resolve_catalog_mods_dir_redirects_to_vault_when_migrated() {
        let temp = tempfile::tempdir().unwrap();
        let mods_dir = temp.path().join("mods");
        let vault_dir = temp.path().join("mods-vault");
        fs::create_dir_all(&mods_dir).unwrap();
        fs::create_dir_all(&vault_dir).unwrap();

        assert_eq!(resolve_catalog_mods_dir(&mods_dir), mods_dir);

        fs::write(vault_dir.join(MIGRATED_V3_ISOLATION_MARKER), b"ok").unwrap();
        assert_eq!(resolve_catalog_mods_dir(&mods_dir), vault_dir);
        assert_eq!(resolve_catalog_mods_dir(&vault_dir), vault_dir);
        assert_eq!(
            state_path(&mods_dir),
            vault_dir.join(CATALOG_STATE_FILE)
        );
    }

    #[test]
    fn legacy_plugin_mod_toggles_and_removes_cleanly() {
        let temp = tempfile::tempdir().unwrap();
        let mods_dir = temp.path().join("mods-vault");
        let presets_dir = temp.path().join("presets");
        let plugins_dir = mods_dir.join("plugins");
        fs::create_dir_all(&plugins_dir).unwrap();
        fs::create_dir_all(&presets_dir).unwrap();

        let asi_path = plugins_dir.join("NativeQuit.asi");
        let ini_path = plugins_dir.join("NativeQuit.ini");
        fs::write(&asi_path, b"fake-asi").unwrap();
        fs::write(&ini_path, b"check_updates = true\n").unwrap();

        let entry = find_manifest_entry("native-quit").unwrap();
        assert_eq!(
            detect_legacy_local_mod_info(&mods_dir, &entry),
            Some((true, "plugins/NativeQuit.asi".to_owned()))
        );

        // Toggle OFF works without "there is no mod named NativeQuit.asi"
        set_catalog_mod_enabled_in_dir(&mods_dir, &presets_dir, "native-quit", false).unwrap();
        assert!(!asi_path.exists());
        let stashed = mods_dir
            .join(CATALOG_STASH_DIR)
            .join("native-quit")
            .join("plugins/NativeQuit.asi");
        assert!(stashed.is_file());
        let st = read_state(&mods_dir);
        assert_eq!(st.installed["native-quit"].enabled, false);
        assert_eq!(st.installed["native-quit"].files, vec!["plugins/NativeQuit.asi"]);

        // Re-enable restores plugins/NativeQuit.asi and disables check_updates in plugins/NativeQuit.ini
        larp_modman::set_all_off(&mods_dir, true).unwrap();
        set_catalog_mod_enabled_in_dir(&mods_dir, &presets_dir, "native-quit", true).unwrap();
        assert!(!larp_modman::is_all_off(&mods_dir));
        assert!(asi_path.is_file());
        let ini_after = fs::read_to_string(&ini_path).unwrap();
        assert!(ini_after.contains("check_updates = false"));

        // Remove cleans active/stashed plugin and state entry while preserving user INI
        remove_catalog_mod_in_dir(&mods_dir, &presets_dir, "native-quit").unwrap();
        assert!(!asi_path.exists());
        assert!(!stashed.exists());
        assert!(!read_state(&mods_dir).installed.contains_key("native-quit"));
        assert!(ini_path.is_file());
    }

    #[test]
    fn legacy_plugin_mod_removes_directly_without_state_entry() {
        let temp = tempfile::tempdir().unwrap();
        let mods_dir = temp.path().join("mods-vault");
        let presets_dir = temp.path().join("presets");
        let plugins_dir = mods_dir.join("plugins");
        fs::create_dir_all(&plugins_dir).unwrap();
        fs::create_dir_all(&presets_dir).unwrap();

        let asi_path = plugins_dir.join("NativeQuit.asi");
        fs::write(&asi_path, b"fake-asi").unwrap();
        remove_catalog_mod_in_dir(&mods_dir, &presets_dir, "native-quit").unwrap();
        assert!(!asi_path.exists());
        assert!(mods_dir.join(larp_modman::REMOVED_DIR).join("NativeQuit.asi").is_file());
    }

    #[test]
    fn legacy_disabled_plugin_mod_detected_and_reenabled() {
        let temp = tempfile::tempdir().unwrap();
        let mods_dir = temp.path().join("mods-vault");
        let presets_dir = temp.path().join("presets");
        let disabled_plugins = mods_dir.join(larp_modman::DISABLED_DIR).join("plugins");
        fs::create_dir_all(&disabled_plugins).unwrap();
        fs::create_dir_all(&presets_dir).unwrap();

        fs::write(disabled_plugins.join("NativeQuit.asi"), b"fake-asi").unwrap();
        let entry = find_manifest_entry("native-quit").unwrap();
        assert_eq!(
            detect_legacy_local_mod_info(&mods_dir, &entry),
            Some((false, "plugins/NativeQuit.asi".to_owned()))
        );

        set_catalog_mod_enabled_in_dir(&mods_dir, &presets_dir, "native-quit", true).unwrap();
        assert!(mods_dir.join("plugins/NativeQuit.asi").is_file());
        assert!(!disabled_plugins.join("NativeQuit.asi").exists());
    }
}
