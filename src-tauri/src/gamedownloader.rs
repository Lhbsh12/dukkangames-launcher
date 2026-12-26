use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    fs::{self, File, OpenOptions},
    io::{Read, Seek, SeekFrom, Write},
    path::{Component, Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, anyhow, ensure};
use futures_util::StreamExt;
use reqwest::{Client, RequestBuilder};
use ring::{
    rand::{SecureRandom, SystemRandom},
    signature::{ED25519, UnparsedPublicKey},
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use crate::{
    activation::{ActivationReceipt, atomic_write_bytes, atomic_write_bytes_unsynced},
    installer::{SETUP_VERSION, check_min_client_version, sha256_file_hex},
    preflight::{
        DiskSpaceProvider, FilesystemChecker, MAX_DISK_HEADROOM_BYTES, OsSystemProvider,
        RESUME_MIN_DISK_HEADROOM_BYTES, format_gb, is_fat32_or_fat, probe_mirrors,
        remaining_space_needed_with_cap, required_space_with_headroom, validate_target_filesystem,
    },
    storage::has_reparse_component,
    telemetry::{TelemetryReport, sanitize_host_label, send_telemetry_with_receipt},
};

pub fn should_attach_receipt_url(url: &str) -> bool {
    reqwest::Url::parse(url).ok().is_some_and(|u| {
        u.host_str().is_some_and(|host| {
            let h = host.to_ascii_lowercase();
            h == "dukkangames.com"
                || h.ends_with(".dukkangames.com")
                || h == "127.0.0.1"
                || h == "localhost"
                || h == "[::1]"
        })
    })
}

fn attach_receipt_header(
    req: RequestBuilder,
    url: &str,
    receipt: Option<&ActivationReceipt>,
) -> RequestBuilder {
    if let Some(r) = receipt
        && r.signature.as_deref().is_some_and(|s| !s.is_empty())
        && should_attach_receipt_url(url)
        && let Ok(encoded) = crate::activation::encode_receipt_header(r)
    {
        return req.header("X-Dukkan-Receipt", encoded);
    }
    req
}

struct SleepLockGuard;

impl SleepLockGuard {
    fn acquire() -> Self {
        #[cfg(windows)]
        {
            const ES_CONTINUOUS: u32 = 0x8000_0000;
            const ES_SYSTEM_REQUIRED: u32 = 0x0000_0001;
            #[link(name = "kernel32")]
            unsafe extern "system" {
                fn SetThreadExecutionState(es_flags: u32) -> u32;
            }
            unsafe {
                let _ = SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED);
            }
        }
        Self
    }
}

impl Drop for SleepLockGuard {
    fn drop(&mut self) {
        #[cfg(windows)]
        {
            const ES_CONTINUOUS: u32 = 0x8000_0000;
            #[link(name = "kernel32")]
            unsafe extern "system" {
                fn SetThreadExecutionState(es_flags: u32) -> u32;
            }
            unsafe {
                let _ = SetThreadExecutionState(ES_CONTINUOUS);
            }
        }
    }
}

pub const MANIFEST_PUBLIC_KEY: &[u8; 32] = include_bytes!("../keys/manifest-signing.pub");
pub const DEFAULT_CHUNK_SIZE: u64 = 16 * 1024 * 1024; // 16 MB (matches dukkan-cdn edge cache max)

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ManifestMirror {
    pub url: String,
    pub priority: u32,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ManifestFile {
    pub path: String,
    pub size: u64,
    pub sha256: String,
    #[serde(default = "default_true")]
    pub critical: bool,
    pub mirrors: Vec<ManifestMirror>,
}

fn default_true() -> bool {
    true
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GameManifestV2 {
    pub schema_version: u32,
    pub game_id: String,
    pub data_version: String,
    pub total_bytes: u64,
    pub min_client_version: String,
    pub files: Vec<ManifestFile>,
    pub roots_hash: String,
    pub signature: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum DownloadMode {
    Full,
    CriticalOnly,
}

#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum FileJournalStatus {
    Pending,
    Partial,
    Verified,
    Deferred,
    Quarantined,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FileJournalEntry {
    pub path: String,
    pub size: u64,
    pub sha256: String,
    pub status: FileJournalStatus,
    pub chunk_size: u64,
    pub completed_chunks: BTreeSet<u64>,
    #[serde(default)]
    pub chunk_progress: BTreeMap<u64, u64>,
    pub bytes_committed: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub etag: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DownloadStateJournal {
    pub version: u32,
    pub game_id: String,
    pub data_version: String,
    pub roots_hash: String,
    pub files: BTreeMap<String, FileJournalEntry>,
    pub updated_at_ms: u128,
}

#[derive(Clone)]
pub struct DownloaderConfig {
    pub chunk_size: u64,
    pub max_concurrency: usize,
    pub breaker_threshold: u32,
    pub breaker_cooldown: Duration,
    pub backoff_base: Duration,
    pub retries_per_host: u32,
    pub request_timeout: Duration,
    pub stall_idle_timeout: Duration,
    pub slow_chunk_grace: Duration,
    pub slow_chunk_min_bps: u64,
    pub journal_flush_interval: Duration,
    pub current_client_version: String,
    pub api_base: Option<String>,
    pub activation_receipt: Option<ActivationReceipt>,
    pub fs_checker: Arc<dyn FilesystemChecker>,
    pub space_provider: Arc<dyn DiskSpaceProvider>,
}

pub const DEFAULT_DL_CONCURRENCY: usize = 8;
pub const MIN_DL_CONCURRENCY: usize = 1;
pub const MAX_DL_CONCURRENCY: usize = 16;

fn clamp_dl_concurrency(val: usize) -> usize {
    val.clamp(MIN_DL_CONCURRENCY, MAX_DL_CONCURRENCY)
}

fn resolve_default_dl_concurrency() -> usize {
    std::env::var("DUKKAN_DL_CONCURRENCY")
        .ok()
        .and_then(|s| s.trim().parse::<usize>().ok())
        .map(clamp_dl_concurrency)
        .unwrap_or(DEFAULT_DL_CONCURRENCY)
}

impl Default for DownloaderConfig {
    fn default() -> Self {
        Self {
            chunk_size: DEFAULT_CHUNK_SIZE,
            max_concurrency: resolve_default_dl_concurrency(),
            breaker_threshold: 3,
            breaker_cooldown: Duration::from_secs(600),
            backoff_base: Duration::from_secs(1),
            retries_per_host: 3,
            request_timeout: Duration::from_secs(15),
            stall_idle_timeout: Duration::from_secs(8),
            slow_chunk_grace: Duration::from_secs(6),
            slow_chunk_min_bps: 128 * 1024,
            journal_flush_interval: Duration::from_secs(10),
            current_client_version: SETUP_VERSION.to_owned(),
            api_base: Some(crate::activation::DEFAULT_API_BASE.to_owned()),
            activation_receipt: None,
            fs_checker: Arc::new(OsSystemProvider),
            space_provider: Arc::new(OsSystemProvider),
        }
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DownloadProgressEvent {
    pub current_file: String,
    pub files_done: usize,
    pub files_total: usize,
    pub bytes_done: u64,
    pub total_bytes: u64,
    pub active_host: String,
    pub stage: String,
    pub speed_bps: u64,
    pub eta_seconds: Option<u64>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DownloadOutcome {
    pub status: String, // "completed" | "selective_completed" | "paused_disk_full" | "update_required" | "rejected_fat32" | "failed"
    pub degradation_step: u8,
    pub verify_result: String,
    pub files_verified: usize,
    pub files_deferred: usize,
    pub files_repaired: usize,
    pub bytes_transferred: u64,
    pub total_bytes: u64,
    pub mirror_switches: u32,
    pub retry_count: u32,
    pub host_used: String,
    pub quarantined_files: Vec<String>,
    pub deficit_bytes: Option<u64>,
    pub message_en: String,
    pub message_ar: String,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VerifyRepairReport {
    pub ok: bool,
    pub cancelled: bool,
    pub update_required: bool,
    #[serde(default)]
    pub auth_failed: bool,
    pub verified_ok: usize,
    pub repaired: usize,
    pub fetched_deferred: usize,
    pub missing_unrepaired: usize,
    pub quarantined_files: Vec<String>,
    pub bytes_transferred: u64,
    pub mirror_switches: u32,
    pub retry_count: u32,
    pub host_used: String,
    pub message_en: String,
    pub message_ar: String,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OfflineBundleInfo {
    pub found: bool,
    pub bundle_dir: String,
    pub has_manifest: bool,
    pub game_id: Option<String>,
    pub data_version: Option<String>,
    pub file_count: usize,
    pub total_bytes: u64,
}

const SLOW_FALLBACK_THRESHOLD: u32 = 2;
const SLOW_FALLBACK_COOLDOWN: Duration = Duration::from_secs(180);

#[derive(Clone, Debug, Default)]
struct HostState {
    consecutive_errors: u32,
    cooled_until: Option<Instant>,
    consecutive_slow_aborts: u32,
    slow_fallback_until: Option<Instant>,
}

pub struct HostHealthPool {
    states: BTreeMap<String, HostState>,
    threshold: u32,
    cooldown: Duration,
}

impl HostHealthPool {
    pub fn new(threshold: u32, cooldown: Duration) -> Self {
        Self {
            states: BTreeMap::new(),
            threshold: threshold.max(1),
            cooldown,
        }
    }

    pub fn host_key(url: &str) -> String {
        if let Ok(parsed) = reqwest::Url::parse(url) {
            if let Some(host) = parsed.host_str() {
                return match parsed.port() {
                    Some(port) => format!("{}:{}", host.to_ascii_lowercase(), port),
                    None => host.to_ascii_lowercase(),
                };
            }
        }
        url.to_owned()
    }

    pub fn is_in_cooldown(&self, host_key: &str) -> bool {
        self.states
            .get(host_key)
            .and_then(|s| s.cooled_until)
            .is_some_and(|until| Instant::now() < until)
    }

    pub fn needs_half_open_probe(&self, host_key: &str) -> bool {
        self.states
            .get(host_key)
            .and_then(|s| s.cooled_until)
            .is_some_and(|until| Instant::now() >= until)
    }

    pub fn is_in_slow_fallback(&self, host_key: &str) -> bool {
        self.states
            .get(host_key)
            .and_then(|s| s.slow_fallback_until)
            .is_some_and(|until| Instant::now() < until)
    }

    pub fn record_success(&mut self, host_key: &str) {
        let entry = self.states.entry(host_key.to_owned()).or_default();
        entry.consecutive_errors = 0;
        entry.cooled_until = None;
    }

    /// Tracks consecutive slow-stream events on a host; once threshold is reached, enables
    /// slow-line fallback so remaining chunks stop mid-stream aborting on steady slow links.
    pub fn record_slow_event(&mut self, host_key: &str) -> bool {
        let entry = self.states.entry(host_key.to_owned()).or_default();
        entry.consecutive_slow_aborts = entry.consecutive_slow_aborts.saturating_add(1);
        if entry.consecutive_slow_aborts >= SLOW_FALLBACK_THRESHOLD {
            entry.slow_fallback_until = Some(Instant::now() + SLOW_FALLBACK_COOLDOWN);
            true
        } else {
            false
        }
    }

    pub fn clear_slow_fallback(&mut self, host_key: &str) {
        if let Some(entry) = self.states.get_mut(host_key) {
            entry.consecutive_slow_aborts = 0;
            entry.slow_fallback_until = None;
        }
    }

    /// Returns true if this error just tripped the circuit breaker.
    pub fn record_failure(&mut self, host_key: &str) -> bool {
        let entry = self.states.entry(host_key.to_owned()).or_default();
        entry.consecutive_errors = entry.consecutive_errors.saturating_add(1);
        if entry.consecutive_errors >= self.threshold {
            entry.cooled_until = Some(Instant::now() + self.cooldown);
            true
        } else {
            false
        }
    }
}

fn now_unix_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

fn is_sha256_lower(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

pub fn validate_relative_path(rel_path: &str) -> Result<()> {
    ensure!(
        !rel_path.is_empty() && rel_path.len() <= 512,
        "Invalid manifest path length"
    );
    ensure!(
        !rel_path.starts_with('/') && !rel_path.contains('\\') && !rel_path.contains(':'),
        "Manifest path must be relative POSIX without drive letters or backslashes: {rel_path}"
    );
    ensure!(
        !rel_path.bytes().any(|b| b < 0x20 || b == 0x7f),
        "Manifest path contains control characters: {rel_path}"
    );
    for seg in rel_path.split('/') {
        ensure!(
            !seg.is_empty() && seg != "." && seg != "..",
            "Manifest path contains unsafe segment: {rel_path}"
        );
    }
    Ok(())
}

fn ensure_no_reparse(path: &Path) -> Result<()> {
    ensure!(
        !has_reparse_component(path),
        "Refusing path containing reparse point or symlink: {}",
        path.display()
    );
    Ok(())
}

pub fn safe_join(root: &Path, rel_path: &str) -> Result<PathBuf> {
    validate_relative_path(rel_path)?;
    ensure_no_reparse(root)?;
    let mut dest = root.to_path_buf();
    for seg in rel_path.split('/') {
        let p = Path::new(seg);
        ensure!(
            matches!(p.components().next(), Some(Component::Normal(_))) && p.components().count() == 1,
            "Unsafe path component in {rel_path}"
        );
        dest.push(seg);
    }
    ensure_no_reparse(&dest)?;
    Ok(dest)
}

pub fn compute_roots_hash(files: &[ManifestFile]) -> Result<String> {
    ensure!(!files.is_empty(), "Manifest files array must not be empty");
    let mut sorted: Vec<&ManifestFile> = files.iter().collect();
    sorted.sort_by(|a, b| a.path.as_bytes().cmp(b.path.as_bytes()));

    let mut seen = BTreeSet::new();
    let mut hasher = Sha256::new();
    for file in sorted {
        validate_relative_path(&file.path)?;
        ensure!(
            seen.insert(file.path.as_str()),
            "Duplicate manifest file path: {}",
            file.path
        );
        ensure!(
            is_sha256_lower(&file.sha256),
            "Invalid sha256 hex for {}",
            file.path
        );
        hasher.update(format!("{}\t{}\t{}\n", file.path, file.size, file.sha256).as_bytes());
    }
    Ok(hex::encode(hasher.finalize()))
}

pub fn compute_mirrors_digest(files: &[ManifestFile]) -> Result<String> {
    let mut sorted_files: Vec<&ManifestFile> = files.iter().collect();
    sorted_files.sort_by(|a, b| a.path.as_bytes().cmp(b.path.as_bytes()));

    let mut hasher = Sha256::new();
    for file in sorted_files {
        validate_relative_path(&file.path)?;
        ensure!(
            !file.mirrors.is_empty(),
            "Manifest file {} must define at least one mirror",
            file.path
        );
        let mut sorted_mirrors: Vec<&ManifestMirror> = file.mirrors.iter().collect();
        sorted_mirrors.sort_by(|a, b| {
            a.priority
                .cmp(&b.priority)
                .then_with(|| a.url.as_bytes().cmp(b.url.as_bytes()))
        });
        for m in sorted_mirrors {
            let trimmed = m.url.trim();
            let parsed = reqwest::Url::parse(trimmed)
                .with_context(|| format!("Invalid mirror URL: {}", m.url))?;
            let is_local_http = parsed.scheme() == "http"
                && matches!(
                    parsed.host_str(),
                    Some("127.0.0.1" | "localhost" | "[::1]")
                );
            ensure!(
                parsed.scheme() == "https" || is_local_http,
                "Mirror URL must use HTTPS: {}",
                m.url
            );
            hasher.update(format!("{}\t{}\t{}\n", file.path, m.priority, trimmed).as_bytes());
        }
    }
    Ok(hex::encode(hasher.finalize()))
}

pub fn build_manifest_signing_payload(manifest: &GameManifestV2) -> Result<String> {
    ensure!(
        !manifest.game_id.is_empty() && !manifest.game_id.contains(".."),
        "Invalid manifest gameId"
    );
    ensure!(
        !manifest.data_version.is_empty() && !manifest.data_version.contains(".."),
        "Invalid manifest dataVersion"
    );
    ensure!(
        !manifest.min_client_version.is_empty()
            && !manifest.min_client_version.chars().any(|c| c == '\n' || c == '\r' || c == '\t'),
        "Invalid manifest minClientVersion"
    );
    ensure!(is_sha256_lower(&manifest.roots_hash), "Invalid manifest rootsHash");
    let mirrors_digest = compute_mirrors_digest(&manifest.files)?;
    Ok(format!(
        "dukkan-manifest-v2\n{}\n{}\n{}\n{}\n{}\n{}\n",
        manifest.game_id,
        manifest.data_version,
        manifest.total_bytes,
        manifest.min_client_version,
        manifest.roots_hash,
        mirrors_digest
    ))
}

pub fn verify_manifest_v2(manifest: &GameManifestV2, public_key: &[u8; 32]) -> Result<()> {
    ensure!(
        manifest.schema_version == 2,
        "Unsupported manifest schemaVersion: {}",
        manifest.schema_version
    );
    ensure!(!manifest.files.is_empty(), "Manifest contains zero files");

    let measured_total = manifest
        .files
        .iter()
        .try_fold(0u64, |acc, f| acc.checked_add(f.size))
        .ok_or_else(|| anyhow!("Manifest file size sum overflow"))?;
    ensure!(
        measured_total == manifest.total_bytes,
        "Manifest totalBytes mismatch: declared {}, measured {measured_total}",
        manifest.total_bytes
    );

    let computed_roots = compute_roots_hash(&manifest.files)?;
    ensure!(
        computed_roots == manifest.roots_hash,
        "Manifest rootsHash mismatch"
    );

    ensure!(
        manifest.signature.len() == 128 && manifest.signature.bytes().all(|b| b.is_ascii_hexdigit()),
        "Manifest signature must be 128 hex chars"
    );
    let sig_bytes = hex::decode(&manifest.signature).context("Decoding manifest signature hex")?;
    let payload = build_manifest_signing_payload(manifest)?;
    let verifier = UnparsedPublicKey::new(&ED25519, public_key);
    verifier
        .verify(payload.as_bytes(), &sig_bytes)
        .map_err(|_| anyhow!("Manifest Ed25519 signature verification failed"))?;
    Ok(())
}

pub fn parse_and_verify_manifest(raw_json: &str, public_key: &[u8; 32]) -> Result<GameManifestV2> {
    let manifest: GameManifestV2 =
        serde_json::from_str(raw_json).context("Parsing data-manifest.json")?;
    verify_manifest_v2(&manifest, public_key)?;
    Ok(manifest)
}

const MAX_MANIFEST_BYTES: usize = 16 * 1024 * 1024;

pub async fn fetch_verified_manifest_with_receipt(
    client: &Client,
    manifest_url: &str,
    public_key: &[u8; 32],
    timeout: Duration,
    receipt: Option<&ActivationReceipt>,
) -> Result<GameManifestV2> {
    let parsed = reqwest::Url::parse(manifest_url)
        .with_context(|| format!("Invalid manifest URL: {manifest_url}"))?;
    let is_local = parsed.scheme() == "http"
        && matches!(parsed.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"));
    ensure!(
        parsed.scheme() == "https" || is_local,
        "Manifest URL must use HTTPS: {manifest_url}"
    );
    let req = attach_receipt_header(
        client
            .get(manifest_url)
            .header("User-Agent", format!("DukkanGamesLauncher/{SETUP_VERSION}")),
        manifest_url,
        receipt,
    );
    let resp = req
        .timeout(timeout)
        .send()
        .await
        .with_context(|| format!("Fetching manifest from {manifest_url}"))?
        .error_for_status()
        .context("Manifest endpoint returned HTTP error")?;
    if let Some(len) = resp.content_length() {
        ensure!(
            len <= MAX_MANIFEST_BYTES as u64,
            "Manifest response exceeds size limit ({len} bytes)"
        );
    }
    let mut raw = Vec::new();
    let mut stream = resp.bytes_stream();
    while let Some(chunk_res) = tokio::time::timeout(timeout, stream.next())
        .await
        .map_err(|_| anyhow!("Timed out reading manifest from {manifest_url}"))?
    {
        let chunk = chunk_res.context("Reading manifest response chunk")?;
        ensure!(
            raw.len().saturating_add(chunk.len()) <= MAX_MANIFEST_BYTES,
            "Manifest response exceeded size limit"
        );
        raw.extend_from_slice(&chunk);
    }
    let body = String::from_utf8(raw).context("Manifest response is not valid UTF-8")?;
    parse_and_verify_manifest(&body, public_key)
}

pub async fn fetch_verified_manifest_with_timeout(
    client: &Client,
    manifest_url: &str,
    public_key: &[u8; 32],
    timeout: Duration,
) -> Result<GameManifestV2> {
    fetch_verified_manifest_with_receipt(client, manifest_url, public_key, timeout, None).await
}

pub async fn fetch_verified_manifest(
    client: &Client,
    manifest_url: &str,
    public_key: &[u8; 32],
) -> Result<GameManifestV2> {
    fetch_verified_manifest_with_timeout(client, manifest_url, public_key, Duration::from_secs(20)).await
}

/// Fast non-hashing estimate of bytes already committed on disk (safe for 200 GB preflight checks).
pub fn estimate_committed_bytes(manifest: &GameManifestV2, target_dir: &Path) -> u64 {
    let jpath = journal_path(target_dir);
    let existing = fs::read(&jpath)
        .ok()
        .and_then(|b| serde_json::from_slice::<DownloadStateJournal>(&b).ok())
        .filter(|j| j.game_id == manifest.game_id && j.roots_hash == manifest.roots_hash);

    let mut total = 0u64;
    for mf in &manifest.files {
        if let Ok(final_path) = safe_join(target_dir, &mf.path) {
            if let Ok(meta) = fs::metadata(&final_path) {
                if meta.len() == mf.size {
                    total = total.saturating_add(mf.size);
                    continue;
                }
            }
        }
        if let Some(entry) = existing.as_ref().and_then(|j| j.files.get(&mf.path)) {
            total = total.saturating_add(entry.bytes_committed.min(mf.size));
        }
    }
    total
}

pub fn estimate_committed_bytes_selected(
    manifest: &GameManifestV2,
    target_dir: &Path,
    selected_paths: &BTreeSet<String>,
) -> u64 {
    let jpath = journal_path(target_dir);
    let existing = fs::read(&jpath)
        .ok()
        .and_then(|b| serde_json::from_slice::<DownloadStateJournal>(&b).ok())
        .filter(|j| j.game_id == manifest.game_id && j.roots_hash == manifest.roots_hash);

    let mut total = 0u64;
    for mf in manifest.files.iter().filter(|f| selected_paths.contains(f.path.as_str())) {
        if let Ok(final_path) = safe_join(target_dir, &mf.path) {
            if let Ok(meta) = fs::metadata(&final_path) {
                if meta.len() == mf.size {
                    total = total.saturating_add(mf.size);
                    continue;
                }
            }
        }
        if let Some(entry) = existing.as_ref().and_then(|j| j.files.get(&mf.path)) {
            total = total.saturating_add(entry.bytes_committed.min(mf.size));
        }
    }
    total
}

fn journal_path(target_dir: &Path) -> PathBuf {
    target_dir.join("download-state.json")
}

pub fn load_or_init_journal(
    manifest: &GameManifestV2,
    target_dir: &Path,
    chunk_size: u64,
) -> Result<DownloadStateJournal> {
    let jpath = journal_path(target_dir);
    let existing = fs::read(&jpath)
        .ok()
        .and_then(|b| serde_json::from_slice::<DownloadStateJournal>(&b).ok())
        .filter(|j| j.game_id == manifest.game_id && j.roots_hash == manifest.roots_hash);

    let mut files = BTreeMap::new();
    for mf in &manifest.files {
        let mut entry = existing
            .as_ref()
            .and_then(|j| j.files.get(&mf.path))
            .cloned()
            .unwrap_or_else(|| FileJournalEntry {
                path: mf.path.clone(),
                size: mf.size,
                sha256: mf.sha256.clone(),
                status: FileJournalStatus::Pending,
                chunk_size,
                completed_chunks: BTreeSet::new(),
                chunk_progress: BTreeMap::new(),
                bytes_committed: 0,
                etag: None,
            });
        entry.size = mf.size;
        entry.sha256 = mf.sha256.clone();
        if entry.chunk_size == 0 {
            entry.chunk_size = chunk_size;
        }
        // Fast metadata-only journal alignment: authoritative SHA-256 runs once in the
        // cancellable transfer/verify loops without blocking the async runtime here.
        if entry.status == FileJournalStatus::Verified {
            let valid_size = safe_join(target_dir, &mf.path)
                .ok()
                .and_then(|p| fs::metadata(p).ok())
                .is_some_and(|m| m.len() == mf.size);
            if valid_size {
                entry.bytes_committed = mf.size;
            } else {
                entry.status = FileJournalStatus::Pending;
                entry.completed_chunks.clear();
                entry.chunk_progress.clear();
                entry.bytes_committed = 0;
            }
        }
        files.insert(mf.path.clone(), entry);
    }

    Ok(DownloadStateJournal {
        version: 2,
        game_id: manifest.game_id.clone(),
        data_version: manifest.data_version.clone(),
        roots_hash: manifest.roots_hash.clone(),
        files,
        updated_at_ms: now_unix_ms(),
    })
}

pub fn save_journal(target_dir: &Path, journal: &mut DownloadStateJournal) -> Result<()> {
    journal.updated_at_ms = now_unix_ms();
    let encoded = serde_json::to_vec_pretty(journal)?;
    atomic_write_bytes(&journal_path(target_dir), &encoded)
}

/// Customer-editable files shipped inside the CDN manifest that must never be
/// quarantined or overwritten once present on disk during resume or repair.
fn is_user_mutable_game_file(rel_path: &str) -> bool {
    rel_path
        .replace('\\', "/")
        .eq_ignore_ascii_case("bindings.ini")
}

pub fn journal_committed_bytes(journal: &DownloadStateJournal) -> u64 {
    journal.files.values().map(|f| f.bytes_committed.min(f.size)).sum()
}

pub fn journal_committed_bytes_selected(
    journal: &DownloadStateJournal,
    selected_paths: &BTreeSet<String>,
) -> u64 {
    journal
        .files
        .iter()
        .filter(|(k, _)| selected_paths.contains(k.as_str()))
        .map(|(_, f)| f.bytes_committed.min(f.size))
        .sum()
}

pub fn quarantine_file(target_dir: &Path, source_file: &Path, logical_rel_path: &str) -> Result<PathBuf> {
    let qdir = target_dir.join(".quarantine");
    ensure_no_reparse(target_dir)?;
    ensure_no_reparse(&qdir)?;
    fs::create_dir_all(&qdir)?;
    let safe_name = logical_rel_path.replace(['/', '\\', ':'], "_");
    let ts = now_unix_ms();
    let dest = qdir.join(format!("{ts}-{safe_name}"));
    ensure_no_reparse(source_file)?;
    ensure_no_reparse(&dest)?;
    if source_file.exists() {
        fs::rename(source_file, &dest).or_else(|_| -> Result<()> {
            fs::copy(source_file, &dest)?;
            fs::remove_file(source_file)?;
            Ok(())
        })?;
    }
    Ok(dest)
}

fn part_path_for(target_dir: &Path, rel_path: &str) -> Result<PathBuf> {
    let base = safe_join(target_dir, rel_path)?;
    let mut name = base
        .file_name()
        .map(|n| n.to_os_string())
        .unwrap_or_default();
    name.push(".part");
    let part = base.with_file_name(name);
    ensure_no_reparse(&part)?;
    Ok(part)
}

fn backoff_with_jitter(base: Duration, attempt: u32) -> Duration {
    let shift = attempt.min(3);
    let mul = 1u64 << shift;
    let base_ms = (base.as_millis() as u64).saturating_mul(mul);
    let mut buf = [0u8; 2];
    let _ = SystemRandom::new().fill(&mut buf);
    let jitter_pct = u64::from(buf[0]) % 26; // 0..=25%
    let total_ms = base_ms.saturating_add(base_ms.saturating_mul(jitter_pct) / 100);
    Duration::from_millis(total_ms)
}

pub fn sha256_file_hex_cancellable(
    path: &Path,
    cancel_flag: Option<&AtomicBool>,
) -> Result<Option<String>> {
    if cancel_flag.is_some_and(|c| c.load(Ordering::SeqCst)) {
        return Ok(None);
    }
    let mut file = File::open(path).with_context(|| format!("Opening {}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 256 * 1024];
    loop {
        if cancel_flag.is_some_and(|c| c.load(Ordering::SeqCst)) {
            return Ok(None);
        }
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(Some(hex::encode(hasher.finalize())))
}

const SHA256_READ_BUF_BYTES: usize = 4 * 1024 * 1024; // 4 MiB

pub async fn sha256_file_hex_async_cancellable(
    path: &Path,
    cancel_flag: Option<&AtomicBool>,
) -> Result<Option<String>> {
    sha256_file_hex_async_with_progress(path, cancel_flag, |_| {}).await
}

async fn sha256_file_hex_async_with_progress<F>(
    path: &Path,
    cancel_flag: Option<&AtomicBool>,
    mut on_progress: F,
) -> Result<Option<String>>
where
    F: FnMut(u64),
{
    if cancel_flag.is_some_and(|c| c.load(Ordering::SeqCst)) {
        return Ok(None);
    }
    let path_owned = path.to_path_buf();
    let cancelled = Arc::new(AtomicBool::new(false));
    let cancelled_worker = Arc::clone(&cancelled);
    let bytes_hashed = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let bytes_hashed_worker = Arc::clone(&bytes_hashed);

    let mut handle = tokio::task::spawn_blocking(move || -> Result<Option<String>> {
        let mut file = File::open(&path_owned)
            .with_context(|| format!("Opening {}", path_owned.display()))?;
        let mut hasher = Sha256::new();
        let mut buf = vec![0u8; SHA256_READ_BUF_BYTES];
        let mut total_read = 0u64;
        loop {
            if cancelled_worker.load(Ordering::SeqCst) {
                return Ok(None);
            }
            let n = file.read(&mut buf)?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
            total_read = total_read.saturating_add(n as u64);
            bytes_hashed_worker.store(total_read, Ordering::Relaxed);
        }
        Ok(Some(hex::encode(hasher.finalize())))
    });

    let mut ticker = tokio::time::interval(Duration::from_millis(250));
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut last_reported = 0u64;
    let res = loop {
        tokio::select! {
            biased;
            _ = crate::wait_for_cancel(cancel_flag) => {
                cancelled.store(true, Ordering::SeqCst);
                let _ = handle.await;
                return Ok(None);
            }
            joined = &mut handle => {
                break joined;
            }
            _ = ticker.tick() => {
                if cancel_flag.is_some_and(|c| c.load(Ordering::SeqCst)) {
                    cancelled.store(true, Ordering::SeqCst);
                    let _ = handle.await;
                    return Ok(None);
                }
                let cur = bytes_hashed.load(Ordering::Relaxed);
                if cur > last_reported {
                    last_reported = cur;
                    on_progress(cur);
                }
            }
        }
    };

    let out = res.map_err(|e| anyhow!("SHA-256 task join error: {e}"))??;
    if out.is_some() {
        let final_read = bytes_hashed.load(Ordering::Relaxed);
        if final_read > last_reported {
            on_progress(final_read);
        }
    }
    Ok(out)
}

fn copy_file_cancellable(
    src: &Path,
    dst: &Path,
    cancel_flag: Option<&AtomicBool>,
) -> Result<bool> {
    if cancel_flag.is_some_and(|c| c.load(Ordering::SeqCst)) {
        return Ok(false);
    }
    let mut reader = File::open(src).with_context(|| format!("Opening {}", src.display()))?;
    let mut writer = File::create(dst).with_context(|| format!("Creating {}", dst.display()))?;
    let mut buf = vec![0u8; 256 * 1024];
    loop {
        if cancel_flag.is_some_and(|c| c.load(Ordering::SeqCst)) {
            drop(writer);
            let _ = fs::remove_file(dst);
            return Ok(false);
        }
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        writer.write_all(&buf[..n])?;
    }
    writer.flush()?;
    Ok(true)
}

fn is_storage_full_error(err: &anyhow::Error) -> bool {
    for cause in err.chain() {
        if let Some(io_err) = cause.downcast_ref::<std::io::Error>() {
            if io_err.kind() == std::io::ErrorKind::StorageFull
                || matches!(io_err.raw_os_error(), Some(112 | 39 | 28))
            {
                return true;
            }
        }
    }
    false
}

const CHUNK_WRITE_BUFFER_BYTES: usize = 2 * 1024 * 1024; // 2 MiB
const SPACE_CHECK_INTERVAL: Duration = Duration::from_secs(5);
const SPACE_CHECK_BYTES_INTERVAL: u64 = 256 * 1024 * 1024; // 256 MiB
const SPACE_CHECK_TIGHT_FREE_BYTES: u64 = 512 * 1024 * 1024; // 512 MiB

#[derive(Debug)]
enum ChunkTransferError {
    Aborted,
    DiskFull { deficit_bytes: u64 },
    DiskCheckFailed(String),
    Unauthorized(#[allow(dead_code)] String),
    Forbidden(#[allow(dead_code)] String),
    NotFound(#[allow(dead_code)] String),
    RateLimited(#[allow(dead_code)] String),
    TlsOrProxy(#[allow(dead_code)] String),
    EtagChanged { expected: String, actual: String },
    NetworkOrServer(#[allow(dead_code)] String),
}

struct SpaceCheckState {
    last_check: Option<Instant>,
    bytes_since_check: u64,
    last_avail_bytes: Option<u64>,
}

impl SpaceCheckState {
    fn new() -> Self {
        Self {
            last_check: None,
            bytes_since_check: 0,
            last_avail_bytes: None,
        }
    }

    fn record_bytes(&mut self, bytes: u64) {
        self.bytes_since_check = self.bytes_since_check.saturating_add(bytes);
    }

    fn needs_check(&self, needed_bytes: u64, force: bool) -> bool {
        if force {
            return true;
        }
        let Some(last) = self.last_check else {
            return true;
        };
        if self
            .last_avail_bytes
            .is_some_and(|avail| avail < needed_bytes.saturating_add(SPACE_CHECK_TIGHT_FREE_BYTES))
        {
            return true;
        }
        last.elapsed() >= SPACE_CHECK_INTERVAL || self.bytes_since_check >= SPACE_CHECK_BYTES_INTERVAL
    }

    fn check(
        &mut self,
        space_provider: &dyn DiskSpaceProvider,
        target_dir: &Path,
        needed_bytes: u64,
        force: bool,
    ) -> std::result::Result<(), ChunkTransferError> {
        if !self.needs_check(needed_bytes, force) {
            return Ok(());
        }
        let avail = space_provider
            .available_bytes(target_dir)
            .map_err(|e| ChunkTransferError::DiskCheckFailed(format!("{e}")))?;
        self.last_check = Some(Instant::now());
        self.bytes_since_check = 0;
        self.last_avail_bytes = Some(avail);
        if avail < needed_bytes {
            Err(ChunkTransferError::DiskFull {
                deficit_bytes: needed_bytes.saturating_sub(avail),
            })
        } else {
            Ok(())
        }
    }
}

fn parse_content_range(header_value: &str) -> Option<(u64, u64, u64)> {
    let trimmed = header_value.trim();
    if trimmed.len() < 6 || !trimmed[..6].eq_ignore_ascii_case("bytes ") {
        return None;
    }
    let rest = trimmed[6..].trim();
    let (range_part, total_str) = rest.split_once('/')?;
    if total_str.is_empty() || !total_str.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let total = total_str.parse::<u64>().ok()?;
    let (start_str, end_str) = range_part.split_once('-')?;
    if start_str.is_empty()
        || end_str.is_empty()
        || !start_str.bytes().all(|b| b.is_ascii_digit())
        || !end_str.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let start = start_str.parse::<u64>().ok()?;
    let end = end_str.parse::<u64>().ok()?;
    if end < start || total <= end {
        return None;
    }
    Some((start, end, total))
}

fn validate_content_range(
    headers: &reqwest::header::HeaderMap,
    expected_start: u64,
    expected_total: u64,
) -> std::result::Result<(u64, u64, u64), String> {
    let raw = headers
        .get(reqwest::header::CONTENT_RANGE)
        .ok_or_else(|| "Missing Content-Range header on 206 Partial Content".to_owned())?
        .to_str()
        .map_err(|_| "Invalid non-UTF8 Content-Range header on 206 Partial Content".to_owned())?;
    let (start, end, total) = parse_content_range(raw)
        .ok_or_else(|| format!("Malformed Content-Range header on 206: {raw}"))?;
    if start != expected_start || total != expected_total {
        return Err(format!(
            "Content-Range mismatch on 206: got bytes {start}-{end}/{total}, expected start={expected_start} total={expected_total}"
        ));
    }
    Ok((start, end, total))
}

fn extract_etag(headers: &reqwest::header::HeaderMap) -> Option<String> {
    let raw = headers.get(reqwest::header::ETAG)?.to_str().ok()?.trim();
    if raw.is_empty() {
        None
    } else {
        Some(raw.to_owned())
    }
}

fn is_transient_http_status(status_u16: u16) -> bool {
    matches!(status_u16, 408 | 429 | 500..=599)
}

fn should_trip_circuit_breaker_for_status(status_u16: u16) -> bool {
    is_transient_http_status(status_u16)
}

fn is_transient_timeout_http_status(status_u16: u16) -> bool {
    matches!(status_u16, 408 | 504 | 522 | 524)
}

fn effective_retries_for_attempt(
    base_retries: u32,
    single_mirror: bool,
    saw_transient_timeout: bool,
) -> u32 {
    if single_mirror && saw_transient_timeout {
        base_retries.max(5)
    } else {
        base_retries
    }
}

fn should_count_mirror_switch(prev_host_url: &str, new_host_key: &str) -> bool {
    let prev = HostHealthPool::host_key(prev_host_url);
    !prev.is_empty() && !prev.eq_ignore_ascii_case(new_host_key)
}

fn parse_retry_after_seconds(headers: &reqwest::header::HeaderMap) -> Option<u64> {
    let raw = headers.get(reqwest::header::RETRY_AFTER)?.to_str().ok()?.trim();
    let secs = raw.parse::<u64>().ok()?;
    Some(secs.clamp(1, 60))
}

fn is_tls_or_proxy_error(err: &reqwest::Error) -> bool {
    let msg = err.to_string().to_ascii_lowercase();
    msg.contains("certificate")
        || msg.contains("tls")
        || msg.contains("ssl")
        || msg.contains("handshake")
        || msg.contains("proxy")
}

async fn probe_host_alive(client: &Client, url: &str, receipt: Option<&ActivationReceipt>) -> bool {
    let head_req = attach_receipt_header(client.head(url), url, receipt);
    let res = head_req
        .timeout(Duration::from_secs(5))
        .send()
        .await;
    match res {
        Ok(r) if r.status().is_success() || r.status().as_u16() == 206 => true,
        Ok(r) if r.status().as_u16() == 405 => attach_receipt_header(
            client.get(url).header("Range", "bytes=0-0"),
            url,
            receipt,
        )
        .timeout(Duration::from_secs(5))
        .send()
        .await
        .is_ok_and(|g| g.status().is_success() || g.status().as_u16() == 206),
        _ => false,
    }
}

/// Smooth cross-file throughput estimator backed by a 5-second sliding sample window.
pub struct SpeedEstimator {
    samples: VecDeque<(Instant, u64)>,
    rolling_window: Duration,
    ema_bps: f64,
    last_eval_at: Instant,
    started_at: Instant,
}

impl Default for SpeedEstimator {
    fn default() -> Self {
        Self::new()
    }
}

impl SpeedEstimator {
    pub fn new() -> Self {
        let now = Instant::now();
        Self {
            samples: VecDeque::new(),
            rolling_window: Duration::from_secs(5),
            ema_bps: 0.0,
            last_eval_at: now.checked_sub(Duration::from_secs(1)).unwrap_or(now),
            started_at: now,
        }
    }

    pub fn record_and_sample(&mut self, bytes: u64, force_eval: bool) -> Option<u64> {
        let now = Instant::now();
        if bytes > 0 {
            self.samples.push_back((now, bytes));
        }
        if let Some(cutoff) = now.checked_sub(self.rolling_window) {
            while self.samples.front().is_some_and(|(ts, _)| *ts < cutoff) {
                self.samples.pop_front();
            }
        }
        if !force_eval && now.duration_since(self.last_eval_at) < Duration::from_millis(250) {
            return None;
        }
        let window_bytes: u64 = self.samples.iter().map(|(_, b)| *b).sum();
        if window_bytes == 0 {
            self.ema_bps *= 0.5;
            self.last_eval_at = now;
            return Some(self.current_bps());
        }
        let earliest = self
            .samples
            .front()
            .map(|(ts, _)| *ts)
            .unwrap_or(self.started_at);
        let elapsed_s = now
            .duration_since(earliest)
            .as_secs_f64()
            .clamp(0.25, self.rolling_window.as_secs_f64());
        let rolling_bps = (window_bytes as f64) / elapsed_s;
        self.ema_bps = if self.ema_bps <= 1.0 {
            rolling_bps
        } else {
            self.ema_bps * 0.75 + rolling_bps * 0.25
        };
        self.last_eval_at = now;
        Some(self.current_bps())
    }

    pub fn current_bps(&self) -> u64 {
        self.ema_bps.round().max(0.0) as u64
    }
}

struct SharedTransferState<'a, F: FnMut(DownloadProgressEvent)> {
    journal: &'a mut DownloadStateJournal,
    other_files_committed: u64,
    file_completed_bytes: u64,
    file_in_progress_bytes: u64,
    file_etag: Option<String>,
    space_check: SpaceCheckState,
    pool: &'a mut HostHealthPool,
    bytes_transferred: &'a mut u64,
    mirror_switches: &'a mut u32,
    retry_count: &'a mut u32,
    last_host_used: &'a mut String,
    speed: &'a mut SpeedEstimator,
    last_progress_emit: Instant,
    last_journal_save: Instant,
    journal_dirty: bool,
    pending_checkpoint: Option<tokio::task::JoinHandle<()>>,
    on_progress: &'a mut F,
}

#[allow(clippy::too_many_arguments)]
async fn flush_chunk_write_buf<F>(
    write_buf: &mut Vec<u8>,
    write_pos: u64,
    pfile: &Arc<std::sync::Mutex<File>>,
    space_provider: &dyn DiskSpaceProvider,
    target_dir: &Path,
    needed_after_flush: u64,
    is_full_body_owner: bool,
    chunk_idx: u64,
    chunk_start: u64,
    chunk_total_len: u64,
    mf: &ManifestFile,
    host_key: &str,
    files_done: usize,
    files_total: usize,
    total_manifest_bytes: u64,
    cfg: &DownloaderConfig,
    shared: &tokio::sync::Mutex<SharedTransferState<'_, F>>,
    emit_now: bool,
) -> std::result::Result<u64, ChunkTransferError>
where
    F: FnMut(DownloadProgressEvent),
{
    if write_buf.is_empty() {
        return Ok(0);
    }
    let written_now = write_buf.len() as u64;
    let needed = needed_after_flush.max(written_now);
    {
        let mut guard = shared.lock().await;
        guard
            .space_check
            .check(space_provider, target_dir, needed, false)?;
    }
    let payload = std::mem::take(write_buf);
    let pfile_clone = Arc::clone(pfile);
    let write_res = tokio::task::spawn_blocking(move || -> std::result::Result<(), ChunkTransferError> {
        let mut fguard = pfile_clone
            .lock()
            .map_err(|e| ChunkTransferError::NetworkOrServer(format!("File lock poisoned: {e}")))?;
        fguard
            .seek(SeekFrom::Start(write_pos))
            .map_err(|e| ChunkTransferError::NetworkOrServer(e.to_string()))?;
        fguard.write_all(&payload).map_err(|e| {
            let wrapped = anyhow!(e);
            if is_storage_full_error(&wrapped) {
                ChunkTransferError::DiskFull {
                    deficit_bytes: needed,
                }
            } else {
                ChunkTransferError::NetworkOrServer(wrapped.to_string())
            }
        })
    })
    .await
    .map_err(|e| ChunkTransferError::NetworkOrServer(format!("Write task failed: {e}")))?;
    if let Err(err) = write_res {
        if matches!(err, ChunkTransferError::DiskFull { .. }) {
            let mut guard = shared.lock().await;
            guard
                .space_check
                .check(space_provider, target_dir, needed, true)?;
        }
        return Err(err);
    }

    let mut guard = shared.lock().await;
    let state = &mut *guard;
    state.space_check.record_bytes(written_now);
    *state.bytes_transferred = state.bytes_transferred.saturating_add(written_now);
    if let Some(entry) = state.journal.files.get_mut(&mf.path) {
        entry.status = FileJournalStatus::Partial;
        if is_full_body_owner {
            let end_pos = write_pos.saturating_add(written_now).min(mf.size);
            entry.bytes_committed = entry.bytes_committed.max(end_pos);
        } else {
            let new_off = write_pos
                .saturating_add(written_now)
                .saturating_sub(chunk_start)
                .min(chunk_total_len);
            let prev_prog = entry.chunk_progress.insert(chunk_idx, new_off).unwrap_or(0);
            state.file_in_progress_bytes = state
                .file_in_progress_bytes
                .saturating_sub(prev_prog)
                .saturating_add(new_off);
            entry.bytes_committed = state
                .file_completed_bytes
                .saturating_add(state.file_in_progress_bytes)
                .min(mf.size);
        }
        state.journal_dirty = true;
    }

    if state.journal_dirty
        && state.last_journal_save.elapsed() >= cfg.journal_flush_interval
        && state.pending_checkpoint.as_ref().is_none_or(|h| h.is_finished())
    {
        state.journal.updated_at_ms = now_unix_ms();
        if let Ok(encoded) = serde_json::to_vec(&*state.journal) {
            let jpath = journal_path(target_dir);
            state.journal_dirty = false;
            state.last_journal_save = Instant::now();
            state.pending_checkpoint = Some(tokio::task::spawn_blocking(move || {
                if let Err(err) = atomic_write_bytes_unsynced(&jpath, &encoded) {
                    eprintln!("[gamedownloader] journal save failed: {err:#}");
                }
            }));
        }
    }

    let sampled = state.speed.record_and_sample(written_now, emit_now);
    let should_emit = emit_now
        || (sampled.is_some() && state.last_progress_emit.elapsed() >= Duration::from_millis(200));
    if should_emit {
        let speed_bps = state.speed.current_bps();
        let file_committed = if is_full_body_owner {
            state
                .journal
                .files
                .get(&mf.path)
                .map(|e| e.bytes_committed)
                .unwrap_or(0)
                .min(mf.size)
        } else {
            state
                .file_completed_bytes
                .saturating_add(state.file_in_progress_bytes)
                .min(mf.size)
        };
        let committed = state.other_files_committed.saturating_add(file_committed);
        let remaining_bytes = total_manifest_bytes.saturating_sub(committed);
        let eta_seconds = if speed_bps > 1024 {
            Some(remaining_bytes / speed_bps)
        } else {
            None
        };
        (state.on_progress)(DownloadProgressEvent {
            current_file: mf.path.clone(),
            files_done,
            files_total,
            bytes_done: committed,
            total_bytes: total_manifest_bytes,
            active_host: host_key.to_owned(),
            stage: "downloading".to_owned(),
            speed_bps,
            eta_seconds,
        });
        state.last_progress_emit = Instant::now();
    }
    Ok(written_now)
}

fn write_game_meta(target_dir: &Path, manifest: &GameManifestV2) {
    let ts_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let payload = serde_json::json!({
        "gameId": manifest.game_id,
        "dataVersion": manifest.data_version,
        "rootsHash": manifest.roots_hash,
        "updatedAtMs": ts_ms,
    });
    if let Ok(mut bytes) = serde_json::to_vec_pretty(&payload) {
        bytes.push(b'\n');
        let _ = atomic_write_bytes(&target_dir.join(".dukkan-game-meta.json"), &bytes);
    }
}

#[allow(clippy::too_many_arguments)]
async fn transfer_single_chunk<F>(
    chunk_idx: u64,
    num_chunks: u64,
    mf: &ManifestFile,
    mirrors: &[ManifestMirror],
    mirror_offset: usize,
    chunk_size: u64,
    files_done: usize,
    files_total: usize,
    total_manifest_bytes: u64,
    target_dir: &Path,
    client: &Client,
    cfg: &DownloaderConfig,
    cancel_flag: Option<&AtomicBool>,
    pfile: &Arc<std::sync::Mutex<File>>,
    full_body_mode: &AtomicBool,
    shared: &tokio::sync::Mutex<SharedTransferState<'_, F>>,
) -> std::result::Result<(), ChunkTransferError>
where
    F: FnMut(DownloadProgressEvent),
{
    if full_body_mode.load(Ordering::Acquire) {
        return Ok(());
    }
    let chunk_start = chunk_idx * chunk_size;
    let chunk_end_excl = ((chunk_idx + 1) * chunk_size).min(mf.size);
    let chunk_total_len = chunk_end_excl - chunk_start;

    let mut chunk_offset = {
        let guard = shared.lock().await;
        guard
            .journal
            .files
            .get(&mf.path)
            .and_then(|e| e.chunk_progress.get(&chunk_idx).copied())
            .unwrap_or(0)
            .min(chunk_total_len)
    };

    let remaining_chunk = chunk_total_len.saturating_sub(chunk_offset);
    {
        let mut guard = shared.lock().await;
        guard
            .space_check
            .check(&*cfg.space_provider, target_dir, remaining_chunk, false)?;
    }

    let mut chunk_done = chunk_offset == chunk_total_len;
    let mut owning_full_body = false;
    let mut full_body_offset = 0u64;
    let mut mirror_attempts = 0usize;
    let mut unauthorized_err: Option<String> = None;
    let mut typed_err: Option<ChunkTransferError> = None;

    while !chunk_done && mirror_attempts < mirrors.len() {
        if !owning_full_body && full_body_mode.load(Ordering::Acquire) {
            return Ok(());
        }
        let m_idx = (mirror_offset + mirror_attempts) % mirrors.len();
        let mirror = &mirrors[m_idx];
        let host_key = HostHealthPool::host_key(&mirror.url);

        let (cooled, need_probe) = if mirrors.len() > 1 {
            let guard = shared.lock().await;
            (
                guard.pool.is_in_cooldown(&host_key),
                guard.pool.needs_half_open_probe(&host_key),
            )
        } else {
            (false, false)
        };

        if cooled {
            mirror_attempts += 1;
            continue;
        }
        if need_probe {
            let alive = tokio::select! {
                biased;
                _ = crate::wait_for_cancel(cancel_flag) => {
                    return Err(ChunkTransferError::Aborted);
                }
                ok = probe_host_alive(client, &mirror.url, cfg.activation_receipt.as_ref()) => ok,
            };
            if alive {
                let mut guard = shared.lock().await;
                guard.pool.record_success(&host_key);
            } else {
                let mut guard = shared.lock().await;
                let _ = guard.pool.record_failure(&host_key);
                mirror_attempts += 1;
                continue;
            }
        }

        let mut host_succeeded = false;
        let max_slow_swaps: u32 = 1;
        let mut hard_errors: u32 = 0;
        let mut slow_swaps: u32 = 0;
        let mut saw_transient_timeout = false;
        let mut pending_sleep: Option<Duration> = None;

        loop {
            let max_attempts = effective_retries_for_attempt(
                cfg.retries_per_host,
                mirrors.len() == 1,
                saw_transient_timeout,
            );
            if hard_errors >= max_attempts {
                break;
            }
            if !owning_full_body && full_body_mode.load(Ordering::Acquire) {
                return Ok(());
            }
            if cancel_flag.is_some_and(|c| c.load(Ordering::SeqCst)) {
                return Err(ChunkTransferError::Aborted);
            }
            if let Some(delay) = pending_sleep.take() {
                {
                    let mut guard = shared.lock().await;
                    *guard.retry_count = guard.retry_count.saturating_add(1);
                }
                tokio::select! {
                    biased;
                    _ = crate::wait_for_cancel(cancel_flag) => {
                        return Err(ChunkTransferError::Aborted);
                    }
                    _ = tokio::time::sleep(delay) => {}
                }
            }

            let req_start = if owning_full_body {
                full_body_offset
            } else {
                chunk_start + chunk_offset
            };
            let req_end_incl = if owning_full_body {
                mf.size - 1
            } else {
                chunk_end_excl - 1
            };
            let chunk_req = attach_receipt_header(
                client
                    .get(&mirror.url)
                    .header("User-Agent", format!("DukkanGamesLauncher/{SETUP_VERSION}"))
                    .header("Range", format!("bytes={req_start}-{req_end_incl}")),
                &mirror.url,
                cfg.activation_receipt.as_ref(),
            );
            let resp_res = tokio::select! {
                biased;
                _ = crate::wait_for_cancel(cancel_flag) => {
                    return Err(ChunkTransferError::Aborted);
                }
                res = tokio::time::timeout(cfg.request_timeout, chunk_req.send()) => res,
            };

            let resp = match resp_res {
                Ok(Ok(r)) if r.status().as_u16() == 206 || r.status().is_success() => r,
                Ok(Ok(r)) => {
                    let status_u16 = r.status().as_u16();
                    if status_u16 == 401 {
                        unauthorized_err = Some(format!("HTTP 401 Unauthorized from {host_key}"));
                        break;
                    }
                    let retry_after = (status_u16 == 429)
                        .then(|| parse_retry_after_seconds(r.headers()))
                        .flatten();
                    if is_transient_timeout_http_status(status_u16) {
                        saw_transient_timeout = true;
                    }
                    let tripped = if should_trip_circuit_breaker_for_status(status_u16) {
                        let mut guard = shared.lock().await;
                        guard.pool.record_failure(&host_key)
                    } else {
                        false
                    };
                    hard_errors = hard_errors.saturating_add(1);
                    if status_u16 == 403 {
                        typed_err = Some(ChunkTransferError::Forbidden(format!(
                            "HTTP 403 Forbidden from {host_key}"
                        )));
                        break;
                    }
                    if status_u16 == 404 {
                        typed_err = Some(ChunkTransferError::NotFound(format!(
                            "HTTP 404 Not Found from {host_key}"
                        )));
                        break;
                    }
                    if status_u16 == 429 {
                        typed_err = Some(ChunkTransferError::RateLimited(format!(
                            "HTTP 429 Rate Limited by {host_key}"
                        )));
                    } else if is_transient_timeout_http_status(status_u16) {
                        typed_err = Some(ChunkTransferError::NetworkOrServer(format!(
                            "HTTP {status_u16} timeout from {host_key}"
                        )));
                    }
                    let next_limit = effective_retries_for_attempt(
                        cfg.retries_per_host,
                        mirrors.len() == 1,
                        saw_transient_timeout,
                    );
                    if (mirrors.len() > 1 && tripped) || hard_errors >= next_limit {
                        break;
                    }
                    pending_sleep = Some(match retry_after {
                        Some(secs) => Duration::from_secs(secs),
                        None => backoff_with_jitter(cfg.backoff_base, hard_errors - 1),
                    });
                    continue;
                }
                Ok(Err(err)) => {
                    if is_tls_or_proxy_error(&err) {
                        typed_err = Some(ChunkTransferError::TlsOrProxy(format!(
                            "TLS/proxy error connecting to {host_key}: {err}"
                        )));
                    } else if err.is_timeout() {
                        saw_transient_timeout = true;
                    }
                    let tripped = {
                        let mut guard = shared.lock().await;
                        guard.pool.record_failure(&host_key)
                    };
                    hard_errors = hard_errors.saturating_add(1);
                    let next_limit = effective_retries_for_attempt(
                        cfg.retries_per_host,
                        mirrors.len() == 1,
                        saw_transient_timeout,
                    );
                    if (mirrors.len() > 1 && tripped) || hard_errors >= next_limit {
                        break;
                    }
                    pending_sleep = Some(backoff_with_jitter(cfg.backoff_base, hard_errors - 1));
                    continue;
                }
                Err(_) => {
                    saw_transient_timeout = true;
                    let tripped = {
                        let mut guard = shared.lock().await;
                        guard.pool.record_failure(&host_key)
                    };
                    hard_errors = hard_errors.saturating_add(1);
                    let next_limit = effective_retries_for_attempt(
                        cfg.retries_per_host,
                        mirrors.len() == 1,
                        saw_transient_timeout,
                    );
                    if (mirrors.len() > 1 && tripped) || hard_errors >= next_limit {
                        break;
                    }
                    pending_sleep = Some(backoff_with_jitter(cfg.backoff_base, hard_errors - 1));
                    continue;
                }
            };

            let status_u16 = resp.status().as_u16();
            if status_u16 == 206 {
                if let Err(range_err) = validate_content_range(resp.headers(), req_start, mf.size) {
                    typed_err = Some(ChunkTransferError::NetworkOrServer(format!(
                        "{range_err} from {host_key}"
                    )));
                    let tripped = {
                        let mut guard = shared.lock().await;
                        guard.pool.record_failure(&host_key)
                    };
                    hard_errors = hard_errors.saturating_add(1);
                    let next_limit = effective_retries_for_attempt(
                        cfg.retries_per_host,
                        mirrors.len() == 1,
                        saw_transient_timeout,
                    );
                    if (mirrors.len() > 1 && tripped) || hard_errors >= next_limit {
                        break;
                    }
                    pending_sleep = Some(backoff_with_jitter(cfg.backoff_base, hard_errors - 1));
                    continue;
                }
            }

            if let Some(resp_etag) = extract_etag(resp.headers()) {
                let mut guard = shared.lock().await;
                if let Some(expected) = guard.file_etag.as_deref() {
                    if expected != resp_etag {
                        return Err(ChunkTransferError::EtagChanged {
                            expected: expected.to_owned(),
                            actual: resp_etag,
                        });
                    }
                } else {
                    guard.file_etag = Some(resp_etag.clone());
                    if let Some(entry) = guard.journal.files.get_mut(&mf.path) {
                        entry.etag = Some(resp_etag);
                        guard.journal_dirty = true;
                    }
                }
            }

            let is_200_non_range = status_u16 == 200 && (req_start > 0 || chunk_total_len < mf.size);
            if is_200_non_range && !owning_full_body {
                if full_body_mode
                    .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                    .is_ok()
                {
                    owning_full_body = true;
                    full_body_offset = 0;
                } else {
                    // Another chunk task is already streaming 0..mf.size sequentially.
                    return Ok(());
                }
            } else if is_200_non_range && owning_full_body {
                // Retry of full-body owner received a fresh 200 OK from byte 0.
                full_body_offset = 0;
            }

            let mut stream = resp.bytes_stream();
            let mut stream_err = false;
            let mut slow_stream_abort = false;
            let mut stream_position = if is_200_non_range { 0u64 } else { req_start };
            let target_end_excl = if owning_full_body { mf.size } else { chunk_end_excl };
            let mut flushed_pos = if owning_full_body {
                full_body_offset
            } else {
                chunk_start + chunk_offset
            };
            let mut write_buf: Vec<u8> = Vec::new();
            let mut write_buf_start = flushed_pos;
            let attempt_started = Instant::now();
            let mut attempt_bytes = 0u64;
            let read_idle_timeout = cfg.request_timeout.min(cfg.stall_idle_timeout).max(Duration::from_millis(50));
            let host_in_slow_fallback = if mirrors.len() == 1 {
                let guard = shared.lock().await;
                guard.pool.is_in_slow_fallback(&host_key)
            } else {
                false
            };
            let mut disable_slow_abort = slow_swaps >= max_slow_swaps || host_in_slow_fallback;

            loop {
                let next_res = tokio::select! {
                    biased;
                    _ = crate::wait_for_cancel(cancel_flag) => {
                        return Err(ChunkTransferError::Aborted);
                    }
                    res = tokio::time::timeout(read_idle_timeout, stream.next()) => res,
                };
                let Some(next_item) = (match next_res {
                    Ok(opt) => opt,
                    Err(_) => {
                        stream_err = true;
                        break;
                    }
                }) else {
                    break;
                };
                if cancel_flag.is_some_and(|c| c.load(Ordering::SeqCst)) {
                    return Err(ChunkTransferError::Aborted);
                }
                match next_item {
                    Ok(bytes) => {
                        let received_end = flushed_pos.saturating_add(write_buf.len() as u64);
                        if received_end >= target_end_excl {
                            break;
                        }
                        let max_remaining = (target_end_excl - received_end) as usize;
                        let write_len = bytes.len().min(max_remaining);
                        if write_len == 0 {
                            continue;
                        }

                        if write_buf.is_empty() {
                            write_buf_start = received_end;
                            let cap = ((target_end_excl - received_end) as usize).min(CHUNK_WRITE_BUFFER_BYTES);
                            write_buf.reserve(cap);
                        }
                        write_buf.extend_from_slice(&bytes[..write_len]);
                        let recv_now = write_len as u64;
                        stream_position = stream_position.saturating_add(recv_now);
                        attempt_bytes = attempt_bytes.saturating_add(recv_now);

                        let new_received_end = flushed_pos.saturating_add(write_buf.len() as u64);
                        if write_buf.len() >= CHUNK_WRITE_BUFFER_BYTES {
                            let needed_after = target_end_excl.saturating_sub(flushed_pos);
                            let flushed_n = flush_chunk_write_buf(
                                &mut write_buf,
                                write_buf_start,
                                pfile,
                                &*cfg.space_provider,
                                target_dir,
                                needed_after,
                                owning_full_body,
                                chunk_idx,
                                chunk_start,
                                chunk_total_len,
                                mf,
                                &host_key,
                                files_done,
                                files_total,
                                total_manifest_bytes,
                                cfg,
                                shared,
                                false,
                            )
                            .await?;
                            flushed_pos = flushed_pos.saturating_add(flushed_n);
                            if owning_full_body {
                                full_body_offset = flushed_pos;
                            } else {
                                chunk_offset = flushed_pos.saturating_sub(chunk_start).min(chunk_total_len);
                            }
                        }

                        if new_received_end >= target_end_excl {
                            break;
                        }

                        if !disable_slow_abort
                            && cfg.slow_chunk_min_bps > 0
                            && attempt_started.elapsed() >= cfg.slow_chunk_grace
                            && (target_end_excl - new_received_end) >= 256 * 1024
                        {
                            let elapsed_s = attempt_started.elapsed().as_secs_f64().max(0.001);
                            let avg_bps = (attempt_bytes as f64) / elapsed_s;
                            if avg_bps < cfg.slow_chunk_min_bps as f64 {
                                let should_abort = if mirrors.len() == 1 {
                                    let mut guard = shared.lock().await;
                                    if guard.pool.is_in_slow_fallback(&host_key) {
                                        disable_slow_abort = true;
                                        false
                                    } else {
                                        let _ = guard.pool.record_slow_event(&host_key);
                                        true
                                    }
                                } else {
                                    true
                                };
                                if should_abort {
                                    slow_stream_abort = true;
                                    stream_err = true;
                                    break;
                                }
                            }
                        }
                    }
                    Err(_) => {
                        stream_err = true;
                        break;
                    }
                }
            }

            if !write_buf.is_empty() {
                let needed_after = target_end_excl.saturating_sub(flushed_pos);
                let is_final = !stream_err && flushed_pos.saturating_add(write_buf.len() as u64) >= target_end_excl;
                let flushed_n = flush_chunk_write_buf(
                    &mut write_buf,
                    write_buf_start,
                    pfile,
                    &*cfg.space_provider,
                    target_dir,
                    needed_after,
                    owning_full_body,
                    chunk_idx,
                    chunk_start,
                    chunk_total_len,
                    mf,
                    &host_key,
                    files_done,
                    files_total,
                    total_manifest_bytes,
                    cfg,
                    shared,
                    is_final,
                )
                .await?;
                flushed_pos = flushed_pos.saturating_add(flushed_n);
                if owning_full_body {
                    full_body_offset = flushed_pos;
                } else {
                    chunk_offset = flushed_pos.saturating_sub(chunk_start).min(chunk_total_len);
                }
            }

            let target_done = if owning_full_body {
                full_body_offset >= mf.size
            } else {
                chunk_offset >= chunk_total_len
            };
            let _ = stream_position;

            if !stream_err && target_done {
                host_succeeded = true;
                let attempt_elapsed = attempt_started.elapsed();
                let mut guard = shared.lock().await;
                let state = &mut *guard;
                state.pool.record_success(&host_key);
                let expected_span = if owning_full_body { mf.size } else { chunk_total_len };
                if mirrors.len() == 1 && cfg.slow_chunk_min_bps > 0 && attempt_bytes > 0 {
                    let elapsed_s = attempt_elapsed.as_secs_f64().max(0.001);
                    let avg_bps = (attempt_bytes as f64) / elapsed_s;
                    if attempt_elapsed >= cfg.slow_chunk_grace && avg_bps < cfg.slow_chunk_min_bps as f64 {
                        let _ = state.pool.record_slow_event(&host_key);
                    } else if avg_bps >= cfg.slow_chunk_min_bps as f64
                        && attempt_bytes >= (expected_span / 2).max(1)
                    {
                        state.pool.clear_slow_fallback(&host_key);
                    }
                }
                if should_count_mirror_switch(state.last_host_used, &host_key) {
                    *state.mirror_switches = state.mirror_switches.saturating_add(1);
                }
                *state.last_host_used = mirror.url.clone();

                if let Some(entry) = state.journal.files.get_mut(&mf.path) {
                    if owning_full_body {
                        entry.chunk_progress.clear();
                        entry.completed_chunks.extend(0..num_chunks);
                        state.file_in_progress_bytes = 0;
                        state.file_completed_bytes = mf.size;
                        entry.bytes_committed = mf.size;
                        entry.status = FileJournalStatus::Partial;
                    } else {
                        let prev_prog = entry.chunk_progress.remove(&chunk_idx).unwrap_or(0);
                        state.file_in_progress_bytes = state.file_in_progress_bytes.saturating_sub(prev_prog);
                        if entry.completed_chunks.insert(chunk_idx) {
                            state.file_completed_bytes = state.file_completed_bytes.saturating_add(chunk_total_len);
                        }
                        entry.bytes_committed = state
                            .file_completed_bytes
                            .saturating_add(state.file_in_progress_bytes)
                            .min(mf.size);
                    }
                    state.journal_dirty = true;
                }
                chunk_done = true;
                break;
            } else if slow_stream_abort {
                slow_swaps = slow_swaps.saturating_add(1);
                if mirrors.len() > 1 && slow_swaps >= max_slow_swaps {
                    let mut guard = shared.lock().await;
                    let _ = guard.pool.record_failure(&host_key);
                    break;
                }
                pending_sleep = Some(backoff_with_jitter(Duration::from_millis(80), slow_swaps.saturating_sub(1)));
            } else {
                saw_transient_timeout = true;
                let tripped = {
                    let mut guard = shared.lock().await;
                    guard.pool.record_failure(&host_key)
                };
                hard_errors = hard_errors.saturating_add(1);
                let next_limit = effective_retries_for_attempt(
                    cfg.retries_per_host,
                    mirrors.len() == 1,
                    saw_transient_timeout,
                );
                if (mirrors.len() > 1 && tripped) || hard_errors >= next_limit {
                    break;
                }
                pending_sleep = Some(backoff_with_jitter(cfg.backoff_base, hard_errors - 1));
            }
        }

        if !host_succeeded {
            mirror_attempts += 1;
            if mirror_attempts < mirrors.len() {
                let next_m_idx = (mirror_offset + mirror_attempts) % mirrors.len();
                let next_host_key = HostHealthPool::host_key(&mirrors[next_m_idx].url);
                if !next_host_key.eq_ignore_ascii_case(&host_key) {
                    let mut guard = shared.lock().await;
                    *guard.mirror_switches = guard.mirror_switches.saturating_add(1);
                }
            }
        }
    }

    if !chunk_done {
        if let Some(auth_msg) = unauthorized_err {
            return Err(ChunkTransferError::Unauthorized(auth_msg));
        }
        if let Some(err) = typed_err {
            return Err(err);
        }
        return Err(ChunkTransferError::NetworkOrServer(format!(
            "All mirrors exhausted while downloading {} chunk {}",
            mf.path, chunk_idx
        )));
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn download_single_file_resumable<F>(
    client: &Client,
    mf: &ManifestFile,
    target_dir: &Path,
    cfg: &DownloaderConfig,
    pool: &mut HostHealthPool,
    journal: &mut DownloadStateJournal,
    selected_paths: &BTreeSet<String>,
    cancel_flag: Option<&std::sync::atomic::AtomicBool>,
    files_done: usize,
    files_total: usize,
    total_manifest_bytes: u64,
    bytes_transferred_acc: &mut u64,
    mirror_switches: &mut u32,
    retry_count: &mut u32,
    last_host_used: &mut String,
    quarantined_files: &mut Vec<String>,
    speed: &mut SpeedEstimator,
    on_progress: &mut F,
) -> std::result::Result<(), ChunkTransferError>
where
    F: FnMut(DownloadProgressEvent),
{
    if cancel_flag.is_some_and(|c| c.load(Ordering::SeqCst)) {
        return Err(ChunkTransferError::Aborted);
    }
    let final_path = safe_join(target_dir, &mf.path)
        .map_err(|e| ChunkTransferError::NetworkOrServer(e.to_string()))?;
    if let Some(parent) = final_path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| ChunkTransferError::NetworkOrServer(e.to_string()))?;
    }

    if final_path.is_file() {
        if is_user_mutable_game_file(&mf.path) {
            if let Some(entry) = journal.files.get_mut(&mf.path) {
                entry.status = FileJournalStatus::Verified;
                entry.bytes_committed = mf.size;
            }
            if let Err(err) = save_journal(target_dir, journal) {
                eprintln!("[gamedownloader] journal save failed: {err:#}");
            }
            return Ok(());
        }
        if let Ok(meta) = fs::metadata(&final_path)
            && meta.len() == mf.size
        {
            match sha256_file_hex_async_cancellable(&final_path, cancel_flag).await {
                Ok(None) => return Err(ChunkTransferError::Aborted),
                Ok(Some(actual)) if actual == mf.sha256 => {
                    if let Some(entry) = journal.files.get_mut(&mf.path) {
                        entry.status = FileJournalStatus::Verified;
                        entry.bytes_committed = mf.size;
                    }
                    if let Err(err) = save_journal(target_dir, journal) {
                        eprintln!("[gamedownloader] journal save failed: {err:#}");
                    }
                    return Ok(());
                }
                _ => {}
            }
        }
        if let Ok(qpath) = quarantine_file(target_dir, &final_path, &mf.path) {
            quarantined_files.push(qpath.to_string_lossy().into_owned());
        }
    }

    let part_path = part_path_for(target_dir, &mf.path)
        .map_err(|e| ChunkTransferError::NetworkOrServer(e.to_string()))?;
    if let Some(parent) = part_path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| ChunkTransferError::NetworkOrServer(e.to_string()))?;
    }

    let mut mirrors: Vec<ManifestMirror> = mf.mirrors.clone();
    mirrors.sort_by(|a, b| {
        a.priority
            .cmp(&b.priority)
            .then_with(|| a.url.as_bytes().cmp(b.url.as_bytes()))
    });

    if mf.size == 0 {
        let empty = File::create(&part_path)
            .map_err(|e| ChunkTransferError::NetworkOrServer(e.to_string()))?;
        drop(empty);
        let actual = sha256_file_hex(&part_path)
            .map_err(|e| ChunkTransferError::NetworkOrServer(e.to_string()))?;
        if actual == mf.sha256 {
            fs::rename(&part_path, &final_path)
                .map_err(|e| ChunkTransferError::NetworkOrServer(e.to_string()))?;
            if let Some(entry) = journal.files.get_mut(&mf.path) {
                entry.status = FileJournalStatus::Verified;
                entry.bytes_committed = 0;
            }
            if let Err(err) = save_journal(target_dir, journal) {
                eprintln!("[gamedownloader] journal save failed: {err:#}");
            }
            return Ok(());
        }
        return Err(ChunkTransferError::NetworkOrServer("Zero-byte hash mismatch".to_owned()));
    }

    let chunk_size = journal
        .files
        .get(&mf.path)
        .map(|e| e.chunk_size)
        .filter(|&c| c > 0)
        .unwrap_or(cfg.chunk_size.max(1024));

    let num_chunks = mf.size.div_ceil(chunk_size);
    let mut mirror_offset: usize = 0;
    let concurrency = cfg.max_concurrency.max(1);

    let max_quarantine_rounds = mirrors.len().saturating_add(1).max(2);
    for _round in 0..max_quarantine_rounds {
        let pfile = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .open(&part_path)
            .map_err(|e| {
                let err = anyhow!(e);
                if is_storage_full_error(&err) {
                    ChunkTransferError::DiskFull { deficit_bytes: mf.size }
                } else {
                    ChunkTransferError::NetworkOrServer(err.to_string())
                }
            })?;

        let mut existing_part_len = pfile.metadata().map(|m| m.len()).unwrap_or(0);
        let has_no_journal_progress = journal
            .files
            .get(&mf.path)
            .is_none_or(|e| e.completed_chunks.is_empty() && e.chunk_progress.is_empty());
        if existing_part_len > mf.size || (existing_part_len > 0 && has_no_journal_progress) {
            let _ = pfile.set_len(0);
            existing_part_len = 0;
        }
        if let Some(entry) = journal.files.get_mut(&mf.path) {
            entry.completed_chunks.retain(|&idx| {
                let end = ((idx + 1).saturating_mul(chunk_size)).min(mf.size);
                existing_part_len >= end
            });
            let done_set: BTreeSet<u64> = entry.completed_chunks.iter().copied().collect();
            entry.chunk_progress.retain(|&idx, off| {
                if done_set.contains(&idx) {
                    return false;
                }
                let start = idx.saturating_mul(chunk_size);
                *off > 0 && existing_part_len >= start.saturating_add(*off)
            });
            entry.bytes_committed = entry
                .completed_chunks
                .iter()
                .map(|&idx| {
                    let s = idx * chunk_size;
                    let e = ((idx + 1) * chunk_size).min(mf.size);
                    e - s
                })
                .sum::<u64>()
                .saturating_add(entry.chunk_progress.values().copied().sum::<u64>());
            if entry.bytes_committed > 0 {
                entry.status = FileJournalStatus::Partial;
            }
        }
        if let Err(err) = save_journal(target_dir, journal) {
            eprintln!("[gamedownloader] journal save failed: {err:#}");
        }
        // Preallocate fresh/short `.part` files once before parallel chunk writes to avoid NTFS fragmentation.
        if mf.size > 0 && existing_part_len < mf.size {
            if let Err(err) = pfile.set_len(mf.size) {
                let aerr = anyhow::Error::new(err);
                if is_storage_full_error(&aerr) {
                    return Err(ChunkTransferError::DiskFull {
                        deficit_bytes: mf.size.saturating_sub(existing_part_len),
                    });
                }
                return Err(ChunkTransferError::NetworkOrServer(format!(
                    "Failed to preallocate {}: {aerr}",
                    mf.path
                )));
            }
        }

        let completed_set: BTreeSet<u64> = journal
            .files
            .get(&mf.path)
            .map(|e| e.completed_chunks.iter().copied().collect())
            .unwrap_or_default();

        let pending_chunks: Vec<u64> = (0..num_chunks)
            .filter(|idx| !completed_set.contains(idx))
            .collect();

        let (file_completed_bytes, file_in_progress_bytes) = journal
            .files
            .get(&mf.path)
            .map(|e| {
                let comp: u64 = e
                    .completed_chunks
                    .iter()
                    .map(|&idx| ((idx + 1) * chunk_size).min(mf.size) - (idx * chunk_size))
                    .sum();
                let prog: u64 = e.chunk_progress.values().copied().sum();
                (comp, prog)
            })
            .unwrap_or((0, 0));

        let other_files_committed: u64 = journal
            .files
            .iter()
            .filter(|(k, _)| *k != &mf.path && selected_paths.contains(k.as_str()))
            .map(|(_, f)| f.bytes_committed.min(f.size))
            .sum();

        let round_mirror_offset = mirror_offset;
        let pfile_sync = std::sync::Arc::new(std::sync::Mutex::new(pfile));
        let non_range_detected = std::sync::atomic::AtomicBool::new(false);
        {
            let shared = tokio::sync::Mutex::new(SharedTransferState {
                journal,
                other_files_committed,
                file_completed_bytes,
                file_in_progress_bytes,
                file_etag: None,
                space_check: SpaceCheckState::new(),
                pool,
                bytes_transferred: bytes_transferred_acc,
                mirror_switches,
                retry_count,
                last_host_used,
                speed,
                last_progress_emit: Instant::now()
                    .checked_sub(Duration::from_secs(1))
                    .unwrap_or_else(Instant::now),
                last_journal_save: Instant::now(),
                journal_dirty: false,
                pending_checkpoint: None,
                on_progress,
            });

            let mut first_err: Option<ChunkTransferError> = None;
            {
                let mut futs = futures_util::stream::iter(pending_chunks.into_iter().map(|chunk_idx| {
                    transfer_single_chunk(
                        chunk_idx,
                        num_chunks,
                        mf,
                        &mirrors,
                        round_mirror_offset,
                        chunk_size,
                        files_done,
                        files_total,
                        total_manifest_bytes,
                        target_dir,
                        client,
                        cfg,
                        cancel_flag,
                        &pfile_sync,
                        &non_range_detected,
                        &shared,
                    )
                }))
                .buffer_unordered(concurrency);

                while let Some(chunk_res) = futs.next().await {
                    if let Err(err) = chunk_res {
                        first_err = Some(err);
                        break;
                    }
                }
            }

            let mut shared_state = shared.into_inner();
            if let Some(handle) = shared_state.pending_checkpoint.take() {
                let _ = handle.await;
            }
            let pfile_flush = std::sync::Arc::clone(&pfile_sync);
            let flush_res = tokio::task::spawn_blocking(move || {
                pfile_flush
                    .lock()
                    .map_err(|e| std::io::Error::other(e.to_string()))
                    .and_then(|mut f| f.flush().and_then(|()| f.sync_data()))
            })
            .await
            .map_err(|e| std::io::Error::other(e.to_string()))
            .and_then(|r| r);

            if let Some(err) = first_err {
                let no_committed_bytes = shared_state
                    .journal
                    .files
                    .get(&mf.path)
                    .is_none_or(|e| e.completed_chunks.is_empty() && e.chunk_progress.is_empty());
                if let Err(jerr) = save_journal(target_dir, shared_state.journal) {
                    eprintln!("[gamedownloader] journal save failed: {jerr:#}");
                }
                drop(pfile_sync);
                if no_committed_bytes || fs::metadata(&part_path).is_ok_and(|m| m.len() == 0) {
                    let _ = fs::remove_file(&part_path);
                }
                return Err(err);
            }
            flush_res.map_err(|e| ChunkTransferError::NetworkOrServer(e.to_string()))?;
            if let Err(jerr) = save_journal(target_dir, shared_state.journal) {
                eprintln!("[gamedownloader] journal save failed: {jerr:#}");
            }
        }

        let part_meta = fs::metadata(&part_path)
            .map_err(|e| ChunkTransferError::NetworkOrServer(e.to_string()))?;
        let Some(part_sha) = sha256_file_hex_async_cancellable(&part_path, cancel_flag)
            .await
            .map_err(|e| ChunkTransferError::NetworkOrServer(e.to_string()))?
        else {
            return Err(ChunkTransferError::Aborted);
        };

        if part_meta.len() == mf.size && part_sha == mf.sha256 {
            if final_path.exists() {
                let _ = fs::remove_file(&final_path);
            }
            fs::rename(&part_path, &final_path)
                .map_err(|e| ChunkTransferError::NetworkOrServer(e.to_string()))?;
            if let Some(entry) = journal.files.get_mut(&mf.path) {
                entry.status = FileJournalStatus::Verified;
                entry.bytes_committed = mf.size;
            }
            if let Err(err) = save_journal(target_dir, journal) {
                eprintln!("[gamedownloader] journal save failed: {err:#}");
            }
            return Ok(());
        }

        let bad_host = HostHealthPool::host_key(last_host_used);
        if !bad_host.is_empty() {
            pool.record_failure(&bad_host);
        }
        let qpath = quarantine_file(target_dir, &part_path, &format!("{}.part", mf.path))
            .map_err(|e| ChunkTransferError::NetworkOrServer(e.to_string()))?;
        quarantined_files.push(qpath.to_string_lossy().into_owned());
        if let Some(entry) = journal.files.get_mut(&mf.path) {
            entry.status = FileJournalStatus::Quarantined;
            entry.completed_chunks.clear();
            entry.chunk_progress.clear();
            entry.bytes_committed = 0;
        }
        if let Err(err) = save_journal(target_dir, journal) {
            eprintln!("[gamedownloader] journal save failed: {err:#}");
        }
        if mirrors.len() > 1 {
            mirror_offset = (mirror_offset + 1) % mirrors.len();
            *mirror_switches = mirror_switches.saturating_add(1);
        }
    }

    Err(ChunkTransferError::NetworkOrServer(format!(
        "File {} failed integrity verification after quarantine retries",
        mf.path
    )))
}

pub async fn download_game_data<F>(
    client: &Client,
    manifest: &GameManifestV2,
    public_key: &[u8; 32],
    target_dir: &Path,
    mode: DownloadMode,
    cfg: &DownloaderConfig,
    cancel_flag: Option<&std::sync::atomic::AtomicBool>,
    mut on_progress: F,
) -> Result<DownloadOutcome>
where
    F: FnMut(DownloadProgressEvent),
{
    verify_manifest_v2(manifest, public_key)?;

    // Check minClientVersion before transferring any byte of data
    let ver_status = check_min_client_version(&cfg.current_client_version, &manifest.min_client_version)?;
    if ver_status.update_required {
        return Ok(DownloadOutcome {
            status: "update_required".to_owned(),
            degradation_step: 1,
            verify_result: "failed".to_owned(),
            files_verified: 0,
            files_deferred: 0,
            files_repaired: 0,
            bytes_transferred: 0,
            total_bytes: manifest.total_bytes,
            mirror_switches: 0,
            retry_count: 0,
            host_used: "none".to_owned(),
            quarantined_files: Vec::new(),
            deficit_bytes: None,
            message_en: format!(
                "Setup update required: current version {} is below manifest minimum {}.",
                ver_status.current_version, ver_status.min_required_version
            ),
            message_ar: format!(
                "يلزم تحديث أداة التثبيت: الإصدار الحالي {} أقدم من الحد الأدنى المطلوب {}.",
                ver_status.current_version, ver_status.min_required_version
            ),
        });
    }

    fs::create_dir_all(target_dir)?;

    // D4 pre-flight step (3): FAT32 check
    let fs_name = cfg
        .fs_checker
        .filesystem_name(target_dir)
        .unwrap_or_else(|_| "UNKNOWN".to_owned());
    if is_fat32_or_fat(&fs_name) {
        let check = validate_target_filesystem(&fs_name);
        return Ok(DownloadOutcome {
            status: "rejected_fat32".to_owned(),
            degradation_step: 1,
            verify_result: "failed".to_owned(),
            files_verified: 0,
            files_deferred: 0,
            files_repaired: 0,
            bytes_transferred: 0,
            total_bytes: manifest.total_bytes,
            mirror_switches: 0,
            retry_count: 0,
            host_used: "none".to_owned(),
            quarantined_files: Vec::new(),
            deficit_bytes: None,
            message_en: check.detail_en,
            message_ar: check.detail_ar,
        });
    }

    let is_cohort_d_resume = journal_path(target_dir).exists();
    let mut journal = load_or_init_journal(manifest, target_dir, cfg.chunk_size)?;
    save_journal(target_dir, &mut journal)?;

    let selected_files: Vec<&ManifestFile> = manifest
        .files
        .iter()
        .filter(|f| mode == DownloadMode::Full || f.critical)
        .collect();
    let selected_paths: BTreeSet<String> = selected_files.iter().map(|f| f.path.clone()).collect();
    let selected_total_bytes: u64 = selected_files.iter().map(|f| f.size).sum();

    // Keep system awake while active game download is running; RAII drops back to normal sleep.
    let _sleep_guard = SleepLockGuard::acquire();

    // D4 pre-flight step (1): disk space gate (fresh installs require 24 GiB headroom;
    // Cohort D resume compares against 12 GiB hard floor and warns below 24 GiB headroom)
    let already_committed = journal_committed_bytes_selected(&journal, &selected_paths)
        .max(estimate_committed_bytes_selected(manifest, target_dir, &selected_paths));
    let has_partial_progress = is_cohort_d_resume && already_committed > 0;
    let extra_reserve = crate::preflight::extra_install_reserve_for_size(selected_total_bytes);
    let remaining_floor = remaining_space_needed_with_cap(
        selected_total_bytes,
        already_committed,
        if has_partial_progress {
            RESUME_MIN_DISK_HEADROOM_BYTES
        } else {
            MAX_DISK_HEADROOM_BYTES
        },
    )
    .saturating_add(extra_reserve);
    let remaining_recommended = remaining_space_needed_with_cap(
        selected_total_bytes,
        already_committed,
        MAX_DISK_HEADROOM_BYTES,
    )
    .saturating_add(extra_reserve);
    let avail = match cfg.space_provider.available_bytes(target_dir) {
        Ok(b) => b,
        Err(err) => {
            return Ok(DownloadOutcome {
                status: "failed".to_owned(),
                degradation_step: 1,
                verify_result: "failed".to_owned(),
                files_verified: 0,
                files_deferred: 0,
                files_repaired: 0,
                bytes_transferred: 0,
                total_bytes: selected_total_bytes,
                mirror_switches: 0,
                retry_count: 0,
                host_used: "none".to_owned(),
                quarantined_files: Vec::new(),
                deficit_bytes: None,
                message_en: format!("Could not check free disk space on target drive ({err})."),
                message_ar: "تعذر فحص المساحة المتاحة على القرص المختار.".to_owned(),
            });
        }
    };
    if has_partial_progress && avail >= remaining_floor && avail < remaining_recommended {
        eprintln!(
            "[gamedownloader] warning: Cohort D resume proceeding above 12 GiB floor but below 24 GiB recommended headroom (avail={:.2} GB, recommended={:.2} GB)",
            format_gb(avail),
            format_gb(remaining_recommended)
        );
    }
    if avail < remaining_floor {
        let deficit = remaining_floor.saturating_sub(avail);
        let deficit_gb = format_gb(deficit).max(0.01);
        return Ok(DownloadOutcome {
            status: "paused_disk_full".to_owned(),
            degradation_step: if mode == DownloadMode::CriticalOnly { 3 } else { 1 },
            verify_result: "failed".to_owned(),
            files_verified: 0,
            files_deferred: 0,
            files_repaired: 0,
            bytes_transferred: 0,
            total_bytes: selected_total_bytes,
            mirror_switches: 0,
            retry_count: 0,
            host_used: "none".to_owned(),
            quarantined_files: Vec::new(),
            deficit_bytes: Some(deficit),
            message_en: format!(
                "Insufficient disk space. Free up {deficit_gb:.2} GB on the target NTFS drive and click Resume — your partial progress is saved."
            ),
            message_ar: format!(
                "المساحة على القرص غير كافية. حرّر {deficit_gb:.2} غيغابايت ثم اضغط استئناف — ملفاتك المحمّلة محفوظة ولن تبدأ من الصفر."
            ),
        });
    }

    // D4 pre-flight step (2): 5s reachability probes across unique mirrors
    let mut seen_hosts = BTreeSet::new();
    let mut probe_urls = Vec::new();
    for mf in &selected_files {
        for m in &mf.mirrors {
            let k = HostHealthPool::host_key(&m.url);
            if seen_hosts.insert(k) {
                probe_urls.push(m.url.clone());
            }
        }
    }
    let probes = tokio::select! {
        biased;
        _ = crate::wait_for_cancel(cancel_flag) => {
            save_journal(target_dir, &mut journal)?;
            return Ok(DownloadOutcome {
                status: "paused_aborted".to_owned(),
                degradation_step: if mode == DownloadMode::CriticalOnly { 3 } else { 1 },
                verify_result: "failed".to_owned(),
                files_verified: journal.files.values().filter(|e| e.status == FileJournalStatus::Verified).count(),
                files_deferred: journal.files.values().filter(|e| e.status == FileJournalStatus::Deferred).count(),
                files_repaired: 0,
                bytes_transferred: 0,
                total_bytes: selected_total_bytes,
                mirror_switches: 0,
                retry_count: 0,
                host_used: "none".to_owned(),
                quarantined_files: Vec::new(),
                deficit_bytes: None,
                message_en: "Download paused cleanly; resume anytime from saved progress.".to_owned(),
                message_ar: "تم إيقاف التحميل مؤقتاً مع حفظ التقدم للاستئناف لاحقاً.".to_owned(),
            });
        }
        p = probe_mirrors(client, &probe_urls) => p,
    };
    if cancel_flag.is_some_and(|c| c.load(Ordering::SeqCst)) {
        save_journal(target_dir, &mut journal)?;
        return Ok(DownloadOutcome {
            status: "paused_aborted".to_owned(),
            degradation_step: if mode == DownloadMode::CriticalOnly { 3 } else { 1 },
            verify_result: "failed".to_owned(),
            files_verified: journal.files.values().filter(|e| e.status == FileJournalStatus::Verified).count(),
            files_deferred: journal.files.values().filter(|e| e.status == FileJournalStatus::Deferred).count(),
            files_repaired: 0,
            bytes_transferred: 0,
            total_bytes: selected_total_bytes,
            mirror_switches: 0,
            retry_count: 0,
            host_used: "none".to_owned(),
            quarantined_files: Vec::new(),
            deficit_bytes: None,
            message_en: "Download paused cleanly; resume anytime from saved progress.".to_owned(),
            message_ar: "تم إيقاف التحميل مؤقتاً مع حفظ التقدم للاستئناف لاحقاً.".to_owned(),
        });
    }

    let mut pool = HostHealthPool::new(cfg.breaker_threshold, cfg.breaker_cooldown);
    let mut bytes_transferred = 0u64;
    let mut mirror_switches = 0u32;
    let mut retry_count = 0u32;

    // Seed HostHealthPool from preflight probes: if at least one mirror is reachable, cool down
    // unreachable mirrors right away so downloads skip dead primaries without wasting retries.
    if probes.iter().any(|p| p.reachable) {
        for p in &probes {
            let hk = HostHealthPool::host_key(&p.probe_url);
            if p.reachable {
                pool.record_success(&hk);
            } else {
                for _ in 0..cfg.breaker_threshold {
                    pool.record_failure(&hk);
                }
            }
        }
    }
    let mut last_host_used = selected_files
        .first()
        .and_then(|f| f.mirrors.first())
        .map(|m| m.url.clone())
        .unwrap_or_else(|| "none".to_owned());
    let mut quarantined_files = Vec::new();

    if mode == DownloadMode::CriticalOnly {
        for mf in manifest.files.iter().filter(|f| !f.critical) {
            if let Some(entry) = journal.files.get_mut(&mf.path) {
                if entry.status != FileJournalStatus::Verified {
                    entry.status = FileJournalStatus::Deferred;
                }
            }
        }
        save_journal(target_dir, &mut journal)?;
    }

    let total_files = selected_files.len();
    let mut speed_estimator = SpeedEstimator::new();
    for (idx, mf) in selected_files.iter().enumerate() {
        let res = download_single_file_resumable(
            client,
            mf,
            target_dir,
            cfg,
            &mut pool,
            &mut journal,
            &selected_paths,
            cancel_flag,
            idx,
            total_files,
            selected_total_bytes,
            &mut bytes_transferred,
            &mut mirror_switches,
            &mut retry_count,
            &mut last_host_used,
            &mut quarantined_files,
            &mut speed_estimator,
            &mut on_progress,
        )
        .await;

        if let Err(err) = res {
            save_journal(target_dir, &mut journal)?;
            return match err {
                ChunkTransferError::DiskFull { deficit_bytes } => {
                    let deficit_gb = format_gb(deficit_bytes).max(0.01);
                    Ok(DownloadOutcome {
                        status: "paused_disk_full".to_owned(),
                        degradation_step: if mode == DownloadMode::CriticalOnly { 3 } else if mirror_switches > 0 { 2 } else { 1 },
                        verify_result: "failed".to_owned(),
                        files_verified: journal.files.values().filter(|e| e.status == FileJournalStatus::Verified).count(),
                        files_deferred: journal.files.values().filter(|e| e.status == FileJournalStatus::Deferred).count(),
                        files_repaired: 0,
                        bytes_transferred,
                        total_bytes: selected_total_bytes,
                        mirror_switches,
                        retry_count,
                        host_used: sanitize_host_label(&last_host_used),
                        quarantined_files,
                        deficit_bytes: Some(deficit_bytes),
                        message_en: format!(
                            "Download paused because the drive filled up. Free up {deficit_gb:.2} GB and resume — your progress was saved."
                        ),
                        message_ar: format!(
                            "توقف التحميل لامتلاء القرص. حرّر {deficit_gb:.2} غيغابايت ثم استأنف التحميل — تم حفظ التقدم."
                        ),
                    })
                }
                ChunkTransferError::Aborted => Ok(DownloadOutcome {
                    status: "paused_aborted".to_owned(),
                    degradation_step: if mode == DownloadMode::CriticalOnly { 3 } else { 1 },
                    verify_result: "failed".to_owned(),
                    files_verified: journal.files.values().filter(|e| e.status == FileJournalStatus::Verified).count(),
                    files_deferred: journal.files.values().filter(|e| e.status == FileJournalStatus::Deferred).count(),
                    files_repaired: 0,
                    bytes_transferred,
                    total_bytes: selected_total_bytes,
                    mirror_switches,
                    retry_count,
                    host_used: sanitize_host_label(&last_host_used),
                    quarantined_files,
                    deficit_bytes: None,
                    message_en: "Download paused cleanly; resume anytime from saved progress.".to_owned(),
                    message_ar: "تم إيقاف التحميل مؤقتاً مع حفظ التقدم للاستئناف لاحقاً.".to_owned(),
                }),
                ChunkTransferError::Unauthorized(_) => Ok(DownloadOutcome {
                    status: "unauthorized".to_owned(),
                    degradation_step: if mode == DownloadMode::CriticalOnly { 3 } else { 1 },
                    verify_result: "unauthorized".to_owned(),
                    files_verified: journal.files.values().filter(|e| e.status == FileJournalStatus::Verified).count(),
                    files_deferred: journal.files.values().filter(|e| e.status == FileJournalStatus::Deferred).count(),
                    files_repaired: 0,
                    bytes_transferred,
                    total_bytes: selected_total_bytes,
                    mirror_switches,
                    retry_count,
                    host_used: sanitize_host_label(&last_host_used),
                    quarantined_files,
                    deficit_bytes: None,
                    message_en: "Download authorization was rejected (HTTP 401). Click Back, paste your DKN code on Step 2, and click Activate to refresh your PC license.".to_owned(),
                    message_ar: "تم رفض تصريح التحميل من الخادم (401). اضغط «رجوع» وأعد لصق كود التفعيل DKN في الخطوة 2 لتحديث ترخيص جهازك ثم أعد المحاولة.".to_owned(),
                }),
                ChunkTransferError::DiskCheckFailed(detail) => Ok(DownloadOutcome {
                    status: "failed".to_owned(),
                    degradation_step: if mode == DownloadMode::CriticalOnly { 3 } else { 1 },
                    verify_result: "failed".to_owned(),
                    files_verified: journal.files.values().filter(|e| e.status == FileJournalStatus::Verified).count(),
                    files_deferred: journal.files.values().filter(|e| e.status == FileJournalStatus::Deferred).count(),
                    files_repaired: 0,
                    bytes_transferred,
                    total_bytes: selected_total_bytes,
                    mirror_switches,
                    retry_count,
                    host_used: sanitize_host_label(&last_host_used),
                    quarantined_files,
                    deficit_bytes: None,
                    message_en: format!("Could not check free disk space ({detail}). Make sure the drive stays connected and click Resume."),
                    message_ar: "تعذر فحص المساحة المتاحة على القرص. تأكد من اتصال القرص ثم اضغط «استئناف».".to_owned(),
                }),
                ChunkTransferError::Forbidden(_) => Ok(DownloadOutcome {
                    status: "failed".to_owned(),
                    degradation_step: if mode == DownloadMode::CriticalOnly { 3 } else if mirror_switches > 0 { 2 } else { 1 },
                    verify_result: "failed".to_owned(),
                    files_verified: journal.files.values().filter(|e| e.status == FileJournalStatus::Verified).count(),
                    files_deferred: journal.files.values().filter(|e| e.status == FileJournalStatus::Deferred).count(),
                    files_repaired: 0,
                    bytes_transferred,
                    total_bytes: selected_total_bytes,
                    mirror_switches,
                    retry_count,
                    host_used: sanitize_host_label(&last_host_used),
                    quarantined_files,
                    deficit_bytes: None,
                    message_en: "A download server refused access (HTTP 403). Click Resume later or contact DukkanGames support.".to_owned(),
                    message_ar: "رفض خادم التحميل الوصول (403). أعد المحاولة لاحقاً أو تواصل مع دعم دكّان.".to_owned(),
                }),
                ChunkTransferError::NotFound(_) => Ok(DownloadOutcome {
                    status: "failed".to_owned(),
                    degradation_step: if mode == DownloadMode::CriticalOnly { 3 } else if mirror_switches > 0 { 2 } else { 1 },
                    verify_result: "failed".to_owned(),
                    files_verified: journal.files.values().filter(|e| e.status == FileJournalStatus::Verified).count(),
                    files_deferred: journal.files.values().filter(|e| e.status == FileJournalStatus::Deferred).count(),
                    files_repaired: 0,
                    bytes_transferred,
                    total_bytes: selected_total_bytes,
                    mirror_switches,
                    retry_count,
                    host_used: sanitize_host_label(&last_host_used),
                    quarantined_files,
                    deficit_bytes: None,
                    message_en: "A game file was missing on the download mirror (HTTP 404). Update the launcher or contact DukkanGames support.".to_owned(),
                    message_ar: "أحد ملفات اللعبة غير موجود على خادم التحميل (404). حدّث المشغّل أو تواصل مع دعم دكّان.".to_owned(),
                }),
                ChunkTransferError::RateLimited(_) => Ok(DownloadOutcome {
                    status: "failed".to_owned(),
                    degradation_step: if mode == DownloadMode::CriticalOnly { 3 } else if mirror_switches > 0 { 2 } else { 1 },
                    verify_result: "failed".to_owned(),
                    files_verified: journal.files.values().filter(|e| e.status == FileJournalStatus::Verified).count(),
                    files_deferred: journal.files.values().filter(|e| e.status == FileJournalStatus::Deferred).count(),
                    files_repaired: 0,
                    bytes_transferred,
                    total_bytes: selected_total_bytes,
                    mirror_switches,
                    retry_count,
                    host_used: sanitize_host_label(&last_host_used),
                    quarantined_files,
                    deficit_bytes: None,
                    message_en: "The download server is temporarily busy (HTTP 429). Wait a minute and click Resume.".to_owned(),
                    message_ar: "خادم التحميل مزدحم مؤقتاً (429). انتظر دقيقة ثم اضغط «استئناف».".to_owned(),
                }),
                ChunkTransferError::TlsOrProxy(_) => Ok(DownloadOutcome {
                    status: "failed".to_owned(),
                    degradation_step: if mode == DownloadMode::CriticalOnly { 3 } else if mirror_switches > 0 { 2 } else { 1 },
                    verify_result: "failed".to_owned(),
                    files_verified: journal.files.values().filter(|e| e.status == FileJournalStatus::Verified).count(),
                    files_deferred: journal.files.values().filter(|e| e.status == FileJournalStatus::Deferred).count(),
                    files_repaired: 0,
                    bytes_transferred,
                    total_bytes: selected_total_bytes,
                    mirror_switches,
                    retry_count,
                    host_used: sanitize_host_label(&last_host_used),
                    quarantined_files,
                    deficit_bytes: None,
                    message_en: "A secure connection (TLS/proxy) error interrupted the download. Check your system clock, antivirus HTTPS scanning, or VPN and click Resume.".to_owned(),
                    message_ar: "حدث خطأ في الاتصال الآمن (TLS/Proxy). تأكد من تاريخ وساعة الجهاز أو إيقاف فحص HTTPS مؤقتاً أو الـ VPN ثم اضغط «استئناف».".to_owned(),
                }),
                ChunkTransferError::EtagChanged { expected, actual } => {
                    eprintln!(
                        "[gamedownloader] ETag changed mid-file ({expected} -> {actual}); resetting partial entry on retry"
                    );
                    Ok(DownloadOutcome {
                        status: "failed".to_owned(),
                        degradation_step: 1,
                        verify_result: "etag_changed".to_owned(),
                        files_verified: journal.files.values().filter(|e| e.status == FileJournalStatus::Verified).count(),
                        files_deferred: journal.files.values().filter(|e| e.status == FileJournalStatus::Deferred).count(),
                        files_repaired: 0,
                        bytes_transferred,
                        total_bytes: selected_total_bytes,
                        mirror_switches,
                        retry_count,
                        host_used: sanitize_host_label(&last_host_used),
                        quarantined_files,
                        deficit_bytes: None,
                        message_en: "A game file changed on the server while downloading. Click Resume to refetch it cleanly.".to_owned(),
                        message_ar: "تغيّر أحد ملفات اللعبة على الخادم أثناء التحميل. اضغط «استئناف» لإعادة تنزيله بشكل سليم.".to_owned(),
                    })
                }
                ChunkTransferError::NetworkOrServer(_) => Ok(DownloadOutcome {
                    status: "failed".to_owned(),
                    degradation_step: if mode == DownloadMode::CriticalOnly { 3 } else if mirror_switches > 0 { 2 } else { 1 },
                    verify_result: "failed".to_owned(),
                    files_verified: journal.files.values().filter(|e| e.status == FileJournalStatus::Verified).count(),
                    files_deferred: journal.files.values().filter(|e| e.status == FileJournalStatus::Deferred).count(),
                    files_repaired: 0,
                    bytes_transferred,
                    total_bytes: selected_total_bytes,
                    mirror_switches,
                    retry_count,
                    host_used: sanitize_host_label(&last_host_used),
                    quarantined_files,
                    deficit_bytes: None,
                    message_en: "Could not complete the download. Check your internet connection and click Resume or Repair Files."
                        .to_owned(),
                    message_ar: "تعذر إكمال التحميل. تأكد من اتصالك بالإنترنت ثم اضغط «استئناف» أو «إصلاح الملفات»."
                        .to_owned(),
                }),
            };
        }
    }

    let files_verified = journal
        .files
        .values()
        .filter(|e| e.status == FileJournalStatus::Verified)
        .count();
    let files_deferred = journal
        .files
        .values()
        .filter(|e| e.status == FileJournalStatus::Deferred)
        .count();

    let (status, degradation_step, verify_result) = if mode == DownloadMode::CriticalOnly && files_deferred > 0 {
        ("selective_completed".to_owned(), 3, "selective".to_owned())
    } else if !quarantined_files.is_empty() {
        ("completed".to_owned(), if mirror_switches > 0 { 2 } else { 4 }, "repaired".to_owned())
    } else if mirror_switches > 0 {
        ("completed".to_owned(), 2, "ok".to_owned())
    } else {
        ("completed".to_owned(), 1, "ok".to_owned())
    };

    let clean_host = sanitize_host_label(&last_host_used);
    if let Some(api_base) = &cfg.api_base {
        let report = TelemetryReport {
            game_id: manifest.game_id.clone(),
            app_version: cfg.current_client_version.clone(),
            data_version: Some(manifest.data_version.clone()),
            host_used: clean_host.clone(),
            bytes_downloaded: bytes_transferred,
            mirror_switches,
            retry_count,
            verify_result: verify_result.clone(),
            degradation_step,
            os_summary: None,
        };
        let _ = send_telemetry_with_receipt(
            client,
            api_base,
            &report,
            cfg.activation_receipt.as_ref(),
        )
        .await;
    }

    if status == "completed" {
        write_game_meta(target_dir, manifest);
    }

    on_progress(DownloadProgressEvent {
        current_file: String::new(),
        files_done: total_files,
        files_total: total_files,
        bytes_done: selected_total_bytes,
        total_bytes: selected_total_bytes,
        active_host: clean_host.clone(),
        stage: "done".to_owned(),
        speed_bps: 0,
        eta_seconds: Some(0),
    });

    Ok(DownloadOutcome {
        status,
        degradation_step,
        verify_result,
        files_verified,
        files_deferred,
        files_repaired: quarantined_files.len(),
        bytes_transferred,
        total_bytes: selected_total_bytes,
        mirror_switches,
        retry_count,
        host_used: clean_host,
        quarantined_files,
        deficit_bytes: None,
        message_en: if files_deferred > 0 {
            format!("Critical game files verified ({files_verified} ready, {files_deferred} optional deferred for later repair).")
        } else {
            format!("All {files_verified} game data files downloaded and verified.")
        },
        message_ar: if files_deferred > 0 {
            format!("تم تحميل والتحقق من الملفات الأساسية ({files_verified} جاهز، و{files_deferred} اختياري لاحقاً).")
        } else {
            format!("تم تحميل جميع ملفات البيانات ({files_verified}) والتحقق من بصمتها بنجاح.")
        },
    })
}

/// D5 step 4 & D7: re-hashes all files on disk, quarantines corrupt files, and fetches ONLY missing, deferred, or corrupt files.
pub async fn verify_and_repair<F>(
    client: &Client,
    manifest: &GameManifestV2,
    public_key: &[u8; 32],
    target_dir: &Path,
    cfg: &DownloaderConfig,
    refetch_missing: bool,
    cancel_flag: Option<&std::sync::atomic::AtomicBool>,
    mut on_progress: F,
) -> Result<VerifyRepairReport>
where
    F: FnMut(DownloadProgressEvent),
{
    verify_manifest_v2(manifest, public_key)?;
    let ver_status = check_min_client_version(&cfg.current_client_version, &manifest.min_client_version)?;
    if ver_status.update_required {
        return Ok(VerifyRepairReport {
            ok: false,
            cancelled: false,
            update_required: true,
            auth_failed: false,
            verified_ok: 0,
            repaired: 0,
            fetched_deferred: 0,
            missing_unrepaired: manifest.files.len(),
            quarantined_files: Vec::new(),
            bytes_transferred: 0,
            mirror_switches: 0,
            retry_count: 0,
            host_used: "local-verify".to_owned(),
            message_en: format!(
                "Setup update required: current version {} is below manifest minimum {}. Download the latest DukkanGamesLauncher-Setup.exe and try again.",
                ver_status.current_version, ver_status.min_required_version
            ),
            message_ar: format!(
                "يلزم تحديث أداة التثبيت: الإصدار الحالي {} أقدم من الحد الأدنى المطلوب {}. حمّل أحدث نسخة من DukkanGamesLauncher-Setup.exe وأعد المحاولة.",
                ver_status.current_version, ver_status.min_required_version
            ),
        });
    }
    if cancel_flag.is_some_and(|c| c.load(Ordering::SeqCst)) {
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
            message_en: "Verification paused cleanly.".to_owned(),
            message_ar: "تم إيقاف الفحص مؤقتاً.".to_owned(),
        });
    }
    if refetch_missing {
        let fs_name = cfg
            .fs_checker
            .filesystem_name(target_dir)
            .unwrap_or_else(|_| "UNKNOWN".to_owned());
        if is_fat32_or_fat(&fs_name) {
            let check = validate_target_filesystem(&fs_name);
            return Ok(VerifyRepairReport {
                ok: false,
                cancelled: false,
                update_required: false,
                auth_failed: false,
                verified_ok: 0,
                repaired: 0,
                fetched_deferred: 0,
                missing_unrepaired: manifest.files.len(),
                quarantined_files: Vec::new(),
                bytes_transferred: 0,
                mirror_switches: 0,
                retry_count: 0,
                host_used: "local-verify".to_owned(),
                message_en: check.detail_en,
                message_ar: check.detail_ar,
            });
        }
        fs::create_dir_all(target_dir)?;
        let all_paths: BTreeSet<String> = manifest.files.iter().map(|f| f.path.clone()).collect();
        let already = estimate_committed_bytes_selected(manifest, target_dir, &all_paths);
        let needed = remaining_space_needed_with_cap(
            manifest.total_bytes,
            already,
            RESUME_MIN_DISK_HEADROOM_BYTES,
        );
        match cfg.space_provider.available_bytes(target_dir) {
            Ok(avail) if avail < needed => {
                let deficit_gb = format_gb(needed.saturating_sub(avail)).max(0.01);
                return Ok(VerifyRepairReport {
                    ok: false,
                    cancelled: false,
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
                    message_en: format!(
                        "Not enough free space to repair missing files (free up {deficit_gb:.2} GB and try again)."
                    ),
                    message_ar: format!(
                        "المساحة المتاحة غير كافية لإصلاح الملفات الناقصة (حرّر {deficit_gb:.2} غيغابايت ثم أعد المحاولة)."
                    ),
                });
            }
            Err(err) => {
                return Ok(VerifyRepairReport {
                    ok: false,
                    cancelled: false,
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
                    message_en: format!("Could not check free disk space before repair ({err})."),
                    message_ar: "تعذر فحص المساحة المتاحة على القرص قبل الإصلاح.".to_owned(),
                });
            }
            Ok(_) => {}
        }
    }

    let _sleep_guard = if refetch_missing { Some(SleepLockGuard::acquire()) } else { None };
    // Read-only verification must never create/modify files in target_dir or double-hash via journal init.
    let mut journal = if refetch_missing {
        Some(load_or_init_journal(manifest, target_dir, cfg.chunk_size)?)
    } else {
        None
    };
    let mut pool = HostHealthPool::new(cfg.breaker_threshold, cfg.breaker_cooldown);
    let mut verified_ok = 0usize;
    let mut repaired = 0usize;
    let mut fetched_deferred = 0usize;
    let mut missing_unrepaired = 0usize;
    let mut cancelled = false;
    let mut auth_failed = false;
    let mut disk_full_deficit: Option<u64> = None;
    let mut files_checked = 0usize;
    let mut quarantined_files = Vec::new();
    let mut bytes_transferred = 0u64;
    let mut mirror_switches = 0u32;
    let mut retry_count = 0u32;
    let mut last_host = "local-verify".to_owned();

    let total_files = manifest.files.len();
    let all_manifest_paths: BTreeSet<String> = manifest.files.iter().map(|f| f.path.clone()).collect();
    let mut scanned_bytes = 0u64;
    let mut verified_bytes = 0u64;
    let mut speed_estimator = SpeedEstimator::new();
    for (idx, mf) in manifest.files.iter().enumerate() {
        if cancel_flag.is_some_and(|c| c.load(Ordering::SeqCst)) {
            cancelled = true;
            break;
        }
        on_progress(DownloadProgressEvent {
            current_file: mf.path.clone(),
            files_done: idx,
            files_total: total_files,
            bytes_done: if refetch_missing { verified_bytes } else { scanned_bytes },
            total_bytes: manifest.total_bytes,
            active_host: sanitize_host_label(&last_host),
            stage: "verifying".to_owned(),
            speed_bps: 0,
            eta_seconds: None,
        });
        if cancel_flag.is_some_and(|c| c.load(Ordering::SeqCst)) {
            cancelled = true;
            break;
        }
        let was_deferred = journal
            .as_ref()
            .and_then(|j| j.files.get(&mf.path))
            .is_some_and(|e| e.status == FileJournalStatus::Deferred);
        let dest = safe_join(target_dir, &mf.path)?;

        let mut needs_fetch = false;
        let mut was_corrupt = false;
        if dest.is_file() {
            if is_user_mutable_game_file(&mf.path) {
                verified_ok += 1;
                verified_bytes = verified_bytes.saturating_add(mf.size);
                if let Some(entry) = journal.as_mut().and_then(|j| j.files.get_mut(&mf.path)) {
                    entry.status = FileJournalStatus::Verified;
                    entry.bytes_committed = mf.size;
                }
                scanned_bytes = scanned_bytes.saturating_add(mf.size);
                files_checked += 1;
                continue;
            }
            let meta = fs::metadata(&dest)?;
            let matched = if meta.len() == mf.size {
                match sha256_file_hex_async_cancellable(&dest, cancel_flag).await? {
                    Some(sha) => sha == mf.sha256,
                    None => {
                        cancelled = true;
                        break;
                    }
                }
            } else {
                false
            };
            if matched {
                verified_ok += 1;
                verified_bytes = verified_bytes.saturating_add(mf.size);
                if let Some(entry) = journal.as_mut().and_then(|j| j.files.get_mut(&mf.path)) {
                    entry.status = FileJournalStatus::Verified;
                    entry.bytes_committed = mf.size;
                }
            } else if refetch_missing {
                let q = quarantine_file(target_dir, &dest, &mf.path)?;
                quarantined_files.push(q.to_string_lossy().into_owned());
                was_corrupt = true;
                needs_fetch = true;
                if let Some(entry) = journal.as_mut().and_then(|j| j.files.get_mut(&mf.path)) {
                    entry.status = FileJournalStatus::Quarantined;
                    entry.completed_chunks.clear();
                    entry.chunk_progress.clear();
                    entry.bytes_committed = 0;
                }
            } else {
                // Read-only verify must never move or mutate files in a user-selected folder!
                was_corrupt = true;
                needs_fetch = true;
            }
        } else {
            needs_fetch = true;
        }

        if needs_fetch {
            if let Some(j) = journal.as_mut() {
                let res = download_single_file_resumable(
                    client,
                    mf,
                    target_dir,
                    cfg,
                    &mut pool,
                    j,
                    &all_manifest_paths,
                    cancel_flag,
                    idx,
                    total_files,
                    manifest.total_bytes,
                    &mut bytes_transferred,
                    &mut mirror_switches,
                    &mut retry_count,
                    &mut last_host,
                    &mut quarantined_files,
                    &mut speed_estimator,
                    &mut on_progress,
                )
                .await;
                match res {
                    Ok(()) => {
                        verified_bytes = verified_bytes.saturating_add(mf.size);
                        if was_corrupt {
                            repaired += 1;
                        } else if was_deferred {
                            fetched_deferred += 1;
                        } else {
                            repaired += 1;
                        }
                    }
                    Err(ChunkTransferError::Aborted) => {
                        cancelled = true;
                        break;
                    }
                    Err(ChunkTransferError::DiskFull { deficit_bytes }) => {
                        missing_unrepaired += 1;
                        disk_full_deficit = Some(deficit_bytes);
                        break;
                    }
                    Err(ChunkTransferError::Unauthorized(_)) => {
                        auth_failed = true;
                        missing_unrepaired += 1;
                        break;
                    }
                    Err(_) => {
                        missing_unrepaired += 1;
                    }
                }
            } else {
                missing_unrepaired += 1;
            }
        }
        files_checked = idx + 1;
        scanned_bytes = scanned_bytes.saturating_add(mf.size);
    }

    let ok = !cancelled && !auth_failed && disk_full_deficit.is_none() && missing_unrepaired == 0;
    on_progress(DownloadProgressEvent {
        current_file: String::new(),
        files_done: if ok {
            total_files
        } else if cancelled || disk_full_deficit.is_some() {
            files_checked
        } else {
            verified_ok
                .saturating_add(repaired)
                .saturating_add(fetched_deferred)
        },
        files_total: total_files,
        bytes_done: if ok {
            manifest.total_bytes
        } else if !refetch_missing {
            scanned_bytes.min(manifest.total_bytes)
        } else {
            verified_bytes.min(manifest.total_bytes)
        },
        total_bytes: manifest.total_bytes,
        active_host: sanitize_host_label(&last_host),
        stage: if cancelled || disk_full_deficit.is_some() {
            "paused"
        } else if ok {
            "done"
        } else {
            "error"
        }
        .to_owned(),
        speed_bps: 0,
        eta_seconds: None,
    });

    if let Some(ref mut j) = journal {
        save_journal(target_dir, j)?;
    }

    if ok {
        write_game_meta(target_dir, manifest);
    }
    let verify_result = if cancelled {
        "cancelled".to_owned()
    } else if auth_failed {
        "unauthorized".to_owned()
    } else if !ok {
        "failed".to_owned()
    } else if !refetch_missing && bytes_transferred == 0 {
        "manual".to_owned()
    } else if repaired > 0 || fetched_deferred > 0 {
        "repaired".to_owned()
    } else {
        "ok".to_owned()
    };

    if !cancelled
        && let Some(api_base) = &cfg.api_base
    {
        let _ = send_telemetry_with_receipt(
            client,
            api_base,
            &TelemetryReport {
                game_id: manifest.game_id.clone(),
                app_version: cfg.current_client_version.clone(),
                data_version: Some(manifest.data_version.clone()),
                host_used: sanitize_host_label(&last_host),
                bytes_downloaded: bytes_transferred,
                mirror_switches,
                retry_count,
                verify_result,
                degradation_step: if !refetch_missing { 5 } else { 4 },
                os_summary: None,
            },
            cfg.activation_receipt.as_ref(),
        )
        .await;
    }

    let (message_en, message_ar) = if cancelled {
        if refetch_missing {
            (
                "Verification / repair paused cleanly. Click 'Verify / Repair Files' anytime to continue.".to_owned(),
                "تم إيقاف الفحص والإصلاح مؤقتاً. يمكنك الضغط على «فحص وإصلاح الملفات» للمتابعة في أي وقت.".to_owned(),
            )
        } else {
            (
                "Folder check paused cleanly. Click 'Use This Folder' again when you're ready.".to_owned(),
                "تم إيقاف فحص المجلد مؤقتاً. اضغط «اعتماد هذا المجلد» مجدداً عندما تكون جاهزاً.".to_owned(),
            )
        }
    } else if auth_failed {
        (
            "Download authorization was rejected (HTTP 401). Click Back, paste your DKN code on Step 2, and click Activate to refresh your PC license.".to_owned(),
            "تم رفض تصريح التحميل من الخادم (401). اضغط «رجوع» وأعد لصق كود التفعيل DKN في الخطوة 2 لتحديث ترخيص جهازك ثم أعد المحاولة.".to_owned(),
        )
    } else if let Some(deficit) = disk_full_deficit {
        let deficit_gb = format_gb(deficit).max(0.01);
        (
            format!(
                "Repair paused because the drive ran out of space. Free up at least {deficit_gb:.2} GB and click 'Verify / Repair Files' again — your progress is saved."
            ),
            format!(
                "توقف الإصلاح لعدم وجود مساحة كافية على القرص. حرّر {deficit_gb:.2} غيغابايت على الأقل ثم اضغط «فحص وإصلاح الملفات» مجدداً — تم حفظ التقدم."
            ),
        )
    } else if ok {
        if repaired == 0 && fetched_deferred == 0 {
            (
                format!("Verification complete: all {verified_ok} game files verified."),
                format!("اكتمل الفحص: جميع ملفات اللعبة ({verified_ok}) سليمة وموثقة."),
            )
        } else {
            (
                format!(
                    "Verification complete: {verified_ok} valid, {repaired} repaired, {fetched_deferred} deferred files fetched."
                ),
                format!(
                    "اكتمل الفحص والإصلاح: {verified_ok} سليم، {repaired} تم إصلاحه، {fetched_deferred} ملف إضافي تم إكماله."
                ),
            )
        }
    } else {
        (
            format!("{missing_unrepaired} file(s) still missing or damaged."),
            format!("لا يزال هناك {missing_unrepaired} ملفات ناقصة أو تالفة."),
        )
    };

    Ok(VerifyRepairReport {
        ok,
        cancelled,
        update_required: false,
        auth_failed,
        verified_ok,
        repaired,
        fetched_deferred,
        missing_unrepaired,
        quarantined_files,
        bytes_transferred,
        mirror_switches,
        retry_count,
        host_used: sanitize_host_label(&last_host),
        message_en,
        message_ar,
    })
}

/// D5 step 5: writes a downloadable checklist of exact file paths, sizes, hashes, and mirror URLs.
pub fn export_file_checklist(manifest: &GameManifestV2, out_path: &Path) -> Result<()> {
    let mut lines = Vec::new();
    lines.push(format!(
        "# Dukkan Games Data Checklist | gameId={} | dataVersion={} | totalBytes={} | rootsHash={}",
        manifest.game_id, manifest.data_version, manifest.total_bytes, manifest.roots_hash
    ));
    lines.push("# Format: [CRITICAL|OPTIONAL]\tpath\tsize_bytes\tsha256\tprimary_url\tfallback_urls...".to_owned());
    for f in &manifest.files {
        let kind = if f.critical { "CRITICAL" } else { "OPTIONAL" };
        let urls: Vec<&str> = f.mirrors.iter().map(|m| m.url.as_str()).collect();
        lines.push(format!(
            "{kind}\t{}\t{}\t{}\t{}",
            f.path,
            f.size,
            f.sha256,
            urls.join("\t")
        ));
    }
    atomic_write_bytes(out_path, (lines.join("\n") + "\n").as_bytes())
}

/// D5 step 6: detects optional `dukkan-offline-data` package next to the setup executable.
pub fn detect_offline_bundle(exe_dir: &Path, public_key: &[u8; 32]) -> OfflineBundleInfo {
    let bundle_dir = exe_dir.join("dukkan-offline-data");
    let manifest_path = bundle_dir.join("data-manifest.json");
    if bundle_dir.is_dir() && manifest_path.is_file() {
        if let Ok(raw) = fs::read_to_string(&manifest_path) {
            if let Ok(manifest) = parse_and_verify_manifest(&raw, public_key) {
                return OfflineBundleInfo {
                    found: true,
                    bundle_dir: bundle_dir.to_string_lossy().into_owned(),
                    has_manifest: true,
                    game_id: Some(manifest.game_id),
                    data_version: Some(manifest.data_version),
                    file_count: manifest.files.len(),
                    total_bytes: manifest.total_bytes,
                };
            }
        }
    }
    OfflineBundleInfo {
        found: false,
        bundle_dir: bundle_dir.to_string_lossy().into_owned(),
        has_manifest: manifest_path.is_file(),
        game_id: None,
        data_version: None,
        file_count: 0,
        total_bytes: 0,
    }
}

/// D5 step 6: verifies and imports all valid files from an offline package directory into target_dir.
pub fn import_offline_bundle(
    bundle_dir: &Path,
    target_dir: &Path,
    public_key: &[u8; 32],
    cfg: &DownloaderConfig,
) -> Result<VerifyRepairReport> {
    import_offline_bundle_with_progress(bundle_dir, target_dir, public_key, cfg, None, |_| {})
}

pub fn import_offline_bundle_with_progress<F>(
    bundle_dir: &Path,
    target_dir: &Path,
    public_key: &[u8; 32],
    cfg: &DownloaderConfig,
    cancel_flag: Option<&std::sync::atomic::AtomicBool>,
    mut on_progress: F,
) -> Result<VerifyRepairReport>
where
    F: FnMut(DownloadProgressEvent),
{
    let manifest_path = bundle_dir.join("data-manifest.json");
    let raw = fs::read_to_string(&manifest_path)
        .with_context(|| format!("Reading offline manifest {}", manifest_path.display()))?;
    let manifest = parse_and_verify_manifest(&raw, public_key)?;

    let ver_status = check_min_client_version(&cfg.current_client_version, &manifest.min_client_version)?;
    if ver_status.update_required {
        return Ok(VerifyRepairReport {
            ok: false,
            cancelled: false,
            update_required: true,
            auth_failed: false,
            verified_ok: 0,
            repaired: 0,
            fetched_deferred: 0,
            missing_unrepaired: manifest.files.len(),
            quarantined_files: Vec::new(),
            bytes_transferred: 0,
            mirror_switches: 0,
            retry_count: 0,
            host_used: "offline-bundle".to_owned(),
            message_en: format!(
                "Setup update required: current version {} is below manifest minimum {}. Download the latest DukkanGamesLauncher-Setup.exe and retry offline import.",
                ver_status.current_version, ver_status.min_required_version
            ),
            message_ar: format!(
                "يلزم تحديث أداة التثبيت: الإصدار الحالي {} أقدم من الحد الأدنى المطلوب {}. حمّل أحدث نسخة من DukkanGamesLauncher-Setup.exe ثم أعد المحاولة.",
                ver_status.current_version, ver_status.min_required_version
            ),
        });
    }

    let same_dir = match (fs::canonicalize(bundle_dir), fs::canonicalize(target_dir)) {
        (Ok(a), Ok(b)) => a == b,
        _ => bundle_dir
            .to_string_lossy()
            .trim_end_matches(['/', '\\'])
            .eq_ignore_ascii_case(target_dir.to_string_lossy().trim_end_matches(['/', '\\'])),
    };
    if same_dir {
        return Ok(VerifyRepairReport {
            ok: false,
            cancelled: false,
            update_required: false,
            auth_failed: false,
            verified_ok: 0,
            repaired: 0,
            fetched_deferred: 0,
            missing_unrepaired: manifest.files.len(),
            quarantined_files: Vec::new(),
            bytes_transferred: 0,
            mirror_switches: 0,
            retry_count: 0,
            host_used: "offline-bundle".to_owned(),
            message_en: "Offline bundle folder and target game folder are the same location. Choose 'I Already Have the Files' to verify and use that folder directly, or pick a different target folder.".to_owned(),
            message_ar: "مجلد الحزمة المدمجة هو نفسه مجلد اللعبة المستهدف. استخدم خيار «لدي الملفات بالفعل» لاعتماد هذا المجلد مباشرة، أو اختر مجلد تثبيت مختلفاً.".to_owned(),
        });
    }

    let fs_name = cfg
        .fs_checker
        .filesystem_name(target_dir)
        .unwrap_or_else(|_| "UNKNOWN".to_owned());
    if is_fat32_or_fat(&fs_name) {
        let check = validate_target_filesystem(&fs_name);
        return Ok(VerifyRepairReport {
            ok: false,
            cancelled: false,
            update_required: false,
            auth_failed: false,
            verified_ok: 0,
            repaired: 0,
            fetched_deferred: 0,
            missing_unrepaired: manifest.files.len(),
            quarantined_files: Vec::new(),
            bytes_transferred: 0,
            mirror_switches: 0,
            retry_count: 0,
            host_used: "offline-bundle".to_owned(),
            message_en: check.detail_en,
            message_ar: check.detail_ar,
        });
    }
    let avail = cfg.space_provider.available_bytes(target_dir).unwrap_or(0);
    let already = estimate_committed_bytes(&manifest, target_dir);
    let req = required_space_with_headroom(manifest.total_bytes).saturating_sub(already);
    if avail < req {
        let deficit_gb = format_gb(req.saturating_sub(avail)).max(0.01);
        return Ok(VerifyRepairReport {
            ok: false,
            cancelled: false,
            update_required: false,
            auth_failed: false,
            verified_ok: 0,
            repaired: 0,
            fetched_deferred: 0,
            missing_unrepaired: manifest.files.len(),
            quarantined_files: Vec::new(),
            bytes_transferred: 0,
            mirror_switches: 0,
            retry_count: 0,
            host_used: "offline-bundle".to_owned(),
            message_en: format!("Insufficient disk space to import offline bundle. Free up {deficit_gb:.2} GB on the target NTFS drive and try again."),
            message_ar: format!("المساحة على القرص غير كافية لاستيراد الحزمة. حرّر {deficit_gb:.2} غيغابايت على الأقل ثم أعد المحاولة."),
        });
    }

    fs::create_dir_all(target_dir)?;
    let mut journal = load_or_init_journal(&manifest, target_dir, cfg.chunk_size)?;
    let mut verified_ok = 0usize;
    let mut missing_unrepaired = 0usize;
    let mut cancelled = false;
    let mut disk_full_deficit: Option<u64> = None;
    let mut files_processed = 0usize;
    let quarantined_files = Vec::new();
    let mut bytes_transferred = 0u64;
    let mut processed_bytes = 0u64;
    let total_files = manifest.files.len();

    for (idx, mf) in manifest.files.iter().enumerate() {
        if cancel_flag.is_some_and(|c| c.load(std::sync::atomic::Ordering::SeqCst)) {
            cancelled = true;
            break;
        }
        on_progress(DownloadProgressEvent {
            current_file: mf.path.clone(),
            files_done: idx,
            files_total: total_files,
            bytes_done: processed_bytes,
            total_bytes: manifest.total_bytes,
            active_host: "offline-bundle".to_owned(),
            stage: "importing".to_owned(),
            speed_bps: 0,
            eta_seconds: None,
        });
        if cancel_flag.is_some_and(|c| c.load(Ordering::SeqCst)) {
            cancelled = true;
            break;
        }
        let src = safe_join(bundle_dir, &mf.path)?;
        let dst = safe_join(target_dir, &mf.path)?;

        // Resume skip: if target already holds an identical verified file, skip hashing/copying src.
        if dst.is_file() && fs::metadata(&dst).is_ok_and(|m| m.len() == mf.size) {
            match sha256_file_hex_cancellable(&dst, cancel_flag)? {
                Some(existing_sha) if existing_sha == mf.sha256 => {
                    verified_ok += 1;
                    files_processed = idx + 1;
                    processed_bytes = processed_bytes.saturating_add(mf.size);
                    if let Some(entry) = journal.files.get_mut(&mf.path) {
                        entry.status = FileJournalStatus::Verified;
                        entry.bytes_committed = mf.size;
                    }
                    continue;
                }
                None => {
                    cancelled = true;
                    break;
                }
                _ => {}
            }
        }

        if !src.is_file() {
            missing_unrepaired += 1;
            files_processed = idx + 1;
            processed_bytes = processed_bytes.saturating_add(mf.size);
            continue;
        }
        let meta = fs::metadata(&src)?;
        let src_valid = if meta.len() == mf.size {
            match sha256_file_hex_cancellable(&src, cancel_flag)? {
                Some(sha) => sha == mf.sha256,
                None => {
                    cancelled = true;
                    break;
                }
            }
        } else {
            false
        };
        if !src_valid {
            // Do not copy multi-GB corrupt files from removable media into target_dir/.quarantine.
            missing_unrepaired += 1;
            files_processed = idx + 1;
            processed_bytes = processed_bytes.saturating_add(mf.size);
            continue;
        }
        if cancel_flag.is_some_and(|c| c.load(Ordering::SeqCst)) {
            cancelled = true;
            break;
        }
        if let Some(parent) = dst.parent() {
            fs::create_dir_all(parent)?;
        }
        let tmp_dst = part_path_for(target_dir, &mf.path)?;
        match copy_file_cancellable(&src, &tmp_dst, cancel_flag) {
            Ok(false) => {
                cancelled = true;
                break;
            }
            Ok(true) => {}
            Err(err) if is_storage_full_error(&err) => {
                let _ = fs::remove_file(&tmp_dst);
                disk_full_deficit = Some(mf.size);
                missing_unrepaired += 1;
                break;
            }
            Err(err) => {
                let _ = fs::remove_file(&tmp_dst);
                return Err(err);
            }
        }
        match sha256_file_hex_cancellable(&tmp_dst, cancel_flag)? {
            None => {
                let _ = fs::remove_file(&tmp_dst);
                cancelled = true;
                break;
            }
            Some(post_sha) if post_sha != mf.sha256 => {
                let _ = fs::remove_file(&tmp_dst);
                missing_unrepaired += 1;
                files_processed = idx + 1;
                processed_bytes = processed_bytes.saturating_add(mf.size);
                continue;
            }
            Some(_) => {}
        }
        if dst.exists() {
            let _ = fs::remove_file(&dst);
        }
        fs::rename(&tmp_dst, &dst)?;
        verified_ok += 1;
        files_processed = idx + 1;
        bytes_transferred = bytes_transferred.saturating_add(mf.size);
        processed_bytes = processed_bytes.saturating_add(mf.size);
        if let Some(entry) = journal.files.get_mut(&mf.path) {
            entry.status = FileJournalStatus::Verified;
            entry.bytes_committed = mf.size;
        }
    }

    on_progress(DownloadProgressEvent {
        current_file: String::new(),
        files_done: if cancelled || disk_full_deficit.is_some() { files_processed } else { total_files },
        files_total: total_files,
        bytes_done: processed_bytes.min(manifest.total_bytes),
        total_bytes: manifest.total_bytes,
        active_host: "offline-bundle".to_owned(),
        stage: if cancelled || disk_full_deficit.is_some() { "paused" } else { "done" }.to_owned(),
        speed_bps: 0,
        eta_seconds: None,
    });

    save_journal(target_dir, &mut journal)?;
    let ok = !cancelled && disk_full_deficit.is_none() && missing_unrepaired == 0;
    let (message_en, message_ar) = if let Some(deficit) = disk_full_deficit {
        let deficit_gb = format_gb(deficit).max(0.01);
        (
            format!("Offline import paused because the drive ran out of space. Free up at least {deficit_gb:.2} GB and click Import again to resume."),
            format!("توقف استيراد الحزمة لامتلاء القرص. حرّر {deficit_gb:.2} غيغابايت على الأقل ثم اضغط استيراد مجدداً للمتابعة."),
        )
    } else if cancelled {
        (
            format!(
                "Offline import paused cleanly ({verified_ok} file(s) already imported). Click Import again anytime to continue."
            ),
            format!(
                "تم إيقاف استيراد الحزمة مؤقتاً (تم استيراد {verified_ok} ملفات). اضغط استيراد مجدداً للمتابعة في أي وقت."
            ),
        )
    } else if ok {
        (
            format!("Imported and verified {verified_ok} offline bundle files."),
            format!("تم استيراد والتحقق من {verified_ok} ملفات من الحزمة المدمجة بنجاح."),
        )
    } else {
        (
            format!("Imported {verified_ok} files; {missing_unrepaired} missing or damaged."),
            format!("تم استيراد {verified_ok} ملفات، وتبقى {missing_unrepaired} ملفات تالفة أو ناقصة."),
        )
    };
    Ok(VerifyRepairReport {
        ok,
        cancelled,
        update_required: false,
        auth_failed: false,
        verified_ok,
        repaired: 0,
        fetched_deferred: 0,
        missing_unrepaired,
        quarantined_files,
        bytes_transferred,
        mirror_switches: 0,
        retry_count: 0,
        host_used: "offline-bundle".to_owned(),
        message_en,
        message_ar,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verifies_canonical_node_generated_test_vector_with_embedded_key() {
        let vector_raw = include_str!("../../tools/manifest/test-vector.json");
        let parsed: serde_json::Value = serde_json::from_str(vector_raw).unwrap();
        let manifest: GameManifestV2 = serde_json::from_value(parsed["manifest"].clone()).unwrap();
        let payload = build_manifest_signing_payload(&manifest).unwrap();
        assert_eq!(payload, parsed["signingPayload"].as_str().unwrap());
        verify_manifest_v2(&manifest, MANIFEST_PUBLIC_KEY).unwrap();
    }

    #[tokio::test]
    async fn shrinking_file_truncates_oversized_part_instead_of_corrupting() {
        use ring::rand::SystemRandom;
        use ring::signature::{Ed25519KeyPair, KeyPair};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        struct TestFs;
        impl FilesystemChecker for TestFs {
            fn filesystem_name(&self, _path: &Path) -> Result<String> {
                Ok("NTFS".to_owned())
            }
        }
        struct TestSpace;
        impl DiskSpaceProvider for TestSpace {
            fn available_bytes(&self, _path: &Path) -> Result<u64> {
                Ok(100_000_000)
            }
        }

        let payload = b"shrunk-version-payload".to_vec();
        let mut hasher = Sha256::new();
        hasher.update(&payload);
        let sha = hex::encode(hasher.finalize());

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let srv_payload = payload.clone();
        let srv = tokio::spawn(async move {
            for _ in 0..4 {
                let Ok((mut s, _)) = listener.accept().await else { break };
                let p = srv_payload.clone();
                tokio::spawn(async move {
                    let mut buf = [0u8; 1024];
                    let _ = s.read(&mut buf).await;
                    let hdr = format!(
                        "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 0-{}/{}\r\nContent-Length: {}\r\n\r\n",
                        p.len() - 1,
                        p.len(),
                        p.len()
                    );
                    let _ = s.write_all(hdr.as_bytes()).await;
                    let _ = s.write_all(&p).await;
                });
            }
        });

        let rng = SystemRandom::new();
        let pkcs8 = Ed25519KeyPair::generate_pkcs8(&rng).unwrap();
        let kp = Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).unwrap();
        let pub_raw: [u8; 32] = kp.public_key().as_ref().try_into().unwrap();

        let files = vec![ManifestFile {
            path: "bin/shrink.bin".to_owned(),
            size: payload.len() as u64,
            sha256: sha,
            critical: true,
            mirrors: vec![ManifestMirror {
                url: format!("http://127.0.0.1:{port}/shrink.bin"),
                priority: 1,
            }],
        }];
        let roots_hash = compute_roots_hash(&files).unwrap();
        let mut manifest = GameManifestV2 {
            schema_version: 2,
            game_id: "dukkan-game-data".to_owned(),
            data_version: "2026.12.2".to_owned(),
            total_bytes: payload.len() as u64,
            min_client_version: "1.0.0".to_owned(),
            files,
            roots_hash,
            signature: String::new(),
        };
        let sp = build_manifest_signing_payload(&manifest).unwrap();
        manifest.signature = hex::encode(kp.sign(sp.as_bytes()).as_ref());

        let dest = tempfile::tempdir().unwrap();
        fs::create_dir_all(dest.path().join("bin")).unwrap();
        // Pre-seed oversized stale .part from an earlier larger manifest version
        fs::write(dest.path().join("bin/shrink.bin.part"), vec![b'X'; 4096]).unwrap();

        let cfg = DownloaderConfig {
            chunk_size: 4096,
            fs_checker: Arc::new(TestFs),
            space_provider: Arc::new(TestSpace),
            ..DownloaderConfig::default()
        };
        let out = download_game_data(&Client::new(), &manifest, &pub_raw, dest.path(), DownloadMode::Full, &cfg, None, |_| {})
            .await
            .unwrap();
        srv.abort();
        assert_eq!(out.status, "completed");
        assert!(out.quarantined_files.is_empty());
        assert_eq!(fs::read(dest.path().join("bin/shrink.bin")).unwrap(), payload);
    }

    #[test]
    fn offline_import_rejects_self_directory_and_skips_already_verified_files() {
        use ring::rand::SystemRandom;
        use ring::signature::{Ed25519KeyPair, KeyPair};

        struct TestFs;
        impl FilesystemChecker for TestFs {
            fn filesystem_name(&self, _path: &Path) -> Result<String> {
                Ok("NTFS".to_owned())
            }
        }
        struct TestSpace;
        impl DiskSpaceProvider for TestSpace {
            fn available_bytes(&self, _path: &Path) -> Result<u64> {
                Ok(100_000_000)
            }
        }

        let tmp = tempfile::tempdir().unwrap();
        let bundle = tmp.path().join("bundle");
        let target = tmp.path().join("target");
        fs::create_dir_all(bundle.join("bin")).unwrap();
        fs::create_dir_all(target.join("bin")).unwrap();
        let data = b"already-imported-bytes".to_vec();
        let mut h = Sha256::new();
        h.update(&data);
        let sha = hex::encode(h.finalize());
        fs::write(bundle.join("bin/a.bin"), &data).unwrap();
        fs::write(target.join("bin/a.bin"), &data).unwrap();

        let rng = SystemRandom::new();
        let pkcs8 = Ed25519KeyPair::generate_pkcs8(&rng).unwrap();
        let kp = Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).unwrap();
        let pub_raw: [u8; 32] = kp.public_key().as_ref().try_into().unwrap();
        let files = vec![ManifestFile {
            path: "bin/a.bin".to_owned(),
            size: data.len() as u64,
            sha256: sha,
            critical: true,
            mirrors: vec![ManifestMirror {
                url: "https://cdn.dukkangames.com/data/2026.12.2/bin/a.bin".to_owned(),
                priority: 1,
            }],
        }];
        let roots_hash = compute_roots_hash(&files).unwrap();
        let mut manifest = GameManifestV2 {
            schema_version: 2,
            game_id: "dukkan-game-data".to_owned(),
            data_version: "2026.12.2".to_owned(),
            total_bytes: data.len() as u64,
            min_client_version: "1.0.0".to_owned(),
            files,
            roots_hash,
            signature: String::new(),
        };
        let sp = build_manifest_signing_payload(&manifest).unwrap();
        manifest.signature = hex::encode(kp.sign(sp.as_bytes()).as_ref());
        fs::write(bundle.join("data-manifest.json"), serde_json::to_vec_pretty(&manifest).unwrap()).unwrap();

        let cfg = DownloaderConfig {
            current_client_version: "2.0.0".to_owned(),
            fs_checker: Arc::new(TestFs),
            space_provider: Arc::new(TestSpace),
            ..DownloaderConfig::default()
        };

        // 1. Self-import rejection
        let same_rep = import_offline_bundle(&bundle, &bundle, &pub_raw, &cfg).unwrap();
        assert!(!same_rep.ok);
        assert!(same_rep.message_en.contains("same location"));

        // 2. Resume skip: target already holds matching verified file -> 0 bytes transferred
        let resume_rep = import_offline_bundle(&bundle, &target, &pub_raw, &cfg).unwrap();
        assert!(resume_rep.ok);
        assert_eq!(resume_rep.verified_ok, 1);
        assert_eq!(resume_rep.bytes_transferred, 0);
    }

    #[tokio::test]
    async fn attaches_x_dukkan_receipt_header_only_to_trusted_cdn_hosts() {
        use std::sync::{Arc, Mutex};
        use ring::rand::SystemRandom;
        use ring::signature::{Ed25519KeyPair, KeyPair};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        assert!(should_attach_receipt_url("https://cdn.dukkangames.com/data/2026.12.14/a.bin"));
        assert!(!should_attach_receipt_url("https://archive.org/download/file.bin"));

        struct TestFs;
        impl FilesystemChecker for TestFs {
            fn filesystem_name(&self, _path: &Path) -> Result<String> {
                Ok("NTFS".to_owned())
            }
        }
        struct TestSpace;
        impl DiskSpaceProvider for TestSpace {
            fn available_bytes(&self, _path: &Path) -> Result<u64> {
                Ok(100_000_000)
            }
        }

        let payload = b"cdn-gated-payload".to_vec();
        let mut h = Sha256::new();
        h.update(&payload);
        let sha = hex::encode(h.finalize());

        let seen_header = Arc::new(Mutex::new(None::<String>));
        let seen_clone = Arc::clone(&seen_header);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let p_srv = payload.clone();
        let srv = tokio::spawn(async move {
            for _ in 0..4 {
                let Ok((mut s, _)) = listener.accept().await else { break };
                let p = p_srv.clone();
                let seen = Arc::clone(&seen_clone);
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    let n = s.read(&mut buf).await.unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    for line in req.lines() {
                        if let Some((k, v)) = line.split_once(':')
                            && k.eq_ignore_ascii_case("x-dukkan-receipt")
                        {
                            *seen.lock().unwrap() = Some(v.trim().to_owned());
                        }
                    }
                    let hdr = format!(
                        "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 0-{}/{}\r\nContent-Length: {}\r\n\r\n",
                        p.len() - 1,
                        p.len(),
                        p.len()
                    );
                    let _ = s.write_all(hdr.as_bytes()).await;
                    let _ = s.write_all(&p).await;
                });
            }
        });

        let rng = SystemRandom::new();
        let pkcs8 = Ed25519KeyPair::generate_pkcs8(&rng).unwrap();
        let kp = Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).unwrap();
        let pub_raw: [u8; 32] = kp.public_key().as_ref().try_into().unwrap();
        let files = vec![ManifestFile {
            path: "bin/gated.bin".to_owned(),
            size: payload.len() as u64,
            sha256: sha,
            critical: true,
            mirrors: vec![ManifestMirror {
                url: format!("http://127.0.0.1:{port}/gated.bin"),
                priority: 1,
            }],
        }];
        let roots_hash = compute_roots_hash(&files).unwrap();
        let mut manifest = GameManifestV2 {
            schema_version: 2,
            game_id: "dukkan-game-data".to_owned(),
            data_version: "2026.12.14".to_owned(),
            total_bytes: payload.len() as u64,
            min_client_version: "1.0.0".to_owned(),
            files,
            roots_hash,
            signature: String::new(),
        };
        let sp = build_manifest_signing_payload(&manifest).unwrap();
        manifest.signature = hex::encode(kp.sign(sp.as_bytes()).as_ref());

        let tmp = tempfile::tempdir().unwrap();
        let cfg = DownloaderConfig {
            current_client_version: "2.3.0".to_owned(),
            activation_receipt: Some(ActivationReceipt {
                version: Some(1),
                code_prefix: "DKN-ABCD".to_owned(),
                machine_hash: "a".repeat(64),
                activated_at: serde_json::Value::String("2026-12-14T00:00:00Z".to_owned()),
                issued_at: Some(serde_json::Value::String("2026-12-14T00:01:00Z".to_owned())),
                signature: Some("hmac".to_owned()),
                ed25519_sig: Some("01".repeat(64)),
            }),
            fs_checker: Arc::new(TestFs),
            space_provider: Arc::new(TestSpace),
            ..DownloaderConfig::default()
        };

        let out = download_game_data(&Client::new(), &manifest, &pub_raw, tmp.path(), DownloadMode::Full, &cfg, None, |_| {})
            .await
            .unwrap();
        srv.abort();
        assert_eq!(out.status, "completed");
        let sent_hdr = seen_header.lock().unwrap().clone().expect("X-Dukkan-Receipt header must be sent");
        assert!(!sent_hdr.is_empty());
    }

    #[test]
    fn parse_retry_after_seconds_clamps_to_safe_bounds() {
        let mut h = reqwest::header::HeaderMap::new();
        assert_eq!(parse_retry_after_seconds(&h), None);
        h.insert(reqwest::header::RETRY_AFTER, "0".parse().unwrap());
        assert_eq!(parse_retry_after_seconds(&h), Some(1));
        h.insert(reqwest::header::RETRY_AFTER, "15".parse().unwrap());
        assert_eq!(parse_retry_after_seconds(&h), Some(15));
        h.insert(reqwest::header::RETRY_AFTER, "999".parse().unwrap());
        assert_eq!(parse_retry_after_seconds(&h), Some(60));
        h.insert(reqwest::header::RETRY_AFTER, "not-a-number".parse().unwrap());
        assert_eq!(parse_retry_after_seconds(&h), None);
    }
}
