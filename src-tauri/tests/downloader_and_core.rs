use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::Write,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
    time::Duration,
};

use anyhow::Result;
use dukkan_setup::{
    activation::activate_code_with_api,
    evaluate_existing_folder,
    gamedownloader::{
        DownloadMode, DownloaderConfig, GameManifestV2, MANIFEST_PUBLIC_KEY, ManifestFile,
        ManifestMirror, compute_roots_hash, detect_offline_bundle, download_game_data,
        export_file_checklist, fetch_verified_manifest_with_timeout, import_offline_bundle,
        import_offline_bundle_with_progress, parse_and_verify_manifest,
        sha256_file_hex_async_cancellable, verify_and_repair,
    },
    installer::{
        MAX_CHECKSUMS_BYTES, MAX_SIGNATURE_BYTES, PORT_RELEASE_PUBLIC_KEY, PortInstallOptions,
        install_verified_port, install_verified_port_with_options, save_port_config,
    },
    preflight::{DiskSpaceProvider, FilesystemChecker, RebarProbe, classify_rebar_status},
    resolve_initial_locale_and_game_dir,
    telemetry::{TelemetryReport, send_telemetry},
};
use reqwest::Client;
use ring::{
    rand::SystemRandom,
    signature::{Ed25519KeyPair, KeyPair},
};
use sha2::{Digest, Sha256};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    sync::Mutex,
};
use zip::write::SimpleFileOptions;

struct TestKeypair {
    pkcs8: Vec<u8>,
    pub_raw: [u8; 32],
}

impl TestKeypair {
    fn generate() -> Self {
        let rng = SystemRandom::new();
        let doc = Ed25519KeyPair::generate_pkcs8(&rng).unwrap();
        let kp = Ed25519KeyPair::from_pkcs8(doc.as_ref()).unwrap();
        let mut pub_raw = [0u8; 32];
        pub_raw.copy_from_slice(kp.public_key().as_ref());
        Self {
            pkcs8: doc.as_ref().to_vec(),
            pub_raw,
        }
    }

    fn sign_manifest(&self, unsigned: &mut GameManifestV2) {
        let kp = Ed25519KeyPair::from_pkcs8(&self.pkcs8).unwrap();
        unsigned.roots_hash = compute_roots_hash(&unsigned.files).unwrap();
        let payload = dukkan_setup::gamedownloader::build_manifest_signing_payload(unsigned).unwrap();
        let sig = kp.sign(payload.as_bytes());
        unsigned.signature = hex::encode(sig.as_ref());
    }

    fn sign_bytes_hex(&self, data: &[u8]) -> Vec<u8> {
        let kp = Ed25519KeyPair::from_pkcs8(&self.pkcs8).unwrap();
        let sig = kp.sign(data);
        format!("{}\n", hex::encode(sig.as_ref())).into_bytes()
    }
}

struct MockFs(&'static str);
impl FilesystemChecker for MockFs {
    fn filesystem_name(&self, _path: &Path) -> Result<String> {
        Ok(self.0.to_owned())
    }
}

struct MockSpace(Arc<AtomicU64>);
impl DiskSpaceProvider for MockSpace {
    fn available_bytes(&self, _path: &Path) -> Result<u64> {
        Ok(self.0.load(Ordering::SeqCst))
    }
}

#[derive(Clone)]
struct MockRouteBehavior {
    body: Vec<u8>,
    fail_first_n: Arc<AtomicUsize>,
    always_500: Arc<AtomicBool>,
    truncate_after: Option<usize>,
    truncate_once: Arc<AtomicBool>,
    corrupt_once: Arc<AtomicBool>,
    requests_log: Arc<Mutex<Vec<String>>>,
}

async fn spawn_mock_http_server(
    routes: BTreeMap<String, MockRouteBehavior>,
) -> (String, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let routes = Arc::new(routes);

    let handle = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let routes_ref = Arc::clone(&routes);
            tokio::spawn(async move {
                let mut buf = vec![0u8; 8192];
                let n = match socket.read(&mut buf).await {
                    Ok(n) if n > 0 => n,
                    _ => return,
                };
                let req_str = String::from_utf8_lossy(&buf[..n]);
                let mut lines = req_str.lines();
                let first_line = lines.next().unwrap_or("");
                let mut parts = first_line.split_whitespace();
                let method = parts.next().unwrap_or("GET");
                let path = parts.next().unwrap_or("/");
                let mut range_hdr: Option<String> = None;
                for line in lines {
                    if let Some((k, v)) = line.split_once(':') {
                        if k.trim().eq_ignore_ascii_case("range") {
                            range_hdr = Some(v.trim().to_owned());
                        }
                    }
                }

                let Some(route) = routes_ref.get(path) else {
                    let _ = socket
                        .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                        .await;
                    return;
                };

                route
                    .requests_log
                    .lock()
                    .await
                    .push(format!("{method} {path} {:?}", range_hdr));

                if route.always_500.load(Ordering::SeqCst) {
                    let _ = socket
                        .write_all(b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 3\r\nConnection: close\r\n\r\nerr")
                        .await;
                    return;
                }

                let prev_fails = route.fail_first_n.load(Ordering::SeqCst);
                if prev_fails > 0 {
                    route.fail_first_n.fetch_sub(1, Ordering::SeqCst);
                    let _ = socket
                        .write_all(b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 3\r\nConnection: close\r\n\r\nerr")
                        .await;
                    return;
                }

                let total = route.body.len();
                if method == "HEAD" {
                    let hdr = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {total}\r\nAccept-Ranges: bytes\r\nConnection: close\r\n\r\n"
                    );
                    let _ = socket.write_all(hdr.as_bytes()).await;
                    return;
                }

                let (status_line, start, end_incl) = if let Some(rh) = range_hdr.as_deref() {
                    if let Some(spec) = rh.strip_prefix("bytes=") {
                        let (s, e) = spec.split_once('-').unwrap_or(("0", ""));
                        let start_idx: usize = s.parse().unwrap_or(0);
                        let end_idx: usize = if e.is_empty() {
                            total.saturating_sub(1)
                        } else {
                            e.parse::<usize>().unwrap_or(total - 1).min(total - 1)
                        };
                        if start_idx >= total || end_idx < start_idx {
                            let _ = socket
                                .write_all(b"HTTP/1.1 416 Range Not Satisfiable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                                .await;
                            return;
                        }
                        ("206 Partial Content", start_idx, end_idx)
                    } else {
                        ("200 OK", 0, total.saturating_sub(1))
                    }
                } else {
                    ("200 OK", 0, total.saturating_sub(1))
                };

                let mut slice = if total == 0 {
                    Vec::new()
                } else {
                    route.body[start..=end_incl].to_vec()
                };

                if route.corrupt_once.swap(false, Ordering::SeqCst) && !slice.is_empty() {
                    slice[0] ^= 0xff;
                }

                let slice_len = slice.len();
                let headers = if status_line.starts_with("206") {
                    format!(
                        "HTTP/1.1 206 Partial Content\r\nContent-Length: {slice_len}\r\nContent-Range: bytes {start}-{end_incl}/{total}\r\nAccept-Ranges: bytes\r\nConnection: close\r\n\r\n"
                    )
                } else {
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {slice_len}\r\nAccept-Ranges: bytes\r\nConnection: close\r\n\r\n"
                    )
                };
                let _ = socket.write_all(headers.as_bytes()).await;

                if route.truncate_once.swap(false, Ordering::SeqCst) {
                    if let Some(cut) = route.truncate_after {
                        let first_part = cut.min(slice.len());
                        let _ = socket.write_all(&slice[..first_part]).await;
                        let _ = socket.shutdown().await;
                        return;
                    }
                }

                let _ = socket.write_all(&slice).await;
            });
        }
    });

    (format!("http://127.0.0.1:{}", addr.port()), handle)
}

fn make_route(body: Vec<u8>) -> MockRouteBehavior {
    MockRouteBehavior {
        body,
        fail_first_n: Arc::new(AtomicUsize::new(0)),
        always_500: Arc::new(AtomicBool::new(false)),
        truncate_after: None,
        truncate_once: Arc::new(AtomicBool::new(false)),
        corrupt_once: Arc::new(AtomicBool::new(false)),
        requests_log: Arc::new(Mutex::new(Vec::new())),
    }
}

fn deterministic_bytes(seed: u8, len: usize) -> Vec<u8> {
    (0..len)
        .map(|i| seed.wrapping_add((i % 251) as u8))
        .collect()
}

fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

#[tokio::test]
async fn manifest_verify_rejects_tamper_path_traversal_and_min_client_version() {
    let vector_raw = include_str!("../../tools/manifest/test-vector.json");
    let parsed: serde_json::Value = serde_json::from_str(vector_raw).unwrap();
    let manifest: GameManifestV2 = serde_json::from_value(parsed["manifest"].clone()).unwrap();
    assert!(parse_and_verify_manifest(&serde_json::to_string(&manifest).unwrap(), MANIFEST_PUBLIC_KEY).is_ok());

    // Tampered mirror URL rejected
    let mut bad_mirror = manifest.clone();
    bad_mirror.files[0].mirrors[0].url = "https://evil.example/a.pak".to_owned();
    assert!(parse_and_verify_manifest(&serde_json::to_string(&bad_mirror).unwrap(), MANIFEST_PUBLIC_KEY).is_err());

    // Path traversal rejected
    let mut bad_path = manifest.clone();
    bad_path.files[0].path = "../escape.pak".to_owned();
    assert!(parse_and_verify_manifest(&serde_json::to_string(&bad_path).unwrap(), MANIFEST_PUBLIC_KEY).is_err());

    // Client below minClientVersion rejected BEFORE transferring any byte
    let mut future_manifest = manifest.clone();
    let kp = TestKeypair::generate();
    future_manifest.min_client_version = "9.0.0".to_owned();
    kp.sign_manifest(&mut future_manifest);
    let tmp = tempfile::tempdir().unwrap();
    let cfg = DownloaderConfig {
        current_client_version: "1.0.0".to_owned(),
        api_base: None,
        ..DownloaderConfig::default()
    };
    let out = download_game_data(
        &Client::new(),
        &future_manifest,
        &kp.pub_raw,
        tmp.path(),
        DownloadMode::Full,
        &cfg,
        None,
        |_| {},
    )
    .await
    .unwrap();
    assert_eq!(out.status, "update_required");
    assert_eq!(out.bytes_transferred, 0);
}

#[tokio::test]
async fn resumes_exact_mid_chunk_after_connection_drop_and_verifies_sha256() {
    let payload = deterministic_bytes(7, 20 * 1024); // 20 KB, chunk_size = 8 KB (3 chunks)
    let mut route = make_route(payload.clone());
    route.truncate_after = Some(3000);
    route.truncate_once.store(true, Ordering::SeqCst);
    let log = Arc::clone(&route.requests_log);

    let mut routes = BTreeMap::new();
    routes.insert("/data/core.bin".to_owned(), route);
    let (base, srv) = spawn_mock_http_server(routes).await;

    let kp = TestKeypair::generate();
    let mut manifest = GameManifestV2 {
        schema_version: 2,
        game_id: "dukkan-game-data".to_owned(),
        data_version: "2026.12.1".to_owned(),
        total_bytes: payload.len() as u64,
        min_client_version: "1.0.0".to_owned(),
        files: vec![ManifestFile {
            path: "bin/core.bin".to_owned(),
            size: payload.len() as u64,
            sha256: sha256_hex(&payload),
            critical: true,
            mirrors: vec![ManifestMirror {
                url: format!("{base}/data/core.bin"),
                priority: 1,
            }],
        }],
        roots_hash: String::new(),
        signature: String::new(),
    };
    kp.sign_manifest(&mut manifest);

    let dest = tempfile::tempdir().unwrap();
    let cfg = DownloaderConfig {
        chunk_size: 8192,
        max_concurrency: 1,
        backoff_base: Duration::from_millis(5),
        retries_per_host: 3,
        api_base: None,
        fs_checker: Arc::new(MockFs("NTFS")),
        space_provider: Arc::new(MockSpace(Arc::new(AtomicU64::new(50_000_000)))),
        ..DownloaderConfig::default()
    };

    let out = download_game_data(
        &Client::new(),
        &manifest,
        &kp.pub_raw,
        dest.path(),
        DownloadMode::Full,
        &cfg,
        None,
        |_| {},
    )
    .await
    .unwrap();
    srv.abort();

    assert_eq!(out.status, "completed");
    assert!(out.retry_count >= 1);
    let actual_bytes = fs::read(dest.path().join("bin/core.bin")).unwrap();
    assert_eq!(actual_bytes, payload);

    // Assert server received mid-chunk resume request starting at byte 3000
    let reqs = log.lock().await;
    assert!(
        reqs.iter().any(|r| r.contains("bytes=3000-8191")),
        "Expected mid-chunk Range resume bytes=3000-8191, got: {:?}",
        *reqs
    );
}

#[tokio::test]
async fn trips_circuit_breaker_on_dead_primary_and_fails_over_to_mirror() {
    let payload = deterministic_bytes(33, 12 * 1024);
    let primary = make_route(payload.clone());
    primary.always_500.store(true, Ordering::SeqCst);
    let primary_log = Arc::clone(&primary.requests_log);

    let fallback = make_route(payload.clone());

    let mut p_routes = BTreeMap::new();
    p_routes.insert("/data/main.pak".to_owned(), primary);
    let (p_base, p_srv) = spawn_mock_http_server(p_routes).await;

    let mut f_routes = BTreeMap::new();
    f_routes.insert("/data/main.pak".to_owned(), fallback);
    let (f_base, f_srv) = spawn_mock_http_server(f_routes).await;

    let kp = TestKeypair::generate();
    let mut manifest = GameManifestV2 {
        schema_version: 2,
        game_id: "dukkan-game-data".to_owned(),
        data_version: "2026.12.1".to_owned(),
        total_bytes: payload.len() as u64,
        min_client_version: "1.0.0".to_owned(),
        files: vec![ManifestFile {
            path: "assets/main.pak".to_owned(),
            size: payload.len() as u64,
            sha256: sha256_hex(&payload),
            critical: true,
            mirrors: vec![
                ManifestMirror {
                    url: format!("{p_base}/data/main.pak"),
                    priority: 1,
                },
                ManifestMirror {
                    url: format!("{f_base}/data/main.pak"),
                    priority: 2,
                },
            ],
        }],
        roots_hash: String::new(),
        signature: String::new(),
    };
    kp.sign_manifest(&mut manifest);

    let dest = tempfile::tempdir().unwrap();
    let cfg = DownloaderConfig {
        chunk_size: 4096,
        max_concurrency: 1,
        breaker_threshold: 3,
        breaker_cooldown: Duration::from_secs(600),
        backoff_base: Duration::from_millis(5),
        retries_per_host: 3,
        api_base: None,
        fs_checker: Arc::new(MockFs("NTFS")),
        space_provider: Arc::new(MockSpace(Arc::new(AtomicU64::new(50_000_000)))),
        ..DownloaderConfig::default()
    };

    let out = download_game_data(
        &Client::new(),
        &manifest,
        &kp.pub_raw,
        dest.path(),
        DownloadMode::Full,
        &cfg,
        None,
        |_| {},
    )
    .await
    .unwrap();
    p_srv.abort();
    f_srv.abort();

    assert_eq!(out.status, "completed");
    assert_eq!(out.degradation_step, 2);
    assert!(out.mirror_switches >= 1);
    assert_eq!(fs::read(dest.path().join("assets/main.pak")).unwrap(), payload);

    // Confirm primary wasn't hammered after circuit breaker tripped on chunk 0:
    // 1 HEAD probe + 3 GET attempts = 4 total requests across all 3 chunks
    let p_reqs = primary_log.lock().await;
    assert!(p_reqs.len() <= 5, "Circuit breaker should stop hitting cooled primary: {:?}", *p_reqs);
}

#[tokio::test]
async fn quarantines_corrupted_download_and_refetches_clean_copy_from_alternate_mirror() {
    let payload = deterministic_bytes(55, 10 * 1024);
    let primary = make_route(payload.clone());
    primary.corrupt_once.store(true, Ordering::SeqCst);
    let fallback = make_route(payload.clone());

    let mut p_routes = BTreeMap::new();
    p_routes.insert("/data/pak".to_owned(), primary);
    let (p_base, p_srv) = spawn_mock_http_server(p_routes).await;

    let mut f_routes = BTreeMap::new();
    f_routes.insert("/data/pak".to_owned(), fallback);
    let (f_base, f_srv) = spawn_mock_http_server(f_routes).await;

    let kp = TestKeypair::generate();
    let mut manifest = GameManifestV2 {
        schema_version: 2,
        game_id: "dukkan-game-data".to_owned(),
        data_version: "2026.12.1".to_owned(),
        total_bytes: payload.len() as u64,
        min_client_version: "1.0.0".to_owned(),
        files: vec![ManifestFile {
            path: "data/pack.pak".to_owned(),
            size: payload.len() as u64,
            sha256: sha256_hex(&payload),
            critical: true,
            mirrors: vec![
                ManifestMirror {
                    url: format!("{p_base}/data/pak"),
                    priority: 1,
                },
                ManifestMirror {
                    url: format!("{f_base}/data/pak"),
                    priority: 2,
                },
            ],
        }],
        roots_hash: String::new(),
        signature: String::new(),
    };
    kp.sign_manifest(&mut manifest);

    let dest = tempfile::tempdir().unwrap();
    let cfg = DownloaderConfig {
        chunk_size: 4096,
        backoff_base: Duration::from_millis(5),
        api_base: None,
        fs_checker: Arc::new(MockFs("NTFS")),
        space_provider: Arc::new(MockSpace(Arc::new(AtomicU64::new(50_000_000)))),
        ..DownloaderConfig::default()
    };

    let out = download_game_data(
        &Client::new(),
        &manifest,
        &kp.pub_raw,
        dest.path(),
        DownloadMode::Full,
        &cfg,
        None,
        |_| {},
    )
    .await
    .unwrap();
    p_srv.abort();
    f_srv.abort();

    assert_eq!(out.status, "completed");
    assert_eq!(out.verify_result, "repaired");
    assert!(!out.quarantined_files.is_empty());
    for q in &out.quarantined_files {
        assert!(Path::new(q).exists(), "Quarantined file must be preserved on disk: {q}");
    }
    assert_eq!(fs::read(dest.path().join("data/pack.pak")).unwrap(), payload);
}

#[tokio::test]
async fn pauses_preserving_part_on_disk_full_and_resumes_when_space_frees() {
    let payload = deterministic_bytes(99, 16 * 1024);
    let mut routes = BTreeMap::new();
    routes.insert("/data/f.bin".to_owned(), make_route(payload.clone()));
    let (base, srv) = spawn_mock_http_server(routes).await;

    let kp = TestKeypair::generate();
    let mut manifest = GameManifestV2 {
        schema_version: 2,
        game_id: "dukkan-game-data".to_owned(),
        data_version: "2026.12.1".to_owned(),
        total_bytes: payload.len() as u64,
        min_client_version: "1.0.0".to_owned(),
        files: vec![ManifestFile {
            path: "f.bin".to_owned(),
            size: payload.len() as u64,
            sha256: sha256_hex(&payload),
            critical: true,
            mirrors: vec![ManifestMirror {
                url: format!("{base}/data/f.bin"),
                priority: 1,
            }],
        }],
        roots_hash: String::new(),
        signature: String::new(),
    };
    kp.sign_manifest(&mut manifest);

    let dest = tempfile::tempdir().unwrap();
    // Initial preflight disk-space gating check: < totalBytes + 10% (18023 bytes)
    let free_bytes = Arc::new(AtomicU64::new(10_000));
    let cfg = DownloaderConfig {
        chunk_size: 4096,
        max_concurrency: 1,
        backoff_base: Duration::from_millis(5),
        api_base: None,
        fs_checker: Arc::new(MockFs("NTFS")),
        space_provider: Arc::new(MockSpace(Arc::clone(&free_bytes))),
        ..DownloaderConfig::default()
    };

    let gate_err = download_game_data(
        &Client::new(),
        &manifest,
        &kp.pub_raw,
        dest.path(),
        DownloadMode::Full,
        &cfg,
        None,
        |_| {},
    )
    .await
    .unwrap();
    assert_eq!(gate_err.status, "paused_disk_full");
    assert!(gate_err.message_en.contains("Free up"));
    assert!(gate_err.message_ar.contains("حرّر"));

    // Mid-download disk full after chunk 0! Pass initial gate (20_000 > 18023), then drop free space in progress callback
    free_bytes.store(20_000, Ordering::SeqCst);
    let free_clone = Arc::clone(&free_bytes);
    let paused = download_game_data(
        &Client::new(),
        &manifest,
        &kp.pub_raw,
        dest.path(),
        DownloadMode::Full,
        &cfg,
        None,
        move |evt| {
            if evt.bytes_done >= 4096 {
                free_clone.store(100, Ordering::SeqCst);
            }
        },
    )
    .await
    .unwrap();
    assert_eq!(paused.status, "paused_disk_full");
    assert!(dest.path().join("f.bin.part").exists(), ".part file must remain intact on pause");
    assert!(dest.path().join("download-state.json").exists(), "journal must remain intact on pause");

    // Free space restored -> resumes from saved .part + journal cleanly
    free_bytes.store(50_000_000, Ordering::SeqCst);
    let resumed = download_game_data(
        &Client::new(),
        &manifest,
        &kp.pub_raw,
        dest.path(),
        DownloadMode::Full,
        &cfg,
        None,
        |_| {},
    )
    .await
    .unwrap();
    srv.abort();
    assert_eq!(resumed.status, "completed");
    assert_eq!(fs::read(dest.path().join("f.bin")).unwrap(), payload);
}

#[tokio::test]
async fn rejects_fat32_filesystem_with_bilingual_message() {
    let payload = deterministic_bytes(1, 2048);
    let kp = TestKeypair::generate();
    let mut manifest = GameManifestV2 {
        schema_version: 2,
        game_id: "dukkan-game-data".to_owned(),
        data_version: "2026.12.1".to_owned(),
        total_bytes: payload.len() as u64,
        min_client_version: "1.0.0".to_owned(),
        files: vec![ManifestFile {
            path: "a.bin".to_owned(),
            size: payload.len() as u64,
            sha256: sha256_hex(&payload),
            critical: true,
            mirrors: vec![ManifestMirror {
                url: "https://127.0.0.1:9/a.bin".to_owned(),
                priority: 1,
            }],
        }],
        roots_hash: String::new(),
        signature: String::new(),
    };
    kp.sign_manifest(&mut manifest);
    let dest = tempfile::tempdir().unwrap();
    let cfg = DownloaderConfig {
        api_base: None,
        fs_checker: Arc::new(MockFs("FAT32")),
        space_provider: Arc::new(MockSpace(Arc::new(AtomicU64::new(50_000_000)))),
        ..DownloaderConfig::default()
    };

    let out = download_game_data(
        &Client::new(),
        &manifest,
        &kp.pub_raw,
        dest.path(),
        DownloadMode::Full,
        &cfg,
        None,
        |_| {},
    )
    .await
    .unwrap();
    assert_eq!(out.status, "rejected_fat32");
    assert!(out.message_en.contains("4 GB"));
    assert!(out.message_ar.contains("FAT32"));
}

#[tokio::test]
async fn selective_critical_download_defers_optional_and_verify_fetches_only_deferred() {
    let critical_bytes = deterministic_bytes(11, 4096);
    let optional_bytes = deterministic_bytes(22, 4096);
    let crit_route = make_route(critical_bytes.clone());
    let opt_route = make_route(optional_bytes.clone());
    let crit_log = Arc::clone(&crit_route.requests_log);
    let opt_log = Arc::clone(&opt_route.requests_log);

    let mut routes = BTreeMap::new();
    routes.insert("/crit.bin".to_owned(), crit_route);
    routes.insert("/opt.pak".to_owned(), opt_route);
    let (base, srv) = spawn_mock_http_server(routes).await;

    let kp = TestKeypair::generate();
    let mut manifest = GameManifestV2 {
        schema_version: 2,
        game_id: "dukkan-game-data".to_owned(),
        data_version: "2026.12.1".to_owned(),
        total_bytes: (critical_bytes.len() + optional_bytes.len()) as u64,
        min_client_version: "1.0.0".to_owned(),
        files: vec![
            ManifestFile {
                path: "bin/crit.bin".to_owned(),
                size: critical_bytes.len() as u64,
                sha256: sha256_hex(&critical_bytes),
                critical: true,
                mirrors: vec![ManifestMirror {
                    url: format!("{base}/crit.bin"),
                    priority: 1,
                }],
            },
            ManifestFile {
                path: "extras/opt.pak".to_owned(),
                size: optional_bytes.len() as u64,
                sha256: sha256_hex(&optional_bytes),
                critical: false,
                mirrors: vec![ManifestMirror {
                    url: format!("{base}/opt.pak"),
                    priority: 1,
                }],
            },
        ],
        roots_hash: String::new(),
        signature: String::new(),
    };
    kp.sign_manifest(&mut manifest);

    let dest = tempfile::tempdir().unwrap();
    let cfg = DownloaderConfig {
        chunk_size: 4096,
        backoff_base: Duration::from_millis(5),
        api_base: None,
        fs_checker: Arc::new(MockFs("NTFS")),
        space_provider: Arc::new(MockSpace(Arc::new(AtomicU64::new(50_000_000)))),
        ..DownloaderConfig::default()
    };

    let sel = download_game_data(
        &Client::new(),
        &manifest,
        &kp.pub_raw,
        dest.path(),
        DownloadMode::CriticalOnly,
        &cfg,
        None,
        |_| {},
    )
    .await
    .unwrap();
    assert_eq!(sel.status, "selective_completed");
    assert_eq!(sel.degradation_step, 3);
    assert_eq!(sel.files_deferred, 1);
    assert!(dest.path().join("bin/crit.bin").exists());
    assert!(!dest.path().join("extras/opt.pak").exists());

    // Clear request logs before repair pass
    crit_log.lock().await.clear();
    opt_log.lock().await.clear();

    let rep = verify_and_repair(&Client::new(), &manifest, &kp.pub_raw, dest.path(), &cfg, true, None, |_| {})
        .await
        .unwrap();
    srv.abort();

    assert!(rep.ok);
    assert_eq!(rep.verified_ok, 1);
    assert_eq!(rep.fetched_deferred, 1);
    assert!(
        crit_log.lock().await.is_empty(),
        "Verify/repair must NOT re-download already valid critical file"
    );
    assert!(
        !opt_log.lock().await.is_empty(),
        "Verify/repair must fetch deferred optional file"
    );
    assert_eq!(fs::read(dest.path().join("extras/opt.pak")).unwrap(), optional_bytes);
}

#[test]
fn offline_bundle_detection_and_verified_import_works_and_exports_checklist() {
    let tmp = tempfile::tempdir().unwrap();
    let exe_dir = tmp.path().join("exe");
    let bundle_dir = exe_dir.join("dukkan-offline-data");
    let target_dir = tmp.path().join("install");
    fs::create_dir_all(bundle_dir.join("bin")).unwrap();

    let data = deterministic_bytes(77, 4096);
    fs::write(bundle_dir.join("bin/game.bin"), &data).unwrap();

    let kp = TestKeypair::generate();
    let mut manifest = GameManifestV2 {
        schema_version: 2,
        game_id: "dukkan-game-data".to_owned(),
        data_version: "2026.12.1".to_owned(),
        total_bytes: data.len() as u64,
        min_client_version: "1.0.0".to_owned(),
        files: vec![ManifestFile {
            path: "bin/game.bin".to_owned(),
            size: data.len() as u64,
            sha256: sha256_hex(&data),
            critical: true,
            mirrors: vec![ManifestMirror {
                url: "https://cdn.dukkangames.com/data/2026.12.1/bin/game.bin".to_owned(),
                priority: 1,
            }],
        }],
        roots_hash: String::new(),
        signature: String::new(),
    };
    kp.sign_manifest(&mut manifest);
    fs::write(
        bundle_dir.join("data-manifest.json"),
        serde_json::to_vec_pretty(&manifest).unwrap(),
    )
    .unwrap();

    let info = detect_offline_bundle(&exe_dir, &kp.pub_raw);
    assert!(info.found);
    assert_eq!(info.file_count, 1);

    let checklist = tmp.path().join("checklist.txt");
    export_file_checklist(&manifest, &checklist).unwrap();
    let checklist_text = fs::read_to_string(&checklist).unwrap();
    assert!(checklist_text.contains("bin/game.bin"));
    assert!(checklist_text.contains(&sha256_hex(&data)));

    let cfg = DownloaderConfig {
        api_base: None,
        fs_checker: Arc::new(MockFs("NTFS")),
        space_provider: Arc::new(MockSpace(Arc::new(AtomicU64::new(50_000_000)))),
        ..DownloaderConfig::default()
    };
    let imported = import_offline_bundle(&bundle_dir, &target_dir, &kp.pub_raw, &cfg).unwrap();
    assert!(imported.ok);
    assert_eq!(imported.verified_ok, 1);
    assert_eq!(fs::read(target_dir.join("bin/game.bin")).unwrap(), data);
}

#[tokio::test]
async fn activation_and_telemetry_mock_server_and_installer_ed25519_verification() {
    // 1. Mock Activation + Telemetry API
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let api_port = listener.local_addr().unwrap().port();
    let telemetry_hits = Arc::new(AtomicUsize::new(0));
    let t_hits = Arc::clone(&telemetry_hits);
    let api_srv = tokio::spawn(async move {
        loop {
            let Ok((mut s, _)) = listener.accept().await else { break };
            let t_hits_inner = Arc::clone(&t_hits);
            tokio::spawn(async move {
                let mut buf = vec![0u8; 8192];
                let n = s.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let (status, body) = if req.starts_with("POST /api/launcher/activate ") {
                    if req.contains("DKN-2345-6789-ABCD") {
                        (
                            "200 OK",
                            r#"{"ok":true,"activatedAt":"2026-12-13T10:00:00Z","retry":false,"receipt":{"version":1,"codePrefix":"DKN-2345","machineHash":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","activatedAt":"2026-12-13T10:00:00Z","signature":"sig"},"release":{"repo":"Lhbsh12/dukkangames-port","minVersion":"0.2.0"}}"#,
                        )
                    } else if req.contains("DKN-9999-8888-7777") {
                        ("409 Conflict", r#"{"ok":false,"error":"bound_to_other_pc"}"#)
                    } else {
                        ("404 Not Found", r#"{"ok":false,"error":"invalid_code"}"#)
                    }
                } else if req.starts_with("POST /api/launcher/telemetry ") {
                    t_hits_inner.fetch_add(1, Ordering::SeqCst);
                    ("202 Accepted", r#"{"ok":true,"id":"lt-1"}"#)
                } else {
                    ("404 Not Found", r#"{"ok":false}"#)
                };
                let resp = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = s.write_all(resp.as_bytes()).await;
            });
        }
    });

    let api_base = format!("http://127.0.0.1:{api_port}");
    let tmp = tempfile::tempdir().unwrap();
    let cache = tmp.path().join("activation.json");
    let client = Client::new();

    let ok_act = activate_code_with_api(
        &client,
        &api_base,
        &cache,
        "DKN-2345-6789-ABCD",
        &"a".repeat(64),
        "1.0.0",
        "Win11 x64",
        "RTX 4070",
    )
    .await;
    assert!(ok_act.ok);
    assert!(cache.exists());

    let conflict = activate_code_with_api(
        &client,
        &api_base,
        &cache,
        "DKN-9999-8888-7777",
        &"b".repeat(64),
        "1.0.0",
        "Win11 x64",
        "RTX 4070",
    )
    .await;
    assert!(!conflict.ok);
    assert_eq!(conflict.status, "bound_to_other_pc");
    assert!(conflict.whatsapp_url.unwrap().contains("DKN-9999"));

    let t_ok = send_telemetry(
        &client,
        &api_base,
        &TelemetryReport {
            game_id: "dukkan-game-data".to_owned(),
            app_version: "1.0.0".to_owned(),
            data_version: Some("2026.12.1".to_owned()),
            host_used: "https://cdn.dukkangames.com/data".to_owned(),
            bytes_downloaded: 4096,
            mirror_switches: 0,
            retry_count: 1,
            verify_result: "ok".to_owned(),
            degradation_step: 1,
            os_summary: Some("Win11 x64".to_owned()),
        },
    )
    .await;
    assert!(t_ok);
    assert_eq!(telemetry_hits.load(Ordering::SeqCst), 1);
    api_srv.abort();

    // 2. Signed DukkanGames Port release installer verification
    assert_eq!(PORT_RELEASE_PUBLIC_KEY.len(), 32);
    let zip_file = tmp.path().join("pkg.zip");
    {
        let f = File::create(&zip_file).unwrap();
        let mut w = zip::ZipWriter::new(f);
        w.start_file("DukkanGamesPort.exe", SimpleFileOptions::default()).unwrap();
        w.write_all(b"MZ-MOCK-PORT").unwrap();
        w.finish().unwrap();
    }
    let zip_bytes = fs::read(&zip_file).unwrap();
    let expected_zip_sha = sha256_hex(&zip_bytes);
    let sums = format!(
        "# DukkanGames Port Lhbsh12/dukkangames-port v0.2.0-dukkangames.1\n{expected_zip_sha}  dukkangames-port-win64.zip\n"
    )
    .into_bytes();
    let kp = TestKeypair::generate();
    let sig = kp.sign_bytes_hex(&sums);

    let gh_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let gh_port = gh_listener.local_addr().unwrap().port();
    let sums_c = sums.clone();
    let sig_c = sig.clone();
    let zip_c = zip_bytes.clone();
    let release_json = format!(
        r#"{{"tag_name":"v0.2.0-dukkangames.1","assets":[{{"name":"dukkangames-port-win64.zip","browser_download_url":"http://127.0.0.1:{gh_port}/dl/dukkangames-port-win64.zip","size":{}}},{{"name":"SHA256SUMS.txt","browser_download_url":"http://127.0.0.1:{gh_port}/dl/SHA256SUMS.txt","size":{}}},{{"name":"SHA256SUMS.txt.sig","browser_download_url":"http://127.0.0.1:{gh_port}/dl/SHA256SUMS.txt.sig","size":{}}}]}}"#,
        zip_c.len(),
        sums_c.len(),
        sig_c.len()
    );
    let gh_srv = tokio::spawn(async move {
        loop {
            let Ok((mut s, _)) = gh_listener.accept().await else { break };
            let rj = release_json.clone();
            let sb = sums_c.clone();
            let sgb = sig_c.clone();
            let zb = zip_c.clone();
            tokio::spawn(async move {
                let mut buf = vec![0u8; 4096];
                let n = s.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let path = req.lines().next().and_then(|l| l.split_whitespace().nth(1)).unwrap_or("");
                let (ct, body): (&str, Vec<u8>) = match path {
                    "/repos/Lhbsh12/dukkangames-port/releases/latest" => ("application/json", rj.into_bytes()),
                    "/dl/SHA256SUMS.txt" => ("text/plain", sb),
                    "/dl/SHA256SUMS.txt.sig" => ("text/plain", sgb),
                    "/dl/dukkangames-port-win64.zip" => ("application/zip", zb),
                    _ => {
                        let _ = s.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n").await;
                        return;
                    }
                };
                let hdr = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: {ct}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = s.write_all(hdr.as_bytes()).await;
                let _ = s.write_all(&body).await;
            });
        }
    });

    // Seed a corrupt same-size .part file to prove quarantine + automatic fresh retry works!
    let port_dir = tmp.path().join("PortInstall");
    fs::create_dir_all(&port_dir).unwrap();
    let stale_part = port_dir.join(format!(".tmp-dukkangames-port-{}.zip.part", &expected_zip_sha[..16]));
    fs::write(&stale_part, vec![0xFFu8; zip_bytes.len()]).unwrap();

    let cfg_path = port_dir.join("config.json");
    let installed = install_verified_port(
        &client,
        &format!("http://127.0.0.1:{gh_port}"),
        "Lhbsh12/dukkangames-port",
        &port_dir,
        &cfg_path,
        "ar",
        Some(r"D:\Games\Dukkan"),
        &kp.pub_raw,
        false,
        |_| {},
    )
    .await
    .unwrap();
    assert_eq!(installed.version, "v0.2.0-dukkangames.1");
    assert!(port_dir.join("DukkanGamesPort.exe").exists());
    assert!(port_dir.join(".quarantine").is_dir(), "Stale corrupt .part should be quarantined");
    let cfg_json: serde_json::Value = serde_json::from_str(&fs::read_to_string(&cfg_path).unwrap()).unwrap();
    assert_eq!(cfg_json["language"], "ar");
    assert_eq!(cfg_json["gamePath"], r"D:\Games\Dukkan");

    // Wrong public key rejects BEFORE extracting into a fresh folder
    let bad_dir = tmp.path().join("ShouldNotExtract");
    let wrong_kp = TestKeypair::generate();
    let rej = install_verified_port(
        &client,
        &format!("http://127.0.0.1:{gh_port}"),
        "Lhbsh12/dukkangames-port",
        &bad_dir,
        &bad_dir.join("config.json"),
        "en",
        None,
        &wrong_kp.pub_raw,
        false,
        |_| {},
    )
    .await;
    assert!(rej.is_err());
    assert!(!bad_dir.join("DukkanGamesPort.exe").exists());
    gh_srv.abort();
}

#[tokio::test]
async fn http_200_non_range_mirror_fallback_downloads_byte_exact_across_multiple_chunks() {
    // Server ignores Range headers and always responds HTTP 200 OK with full file body.
    let payload = deterministic_bytes(42, 20 * 1024); // 20 KB across 3 chunks (8 KB each)
    let payload_c = payload.clone();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let srv = tokio::spawn(async move {
        loop {
            let Ok((mut s, _)) = listener.accept().await else { break };
            let body = payload_c.clone();
            tokio::spawn(async move {
                let mut buf = vec![0u8; 4096];
                let n = s.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                if req.starts_with("HEAD ") {
                    let hdr = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = s.write_all(hdr.as_bytes()).await;
                    return;
                }
                let hdr = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = s.write_all(hdr.as_bytes()).await;
                let _ = s.write_all(&body).await;
            });
        }
    });

    let kp = TestKeypair::generate();
    let mut manifest = GameManifestV2 {
        schema_version: 2,
        game_id: "dukkan-game-data".to_owned(),
        data_version: "2026.12.1".to_owned(),
        total_bytes: payload.len() as u64,
        min_client_version: "1.0.0".to_owned(),
        files: vec![ManifestFile {
            path: "bin/no-range.bin".to_owned(),
            size: payload.len() as u64,
            sha256: sha256_hex(&payload),
            critical: true,
            mirrors: vec![ManifestMirror {
                url: format!("http://127.0.0.1:{port}/no-range.bin"),
                priority: 1,
            }],
        }],
        roots_hash: String::new(),
        signature: String::new(),
    };
    kp.sign_manifest(&mut manifest);

    let dest = tempfile::tempdir().unwrap();
    let cfg = DownloaderConfig {
        chunk_size: 8192,
        max_concurrency: 2,
        backoff_base: Duration::from_millis(5),
        api_base: None,
        fs_checker: Arc::new(MockFs("NTFS")),
        space_provider: Arc::new(MockSpace(Arc::new(AtomicU64::new(50_000_000)))),
        ..DownloaderConfig::default()
    };

    let out = download_game_data(
        &Client::new(),
        &manifest,
        &kp.pub_raw,
        dest.path(),
        DownloadMode::Full,
        &cfg,
        None,
        |_| {},
    )
    .await
    .unwrap();
    srv.abort();

    assert_eq!(out.status, "completed");
    assert_eq!(fs::read(dest.path().join("bin/no-range.bin")).unwrap(), payload);
}

#[tokio::test]
async fn read_only_verify_never_mutates_files_reports_missing_and_emits_progress() {
    let payload = deterministic_bytes(99, 4096);
    let kp = TestKeypair::generate();
    let mut manifest = GameManifestV2 {
        schema_version: 2,
        game_id: "dukkan-game-data".to_owned(),
        data_version: "2026.12.1".to_owned(),
        total_bytes: payload.len() as u64,
        min_client_version: "1.0.0".to_owned(),
        files: vec![ManifestFile {
            path: "bin/expected.bin".to_owned(),
            size: payload.len() as u64,
            sha256: sha256_hex(&payload),
            critical: true,
            mirrors: vec![ManifestMirror {
                url: "https://cdn.dukkangames.com/data/2026.12.1/bin/expected.bin".to_owned(),
                priority: 1,
            }],
        }],
        roots_hash: String::new(),
        signature: String::new(),
    };
    kp.sign_manifest(&mut manifest);

    let dest = tempfile::tempdir().unwrap();
    fs::create_dir_all(dest.path().join("bin")).unwrap();
    let existing = dest.path().join("bin/expected.bin");
    fs::write(&existing, b"USER-OWN-UNRELATED-FILE").unwrap();

    let cfg = DownloaderConfig {
        api_base: None,
        fs_checker: Arc::new(MockFs("NTFS")),
        space_provider: Arc::new(MockSpace(Arc::new(AtomicU64::new(50_000_000)))),
        ..DownloaderConfig::default()
    };

    let mut stages = Vec::new();
    let rep = verify_and_repair(
        &Client::new(),
        &manifest,
        &kp.pub_raw,
        dest.path(),
        &cfg,
        false,
        None,
        |evt| stages.push(evt.stage),
    )
    .await
    .unwrap();

    assert!(!rep.ok, "Mismatched folder must NOT report ok=true");
    assert!(!rep.cancelled);
    assert_eq!(rep.missing_unrepaired, 1);
    assert!(rep.quarantined_files.is_empty(), "Read-only verify must NOT quarantine user files");
    assert!(
        !dest.path().join("download-state.json").exists(),
        "Read-only verify must NOT write download-state.json into user folder"
    );
    assert!(
        !dest.path().join(".quarantine").exists(),
        "Read-only verify must NOT create .quarantine in user folder"
    );
    assert_eq!(
        fs::read(&existing).unwrap(),
        b"USER-OWN-UNRELATED-FILE",
        "User file must remain untouched on read-only verify"
    );
    assert!(stages.iter().any(|s| s == "verifying"));

    // Read-only verify on a nonexistent folder must not even create the directory
    let missing_dir = dest.path().join("does-not-exist-yet");
    let rep_missing = verify_and_repair(
        &Client::new(),
        &manifest,
        &kp.pub_raw,
        &missing_dir,
        &cfg,
        false,
        None,
        |_| {},
    )
    .await
    .unwrap();
    assert!(!rep_missing.ok);
    assert!(!missing_dir.exists(), "Read-only verify must not create nonexistent target_dir");
}

#[tokio::test]
async fn manifest_fetch_rejects_non_https_remote_urls_and_offline_import_respects_cancel() {
    let err = fetch_verified_manifest_with_timeout(
        &Client::new(),
        "http://cdn.dukkangames.com/data/data-manifest.json",
        MANIFEST_PUBLIC_KEY,
        Duration::from_secs(2),
    )
    .await;
    assert!(err.is_err());
    assert!(err.unwrap_err().to_string().contains("HTTPS"));

    // Verify offline import cancellation + progress emission
    let tmp = tempfile::tempdir().unwrap();
    let bundle_dir = tmp.path().join("bundle");
    let target_dir = tmp.path().join("target");
    fs::create_dir_all(bundle_dir.join("bin")).unwrap();
    let data = deterministic_bytes(55, 2048);
    fs::write(bundle_dir.join("bin/a.bin"), &data).unwrap();

    let kp = TestKeypair::generate();
    let mut manifest = GameManifestV2 {
        schema_version: 2,
        game_id: "dukkan-game-data".to_owned(),
        data_version: "2026.12.1".to_owned(),
        total_bytes: data.len() as u64,
        min_client_version: "1.0.0".to_owned(),
        files: vec![ManifestFile {
            path: "bin/a.bin".to_owned(),
            size: data.len() as u64,
            sha256: sha256_hex(&data),
            critical: true,
            mirrors: vec![ManifestMirror {
                url: "https://cdn.dukkangames.com/data/2026.12.1/bin/a.bin".to_owned(),
                priority: 1,
            }],
        }],
        roots_hash: String::new(),
        signature: String::new(),
    };
    kp.sign_manifest(&mut manifest);
    fs::write(
        bundle_dir.join("data-manifest.json"),
        serde_json::to_vec_pretty(&manifest).unwrap(),
    )
    .unwrap();

    let cfg = DownloaderConfig {
        api_base: None,
        fs_checker: Arc::new(MockFs("NTFS")),
        space_provider: Arc::new(MockSpace(Arc::new(AtomicU64::new(50_000_000)))),
        ..DownloaderConfig::default()
    };

    let cancel = AtomicBool::new(true);
    let cancelled = import_offline_bundle_with_progress(
        &bundle_dir,
        &target_dir,
        &kp.pub_raw,
        &cfg,
        Some(&cancel),
        |_| {},
    )
    .unwrap();
    assert!(!cancelled.ok);
    assert!(cancelled.cancelled, "Cancelled offline import must set cancelled=true");
    assert_eq!(cancelled.verified_ok, 0);
    assert_eq!(
        cancelled.missing_unrepaired, 0,
        "Cancelled offline import must NOT report remaining files as missing/damaged"
    );
    assert!(cancelled.message_en.to_ascii_lowercase().contains("paused"));
    assert!(cancelled.message_ar.contains("مؤقتاً"));

    let mut import_stages = Vec::new();
    let ok_cancel = AtomicBool::new(false);
    let imported = import_offline_bundle_with_progress(
        &bundle_dir,
        &target_dir,
        &kp.pub_raw,
        &cfg,
        Some(&ok_cancel),
        |evt| import_stages.push(evt.stage),
    )
    .unwrap();
    assert!(imported.ok);
    assert!(!imported.cancelled);
    assert!(import_stages.iter().any(|s| s == "importing"));
}

#[tokio::test]
async fn verify_and_repair_cancellation_reports_paused_cleanly_without_claiming_damage() {
    let payload_a = deterministic_bytes(11, 2048);
    let payload_b = deterministic_bytes(22, 2048);
    let kp = TestKeypair::generate();
    let mut manifest = GameManifestV2 {
        schema_version: 2,
        game_id: "dukkan-game-data".to_owned(),
        data_version: "2026.12.1".to_owned(),
        total_bytes: (payload_a.len() + payload_b.len()) as u64,
        min_client_version: "1.0.0".to_owned(),
        files: vec![
            ManifestFile {
                path: "bin/a.bin".to_owned(),
                size: payload_a.len() as u64,
                sha256: sha256_hex(&payload_a),
                critical: true,
                mirrors: vec![ManifestMirror {
                    url: "https://cdn.dukkangames.com/data/2026.12.1/bin/a.bin".to_owned(),
                    priority: 1,
                }],
            },
            ManifestFile {
                path: "bin/b.bin".to_owned(),
                size: payload_b.len() as u64,
                sha256: sha256_hex(&payload_b),
                critical: true,
                mirrors: vec![ManifestMirror {
                    url: "https://cdn.dukkangames.com/data/2026.12.1/bin/b.bin".to_owned(),
                    priority: 1,
                }],
            },
        ],
        roots_hash: String::new(),
        signature: String::new(),
    };
    kp.sign_manifest(&mut manifest);

    let dest = tempfile::tempdir().unwrap();
    fs::create_dir_all(dest.path().join("bin")).unwrap();
    fs::write(dest.path().join("bin/a.bin"), &payload_a).unwrap();

    let cfg = DownloaderConfig {
        api_base: None,
        fs_checker: Arc::new(MockFs("NTFS")),
        space_provider: Arc::new(MockSpace(Arc::new(AtomicU64::new(50_000_000)))),
        ..DownloaderConfig::default()
    };

    // 1. Cancel immediately when file 0 starts verifying -> aborts before hashing file 0
    let cancel_mid = Arc::new(AtomicBool::new(false));
    let cancel_mid_cb = Arc::clone(&cancel_mid);
    let mid_rep = verify_and_repair(
        &Client::new(),
        &manifest,
        &kp.pub_raw,
        dest.path(),
        &cfg,
        false,
        Some(&cancel_mid),
        move |_evt| {
            cancel_mid_cb.store(true, Ordering::SeqCst);
        },
    )
    .await
    .unwrap();
    assert!(!mid_rep.ok);
    assert!(mid_rep.cancelled);
    assert_eq!(mid_rep.verified_ok, 0);
    assert_eq!(mid_rep.missing_unrepaired, 0);
    assert!(!dest.path().join("download-state.json").exists());

    // 2. Cancel when file 1 starts verifying -> file 0 verified, file 1 skipped cleanly
    let cancel_ro = Arc::new(AtomicBool::new(false));
    let cancel_ro_cb = Arc::clone(&cancel_ro);
    let mut ro_stages = Vec::new();
    let ro_rep = verify_and_repair(
        &Client::new(),
        &manifest,
        &kp.pub_raw,
        dest.path(),
        &cfg,
        false,
        Some(&cancel_ro),
        move |evt| {
            ro_stages.push(evt.stage);
            if evt.files_done >= 1 {
                cancel_ro_cb.store(true, Ordering::SeqCst);
            }
        },
    )
    .await
    .unwrap();

    assert!(!ro_rep.ok);
    assert!(ro_rep.cancelled);
    assert_eq!(ro_rep.verified_ok, 1);
    assert_eq!(ro_rep.missing_unrepaired, 0);
    assert!(ro_rep.message_en.to_ascii_lowercase().contains("paused"));
    assert!(!ro_rep.message_en.to_ascii_lowercase().contains("damaged"));
    assert!(ro_rep.message_ar.contains("مؤقتاً"));
    assert!(!dest.path().join("download-state.json").exists());

    // Cancel immediately in repair mode (refetch_missing=true)
    let cancel_rw = AtomicBool::new(true);
    let rw_rep = verify_and_repair(
        &Client::new(),
        &manifest,
        &kp.pub_raw,
        dest.path(),
        &cfg,
        true,
        Some(&cancel_rw),
        |_| {},
    )
    .await
    .unwrap();
    assert!(!rw_rep.ok);
    assert!(rw_rep.cancelled);
    assert_eq!(rw_rep.missing_unrepaired, 0);
    assert!(rw_rep.message_en.to_ascii_lowercase().contains("paused"));
    assert!(rw_rep.message_ar.contains("مؤقتاً"));
}

#[tokio::test]
async fn evaluate_existing_folder_handles_errors_cancel_readonly_and_offline_fallback() {
    let payload_a = deterministic_bytes(31, 1024);
    let payload_b = deterministic_bytes(41, 1024);
    let kp = TestKeypair::generate();
    let mut manifest = GameManifestV2 {
        schema_version: 2,
        game_id: "dukkan-game-data".to_owned(),
        data_version: "2026.12.1".to_owned(),
        total_bytes: (payload_a.len() + payload_b.len()) as u64,
        min_client_version: "1.0.0".to_owned(),
        files: vec![
            ManifestFile {
                path: "bin/a.bin".to_owned(),
                size: payload_a.len() as u64,
                sha256: sha256_hex(&payload_a),
                critical: true,
                mirrors: vec![ManifestMirror {
                    url: "https://cdn.dukkangames.com/data/2026.12.1/bin/a.bin".to_owned(),
                    priority: 1,
                }],
            },
            ManifestFile {
                path: "bin/b.bin".to_owned(),
                size: payload_b.len() as u64,
                sha256: sha256_hex(&payload_b),
                critical: true,
                mirrors: vec![ManifestMirror {
                    url: "https://cdn.dukkangames.com/data/2026.12.1/bin/b.bin".to_owned(),
                    priority: 1,
                }],
            },
        ],
        roots_hash: String::new(),
        signature: String::new(),
    };
    kp.sign_manifest(&mut manifest);
    let manifest_bytes = serde_json::to_vec(&manifest).unwrap();

    let mut routes = BTreeMap::new();
    routes.insert("/data-manifest.json".to_owned(), make_route(manifest_bytes));
    let (base, srv) = spawn_mock_http_server(routes).await;
    let manifest_url = format!("{base}/data-manifest.json");

    let tmp = tempfile::tempdir().unwrap();
    let cfg_path = tmp.path().join("Port").join("config.json");
    let cfg = DownloaderConfig {
        api_base: None,
        fs_checker: Arc::new(MockFs("NTFS")),
        space_provider: Arc::new(MockSpace(Arc::new(AtomicU64::new(50_000_000)))),
        ..DownloaderConfig::default()
    };

    // 1. Partial folder -> ok=false, zero stray files written, config.json NOT written
    let partial_dir = tmp.path().join("PartialGame");
    fs::create_dir_all(partial_dir.join("bin")).unwrap();
    fs::write(partial_dir.join("bin/a.bin"), &payload_a).unwrap();
    let partial_res = evaluate_existing_folder(
        &Client::new(),
        &partial_dir.to_string_lossy(),
        Some(&manifest_url),
        &kp.pub_raw,
        &cfg_path,
        &MockFs("NTFS"),
        &cfg,
        None,
        |_| {},
    )
    .await;
    assert!(!partial_res.ok);
    assert!(!partial_res.cancelled);
    assert_eq!(partial_res.verified.as_ref().unwrap().verified_ok, 1);
    assert_eq!(partial_res.verified.as_ref().unwrap().missing_unrepaired, 1);
    assert!(!partial_dir.join("download-state.json").exists());
    assert!(!partial_dir.join(".quarantine").exists());
    assert!(!cfg_path.exists());

    // 2. Cancelled verification -> ok=false, cancelled=true, paused message, config.json NOT written
    let cancel_flag = AtomicBool::new(true);
    let cancel_res = evaluate_existing_folder(
        &Client::new(),
        &partial_dir.to_string_lossy(),
        Some(&manifest_url),
        &kp.pub_raw,
        &cfg_path,
        &MockFs("NTFS"),
        &cfg,
        Some(&cancel_flag),
        |_| {},
    )
    .await;
    assert!(!cancel_res.ok);
    assert!(cancel_res.cancelled);
    assert!(cancel_res.message_en.to_ascii_lowercase().contains("paused"));
    assert!(cancel_res.message_ar.contains("مؤقتاً"));
    assert!(!cfg_path.exists());

    // 3. Real I/O read failure during verify_and_repair MUST NOT silently fall back to offline save!
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        let locked_file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .share_mode(0)
            .open(partial_dir.join("bin/a.bin"))
            .unwrap();
        let io_err_res = evaluate_existing_folder(
            &Client::new(),
            &partial_dir.to_string_lossy(),
            Some(&manifest_url),
            &kp.pub_raw,
            &cfg_path,
            &MockFs("NTFS"),
            &cfg,
            None,
            |_| {},
        )
        .await;
        drop(locked_file);
        assert!(
            !io_err_res.ok,
            "I/O failure during verification must return ok=false instead of offline fallback"
        );
        assert!(!io_err_res.cancelled);
        assert!(io_err_res.verified.is_none());
        assert!(!cfg_path.exists(), "Failed verification must NOT save config.json");
    }

    // 4. Offline fallback (manifest server unreachable) -> saves config.json cleanly
    srv.abort();
    let offline_res = evaluate_existing_folder(
        &Client::new(),
        &partial_dir.to_string_lossy(),
        Some("http://127.0.0.1:9/unreachable-manifest.json"),
        &kp.pub_raw,
        &cfg_path,
        &MockFs("NTFS"),
        &cfg,
        None,
        |_| {},
    )
    .await;
    assert!(offline_res.ok);
    assert!(!offline_res.cancelled);
    assert!(offline_res.verified.is_none());
    assert!(cfg_path.is_file(), "Offline fallback should save config.json");
}

#[tokio::test]
async fn installer_rejects_oversized_checksums_and_signature_files() {
    let huge_sums = vec![b'a'; MAX_CHECKSUMS_BYTES + 1024];
    let huge_sig = vec![b'b'; MAX_SIGNATURE_BYTES + 1024];
    let small_sums = b"# valid size\n".to_vec();

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let huge_sums_c = huge_sums.clone();
    let huge_sig_c = huge_sig.clone();
    let small_sums_c = small_sums.clone();

    let srv = tokio::spawn(async move {
        loop {
            let Ok((mut s, _)) = listener.accept().await else { break };
            let hs = huge_sums_c.clone();
            let hsig = huge_sig_c.clone();
            let ss = small_sums_c.clone();
            tokio::spawn(async move {
                let mut buf = vec![0u8; 4096];
                let n = s.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let path = req.lines().next().and_then(|l| l.split_whitespace().nth(1)).unwrap_or("");
                let (ct, body): (&str, Vec<u8>) = match path {
                    "/repos/Lhbsh12/big-sums/releases/latest" => (
                        "application/json",
                        format!(
                            r#"{{"tag_name":"v1.0.0","assets":[{{"name":"dukkangames-port-win64.zip","browser_download_url":"http://127.0.0.1:{port}/dl/port.zip","size":10}},{{"name":"SHA256SUMS.txt","browser_download_url":"http://127.0.0.1:{port}/dl/huge-sums","size":{}}},{{"name":"SHA256SUMS.txt.sig","browser_download_url":"http://127.0.0.1:{port}/dl/small-sig","size":128}}]}}"#,
                            hs.len()
                        )
                        .into_bytes(),
                    ),
                    "/repos/Lhbsh12/big-sig/releases/latest" => (
                        "application/json",
                        format!(
                            r#"{{"tag_name":"v1.0.0","assets":[{{"name":"dukkangames-port-win64.zip","browser_download_url":"http://127.0.0.1:{port}/dl/port.zip","size":10}},{{"name":"SHA256SUMS.txt","browser_download_url":"http://127.0.0.1:{port}/dl/small-sums","size":{}}},{{"name":"SHA256SUMS.txt.sig","browser_download_url":"http://127.0.0.1:{port}/dl/huge-sig","size":{}}}]}}"#,
                            ss.len(),
                            hsig.len()
                        )
                        .into_bytes(),
                    ),
                    "/dl/huge-sums" => ("text/plain", hs),
                    "/dl/small-sums" => ("text/plain", ss),
                    "/dl/huge-sig" => ("text/plain", hsig),
                    "/dl/small-sig" => ("text/plain", vec![b'0'; 128]),
                    _ => {
                        let _ = s.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n").await;
                        return;
                    }
                };
                let hdr = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: {ct}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = s.write_all(hdr.as_bytes()).await;
                let _ = s.write_all(&body).await;
            });
        }
    });

    let tmp = tempfile::tempdir().unwrap();
    let kp = TestKeypair::generate();
    let client = Client::new();
    let api_base = format!("http://127.0.0.1:{port}");

    let err_sums = install_verified_port(
        &client,
        &api_base,
        "Lhbsh12/big-sums",
        &tmp.path().join("out1"),
        &tmp.path().join("out1/config.json"),
        "en",
        None,
        &kp.pub_raw,
        false,
        |_| {},
    )
    .await
    .unwrap_err();
    assert!(
        err_sums.to_string().contains("exceeds maximum allowed size"),
        "Unexpected error for oversized SHA256SUMS.txt: {err_sums}"
    );

    let err_sig = install_verified_port(
        &client,
        &api_base,
        "Lhbsh12/big-sig",
        &tmp.path().join("out2"),
        &tmp.path().join("out2/config.json"),
        "en",
        None,
        &kp.pub_raw,
        false,
        |_| {},
    )
    .await
    .unwrap_err();
    assert!(
        err_sig.to_string().contains("exceeds maximum allowed size"),
        "Unexpected error for oversized SHA256SUMS.txt.sig: {err_sig}"
    );
    srv.abort();
}

#[tokio::test]
async fn installer_rejects_replayed_signed_tag_header() {
    let tmp = tempfile::tempdir().unwrap();
    let zip_file = tmp.path().join("pkg.zip");
    {
        let f = File::create(&zip_file).unwrap();
        let mut w = zip::ZipWriter::new(f);
        w.start_file("DukkanGamesPort.exe", SimpleFileOptions::default()).unwrap();
        w.write_all(b"MZ-OLD-RELEASE").unwrap();
        w.finish().unwrap();
    }
    let zip_bytes = fs::read(&zip_file).unwrap();
    let zip_sha = sha256_hex(&zip_bytes);

    // Validly signed SHA256SUMS.txt for v0.2.0-dukkangames.1, replayed against API claiming v0.2.0-dukkangames.9
    let replayed_sums = format!(
        "# DukkanGames Port Lhbsh12/dukkangames-port v0.2.0-dukkangames.1\n{zip_sha}  dukkangames-port-win64.zip\n"
    )
    .into_bytes();
    let kp = TestKeypair::generate();
    let replayed_sig = kp.sign_bytes_hex(&replayed_sums);

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let release_json = format!(
        r#"{{"tag_name":"v0.2.0-dukkangames.9","assets":[{{"name":"dukkangames-port-win64.zip","browser_download_url":"http://127.0.0.1:{port}/dl/port.zip","size":{}}},{{"name":"SHA256SUMS.txt","browser_download_url":"http://127.0.0.1:{port}/dl/sums","size":{}}},{{"name":"SHA256SUMS.txt.sig","browser_download_url":"http://127.0.0.1:{port}/dl/sig","size":{}}}]}}"#,
        zip_bytes.len(),
        replayed_sums.len(),
        replayed_sig.len()
    );
    let srv = tokio::spawn(async move {
        loop {
            let Ok((mut s, _)) = listener.accept().await else { break };
            let rj = release_json.clone();
            let sb = replayed_sums.clone();
            let sgb = replayed_sig.clone();
            let zb = zip_bytes.clone();
            tokio::spawn(async move {
                let mut buf = vec![0u8; 4096];
                let n = s.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let path = req.lines().next().and_then(|l| l.split_whitespace().nth(1)).unwrap_or("");
                let (ct, body): (&str, Vec<u8>) = match path {
                    "/repos/Lhbsh12/dukkangames-port/releases/latest" => ("application/json", rj.into_bytes()),
                    "/dl/sums" => ("text/plain", sb),
                    "/dl/sig" => ("text/plain", sgb),
                    "/dl/port.zip" => ("application/zip", zb),
                    _ => {
                        let _ = s.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n").await;
                        return;
                    }
                };
                let hdr = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: {ct}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = s.write_all(hdr.as_bytes()).await;
                let _ = s.write_all(&body).await;
            });
        }
    });

    let out_dir = tmp.path().join("ReplayedPort");
    let err = install_verified_port(
        &Client::new(),
        &format!("http://127.0.0.1:{port}"),
        "Lhbsh12/dukkangames-port",
        &out_dir,
        &out_dir.join("config.json"),
        "en",
        None,
        &kp.pub_raw,
        false,
        |_| {},
    )
    .await
    .unwrap_err();
    srv.abort();
    assert!(
        err.to_string().contains("header"),
        "Expected signed header mismatch rejection, got: {err}"
    );
    assert!(!out_dir.join("DukkanGamesPort.exe").exists());
}

#[tokio::test]
async fn evaluate_existing_folder_cancels_during_slow_manifest_and_reports_config_save_error() {
    // Slow server that stalls manifest response for 5s so user Pause hits mid-fetch
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let slow_srv = tokio::spawn(async move {
        loop {
            let Ok((mut s, _)) = listener.accept().await else { break };
            tokio::spawn(async move {
                let mut buf = [0u8; 512];
                let _ = s.read(&mut buf).await;
                tokio::time::sleep(Duration::from_secs(5)).await;
                let _ = s.write_all(b"HTTP/1.1 504 Gateway Timeout\r\nContent-Length: 0\r\n\r\n").await;
            });
        }
    });

    let tmp = tempfile::tempdir().unwrap();
    let game_dir = tmp.path().join("MyGame");
    fs::create_dir_all(&game_dir).unwrap();
    fs::write(game_dir.join("file.bin"), b"data").unwrap();
    let cfg_path = tmp.path().join("Port").join("config.json");
    let cfg = DownloaderConfig {
        api_base: None,
        fs_checker: Arc::new(MockFs("NTFS")),
        space_provider: Arc::new(MockSpace(Arc::new(AtomicU64::new(50_000_000)))),
        ..DownloaderConfig::default()
    };

    let cancel = Arc::new(AtomicBool::new(false));
    let cancel_trigger = Arc::clone(&cancel);
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(120)).await;
        cancel_trigger.store(true, Ordering::SeqCst);
    });

    let started = std::time::Instant::now();
    let res = evaluate_existing_folder(
        &Client::new(),
        &game_dir.to_string_lossy(),
        Some(&format!("http://127.0.0.1:{port}/slow-manifest.json")),
        MANIFEST_PUBLIC_KEY,
        &cfg_path,
        &MockFs("NTFS"),
        &cfg,
        Some(&cancel),
        |_| {},
    )
    .await;
    slow_srv.abort();

    assert!(!res.ok);
    assert!(res.cancelled, "Cancelling during slow manifest fetch must NOT fall through to offline save");
    assert!(!cfg_path.exists(), "Cancelled check must NEVER write config.json");
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "Cancel during manifest wait should return promptly, took {:?}",
        started.elapsed()
    );

    // Config save failure (config_path is an existing directory) must return ok=false
    let bad_cfg_dir = tmp.path().join("unwritable-config-dir");
    fs::create_dir_all(&bad_cfg_dir).unwrap();
    let save_err_res = evaluate_existing_folder(
        &Client::new(),
        &game_dir.to_string_lossy(),
        None,
        MANIFEST_PUBLIC_KEY,
        &bad_cfg_dir,
        &MockFs("NTFS"),
        &cfg,
        None,
        |_| {},
    )
    .await;
    assert!(!save_err_res.ok, "Config save failure must not report ok=true");
    assert!(!save_err_res.cancelled);
    assert!(save_err_res.message_en.to_ascii_lowercase().contains("save"));
    assert!(save_err_res.message_ar.contains("تعذر حفظ"));
}

#[tokio::test]
async fn verify_and_repair_reports_disk_full_and_rejects_fat32_cleanly() {
    let payload = deterministic_bytes(88, 16 * 1024);
    let mut routes = BTreeMap::new();
    routes.insert("/big.bin".to_owned(), make_route(payload.clone()));
    let (base, srv) = spawn_mock_http_server(routes).await;

    let kp = TestKeypair::generate();
    let mut manifest = GameManifestV2 {
        schema_version: 2,
        game_id: "dukkan-game-data".to_owned(),
        data_version: "2026.12.1".to_owned(),
        total_bytes: payload.len() as u64,
        min_client_version: "1.0.0".to_owned(),
        files: vec![ManifestFile {
            path: "bin/big.bin".to_owned(),
            size: payload.len() as u64,
            sha256: sha256_hex(&payload),
            critical: true,
            mirrors: vec![ManifestMirror {
                url: format!("{base}/big.bin"),
                priority: 1,
            }],
        }],
        roots_hash: String::new(),
        signature: String::new(),
    };
    kp.sign_manifest(&mut manifest);

    let dest = tempfile::tempdir().unwrap();

    // 1. FAT32 rejected cleanly in refetch_missing=true mode
    let fat_cfg = DownloaderConfig {
        api_base: None,
        fs_checker: Arc::new(MockFs("FAT32")),
        space_provider: Arc::new(MockSpace(Arc::new(AtomicU64::new(50_000_000)))),
        ..DownloaderConfig::default()
    };
    let fat_rep = verify_and_repair(&Client::new(), &manifest, &kp.pub_raw, dest.path(), &fat_cfg, true, None, |_| {})
        .await
        .unwrap();
    assert!(!fat_rep.ok);
    assert!(fat_rep.message_en.contains("FAT32"));
    assert!(fat_rep.message_ar.contains("FAT32"));

    // 2. Disk full reported with space guidance instead of claiming file is damaged
    let full_cfg = DownloaderConfig {
        chunk_size: 4096,
        api_base: None,
        fs_checker: Arc::new(MockFs("NTFS")),
        space_provider: Arc::new(MockSpace(Arc::new(AtomicU64::new(100)))),
        ..DownloaderConfig::default()
    };
    let full_rep = verify_and_repair(&Client::new(), &manifest, &kp.pub_raw, dest.path(), &full_cfg, true, None, |_| {})
        .await
        .unwrap();
    srv.abort();
    assert!(!full_rep.ok);
    assert!(!full_rep.cancelled);
    assert!(
        full_rep.message_en.to_ascii_lowercase().contains("space"),
        "Disk full repair should mention space, got: {}",
        full_rep.message_en
    );
    assert!(
        full_rep.message_ar.contains("مساحة"),
        "Arabic disk full message should mention space, got: {}",
        full_rep.message_ar
    );
}

#[tokio::test]
async fn initial_wizard_state_preserves_saved_game_path_and_async_hash_cancels() {
    let tmp = tempfile::tempdir().unwrap();
    let existing_game = tmp.path().join("SavedGameDir");
    fs::create_dir_all(&existing_game).unwrap();
    let fallback_game = tmp.path().join("DefaultGameData");
    let primary_cfg = tmp.path().join("Port").join("config.json");

    // Saved Port config preserves both language and existing gamePath
    save_port_config(&primary_cfg, Some("ar"), Some(&existing_game.to_string_lossy())).unwrap();
    let (lang, dir) = resolve_initial_locale_and_game_dir(
        &primary_cfg,
        &primary_cfg,
        "en".to_owned(),
        fallback_game.clone(),
    );
    assert_eq!(lang, "ar");
    assert_eq!(dir, existing_game);

    // Nonexistent saved folder falls back to default safely
    save_port_config(&primary_cfg, Some("en"), Some(&tmp.path().join("DeletedDrive").to_string_lossy())).unwrap();
    let (lang2, dir2) = resolve_initial_locale_and_game_dir(
        &primary_cfg,
        &primary_cfg,
        "ar".to_owned(),
        fallback_game.clone(),
    );
    assert_eq!(lang2, "en");
    assert_eq!(dir2, fallback_game);

    // Async cancellable hash computes exact digest and aborts cleanly when cancel_flag is set
    let sample = existing_game.join("sample.bin");
    let data = deterministic_bytes(7, 512 * 1024);
    fs::write(&sample, &data).unwrap();
    let ok_flag = AtomicBool::new(false);
    let computed = sha256_file_hex_async_cancellable(&sample, Some(&ok_flag))
        .await
        .unwrap();
    assert_eq!(computed.as_deref(), Some(sha256_hex(&data).as_str()));

    let cancel_flag = AtomicBool::new(true);
    let aborted = sha256_file_hex_async_cancellable(&sample, Some(&cancel_flag))
        .await
        .unwrap();
    assert_eq!(aborted, None);
}

#[tokio::test]
async fn telemetry_sends_signed_receipt_header_and_repair_enforces_min_client_version() {
    use dukkan_setup::{
        activation::ActivationReceipt,
        telemetry::{TelemetryReport, send_telemetry_with_receipt},
    };
    use std::sync::Mutex;

    // 1. Verify send_telemetry_with_receipt sends x-dukkan-receipt header matching ActivationReceipt JSON
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let captured_headers: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let cap_clone = Arc::clone(&captured_headers);
    let srv = tokio::spawn(async move {
        loop {
            let Ok((mut s, _)) = listener.accept().await else { break };
            let cap = Arc::clone(&cap_clone);
            tokio::spawn(async move {
                let mut buf = vec![0u8; 8192];
                let n = s.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]).into_owned();
                cap.lock().unwrap().push(req);
                let _ = s
                    .write_all(b"HTTP/1.1 202 Accepted\r\nContent-Type: application/json\r\nContent-Length: 11\r\nConnection: close\r\n\r\n{\"ok\":true}")
                    .await;
            });
        }
    });

    let receipt = ActivationReceipt {
        version: Some(1),
        code_prefix: "DKN-ABCD".to_owned(),
        machine_hash: "a".repeat(64),
        activated_at: "2026-12-13T10:00:00.000Z".to_owned(),
        issued_at: Some("2026-12-13T10:00:00.000Z".to_owned()),
        signature: "c".repeat(64),
        ed25519_sig: None,
    };
    let ok = send_telemetry_with_receipt(
        &Client::new(),
        &format!("http://127.0.0.1:{port}"),
        &TelemetryReport {
            game_id: "dukkan-game-data".to_owned(),
            app_version: "1.1.4".to_owned(),
            data_version: Some("2026.12.1".to_owned()),
            host_used: "cdn.dukkangames.com".to_owned(),
            bytes_downloaded: 1024,
            mirror_switches: 0,
            retry_count: 0,
            verify_result: "ok".to_owned(),
            degradation_step: 1,
            os_summary: Some("Win11 x64".to_owned()),
        },
        Some(&receipt),
    )
    .await;
    srv.abort();
    assert!(ok);
    let reqs = captured_headers.lock().unwrap();
    assert_eq!(reqs.len(), 1);
    let header_line = reqs[0]
        .lines()
        .find(|l| l.to_ascii_lowercase().starts_with("x-dukkan-receipt:"))
        .expect("x-dukkan-receipt header must be sent");
    let encoded_hdr = header_line.split_once(':').unwrap().1.trim();
    assert_eq!(
        encoded_hdr,
        dukkan_setup::telemetry::encode_receipt_header(&receipt).unwrap()
    );

    // 2. Verify verify_and_repair(..., refetch_missing=true) reports update_required when minClientVersion is higher
    let payload = deterministic_bytes(77, 1024);
    let kp = TestKeypair::generate();
    let mut manifest = GameManifestV2 {
        schema_version: 2,
        game_id: "dukkan-game-data".to_owned(),
        data_version: "2026.12.9".to_owned(),
        total_bytes: payload.len() as u64,
        min_client_version: "99.0.0".to_owned(),
        files: vec![ManifestFile {
            path: "bin/core.bin".to_owned(),
            size: payload.len() as u64,
            sha256: sha256_hex(&payload),
            critical: true,
            mirrors: vec![ManifestMirror {
                url: "https://cdn.dukkangames.com/data/2026.12.9/bin/core.bin".to_owned(),
                priority: 1,
            }],
        }],
        roots_hash: String::new(),
        signature: String::new(),
    };
    kp.sign_manifest(&mut manifest);

    let dest = tempfile::tempdir().unwrap();
    let cfg = DownloaderConfig {
        current_client_version: "1.1.4".to_owned(),
        api_base: None,
        fs_checker: Arc::new(MockFs("NTFS")),
        space_provider: Arc::new(MockSpace(Arc::new(AtomicU64::new(50_000_000)))),
        ..DownloaderConfig::default()
    };
    let rep = verify_and_repair(&Client::new(), &manifest, &kp.pub_raw, dest.path(), &cfg, true, None, |_| {})
        .await
        .unwrap();
    assert!(!rep.ok);
    assert!(rep.update_required);
    assert!(rep.message_en.contains("99.0.0"));
    assert!(rep.message_ar.contains("99.0.0"));
    assert!(!dest.path().join("download-state.json").exists());

    // 3. Read-only folder evaluation (Step 5 Use This Folder) must ALSO enforce minClientVersion
    let rep_ro = verify_and_repair(&Client::new(), &manifest, &kp.pub_raw, dest.path(), &cfg, false, None, |_| {})
        .await
        .unwrap();
    assert!(!rep_ro.ok);
    assert!(rep_ro.update_required);
    assert!(dukkan_setup::installer::port_tag_meets_minimum("v0.2.2-dukkangames.1", "0.2.2").unwrap());
    assert!(!dukkan_setup::installer::port_tag_meets_minimum("v0.2.1-dukkangames.1", "0.2.2").unwrap());
}

#[tokio::test]
async fn http_401_aborts_immediately_without_100pct_progress_or_empty_part_spam() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_inner = Arc::clone(&hits);
    let srv = tokio::spawn(async move {
        loop {
            let Ok((mut s, _)) = listener.accept().await else { break };
            let h = Arc::clone(&hits_inner);
            tokio::spawn(async move {
                let mut buf = [0u8; 2048];
                let _ = s.read(&mut buf).await;
                h.fetch_add(1, Ordering::SeqCst);
                let body = r#"{"ok":false,"error":"receipt_required","detail":"missing_or_invalid_sig_format"}"#;
                let resp = format!(
                    "HTTP/1.1 401 Unauthorized\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = s.write_all(resp.as_bytes()).await;
            });
        }
    });

    let p1 = deterministic_bytes(1, 2048);
    let p2 = deterministic_bytes(2, 2048);
    let kp = TestKeypair::generate();
    let mut manifest = GameManifestV2 {
        schema_version: 2,
        game_id: "dukkan-game-data".to_owned(),
        data_version: "2026.12.14".to_owned(),
        total_bytes: (p1.len() + p2.len()) as u64,
        min_client_version: "2.3.0".to_owned(),
        files: vec![
            ManifestFile {
                path: "a.bin".to_owned(),
                size: p1.len() as u64,
                sha256: sha256_hex(&p1),
                critical: true,
                mirrors: vec![ManifestMirror {
                    url: format!("http://127.0.0.1:{port}/data/a.bin"),
                    priority: 1,
                }],
            },
            ManifestFile {
                path: "b.bin".to_owned(),
                size: p2.len() as u64,
                sha256: sha256_hex(&p2),
                critical: true,
                mirrors: vec![ManifestMirror {
                    url: format!("http://127.0.0.1:{port}/data/b.bin"),
                    priority: 1,
                }],
            },
        ],
        roots_hash: String::new(),
        signature: String::new(),
    };
    kp.sign_manifest(&mut manifest);

    let dest = tempfile::tempdir().unwrap();
    let cfg = DownloaderConfig {
        current_client_version: "2.4.1".to_owned(),
        api_base: None,
        backoff_base: Duration::from_millis(5),
        fs_checker: Arc::new(MockFs("NTFS")),
        space_provider: Arc::new(MockSpace(Arc::new(AtomicU64::new(50_000_000)))),
        ..DownloaderConfig::default()
    };

    let out = download_game_data(
        &Client::new(),
        &manifest,
        &kp.pub_raw,
        dest.path(),
        DownloadMode::Full,
        &cfg,
        None,
        |_| {},
    )
    .await
    .unwrap();
    assert_eq!(out.status, "unauthorized");
    assert_eq!(out.verify_result, "unauthorized");
    assert!(out.message_en.contains("401"));
    assert!(!dest.path().join("a.bin.part").exists(), "Must not leave 0-byte .part spam on 401");
    assert!(!dest.path().join("b.bin.part").exists(), "Must abort before reaching file b");

    let mut progress_events = Vec::new();
    let rep = verify_and_repair(
        &Client::new(),
        &manifest,
        &kp.pub_raw,
        dest.path(),
        &cfg,
        true,
        None,
        |evt| progress_events.push(evt),
    )
    .await
    .unwrap();
    srv.abort();
    assert!(!rep.ok);
    assert!(rep.auth_failed);
    assert_eq!(rep.missing_unrepaired, 1, "Repair must stop on first 401 rather than looping all files");
    assert!(rep.message_en.contains("401"));
    assert!(!dest.path().join("a.bin.part").exists());
    assert!(!dest.path().join("b.bin.part").exists());
    let last_evt = progress_events.last().expect("final progress event required");
    assert_eq!(last_evt.stage, "error");
    assert_eq!(last_evt.bytes_done, 0, "Failed repair must report 0 verified bytes, never 100%");
}

#[tokio::test]
async fn aborts_slow_stalled_chunk_and_retries_fast_stream() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    let payload = deterministic_bytes(77, 384 * 1024);
    let attempts = Arc::new(AtomicU64::new(0));
    let attempts_srv = Arc::clone(&attempts);
    let srv_payload = payload.clone();

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let srv = tokio::spawn(async move {
        loop {
            let Ok((mut s, _)) = listener.accept().await else { break };
            let n = attempts_srv.fetch_add(1, Ordering::SeqCst);
            let p = srv_payload.clone();
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                let read_n = s.read(&mut buf).await.unwrap_or(0);
                let req_str = String::from_utf8_lossy(&buf[..read_n]);
                if req_str.starts_with("HEAD ") {
                    let hdr = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", p.len());
                    let _ = s.write_all(hdr.as_bytes()).await;
                    return;
                }
                let mut start = 0usize;
                let mut end = p.len() - 1;
                for line in req_str.lines() {
                    if let Some((k, v)) = line.split_once(':')
                        && k.eq_ignore_ascii_case("range")
                    {
                        if let Some(rest) = v.trim().strip_prefix("bytes=")
                            && let Some((a, b)) = rest.split_once('-')
                        {
                            start = a.parse().unwrap_or(0);
                            end = b.parse().unwrap_or(p.len() - 1).min(p.len() - 1);
                        }
                    }
                }
                let slice = &p[start..=end];
                let hdr = format!(
                    "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {start}-{end}/{}\r\nContent-Length: {}\r\n\r\n",
                    p.len(),
                    slice.len()
                );
                let _ = s.write_all(hdr.as_bytes()).await;
                if n == 1 {
                    // First GET (after HEAD probe n == 0): dribble slowly under slow_chunk_min_bps
                    let head_len = (8 * 1024).min(slice.len());
                    let _ = s.write_all(&slice[..head_len]).await;
                    let mut pos = head_len;
                    while pos < slice.len() {
                        tokio::time::sleep(Duration::from_millis(60)).await;
                        let step = 1024.min(slice.len() - pos);
                        if s.write_all(&slice[pos..pos + step]).await.is_err() {
                            break;
                        }
                        pos += step;
                    }
                } else {
                    let _ = s.write_all(slice).await;
                }
            });
        }
    });

    let kp = TestKeypair::generate();
    let mut manifest = GameManifestV2 {
        schema_version: 2,
        game_id: "dukkan-game-data".to_owned(),
        data_version: "2026.12.14".to_owned(),
        total_bytes: payload.len() as u64,
        min_client_version: "1.0.0".to_owned(),
        files: vec![ManifestFile {
            path: "bin/slow.bin".to_owned(),
            size: payload.len() as u64,
            sha256: sha256_hex(&payload),
            critical: true,
            mirrors: vec![ManifestMirror {
                url: format!("http://127.0.0.1:{port}/data/slow.bin"),
                priority: 1,
            }],
        }],
        roots_hash: String::new(),
        signature: String::new(),
    };
    kp.sign_manifest(&mut manifest);

    let dest = tempfile::tempdir().unwrap();
    let cfg = DownloaderConfig {
        chunk_size: payload.len() as u64,
        max_concurrency: 1,
        request_timeout: Duration::from_secs(15),
        stall_idle_timeout: Duration::from_secs(8),
        slow_chunk_grace: Duration::from_millis(150),
        slow_chunk_min_bps: 200_000,
        backoff_base: Duration::from_millis(5),
        api_base: None,
        fs_checker: Arc::new(MockFs("NTFS")),
        space_provider: Arc::new(MockSpace(Arc::new(AtomicU64::new(50_000_000)))),
        ..DownloaderConfig::default()
    };

    let t0 = std::time::Instant::now();
    let out = download_game_data(
        &Client::new(),
        &manifest,
        &kp.pub_raw,
        dest.path(),
        DownloadMode::Full,
        &cfg,
        None,
        |_| {},
    )
    .await
    .unwrap();
    let elapsed = t0.elapsed();
    srv.abort();

    assert_eq!(out.status, "completed");
    assert!(out.retry_count >= 1, "Expected slow chunk swap retry");
    assert!(elapsed < Duration::from_secs(3), "Slow stream must be aborted quickly, took {elapsed:?}");
    assert_eq!(fs::read(dest.path().join("bin/slow.bin")).unwrap(), payload);
}

#[tokio::test]
async fn slow_connection_fallback_completes_when_all_attempts_are_genuinely_slow() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    let payload = deterministic_bytes(88, 320 * 1024);
    let srv_payload = payload.clone();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let srv = tokio::spawn(async move {
        loop {
            let Ok((mut s, _)) = listener.accept().await else { break };
            let p = srv_payload.clone();
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                let read_n = s.read(&mut buf).await.unwrap_or(0);
                let req_str = String::from_utf8_lossy(&buf[..read_n]);
                if req_str.starts_with("HEAD ") {
                    let hdr = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", p.len());
                    let _ = s.write_all(hdr.as_bytes()).await;
                    return;
                }
                let mut start = 0usize;
                let mut end = p.len() - 1;
                for line in req_str.lines() {
                    if let Some((k, v)) = line.split_once(':')
                        && k.eq_ignore_ascii_case("range")
                    {
                        if let Some(rest) = v.trim().strip_prefix("bytes=")
                            && let Some((a, b)) = rest.split_once('-')
                        {
                            start = a.parse().unwrap_or(0);
                            end = b.parse().unwrap_or(p.len() - 1).min(p.len() - 1);
                        }
                    }
                }
                let slice = &p[start..=end];
                let hdr = format!(
                    "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {start}-{end}/{}\r\nContent-Length: {}\r\n\r\n",
                    p.len(),
                    slice.len()
                );
                let _ = s.write_all(hdr.as_bytes()).await;
                let mut pos = 0usize;
                while pos < slice.len() {
                    tokio::time::sleep(Duration::from_millis(8)).await;
                    let step = (32 * 1024).min(slice.len() - pos);
                    if s.write_all(&slice[pos..pos + step]).await.is_err() {
                        break;
                    }
                    pos += step;
                }
            });
        }
    });

    let kp = TestKeypair::generate();
    let mut manifest = GameManifestV2 {
        schema_version: 2,
        game_id: "dukkan-game-data".to_owned(),
        data_version: "2026.12.14".to_owned(),
        total_bytes: payload.len() as u64,
        min_client_version: "1.0.0".to_owned(),
        files: vec![ManifestFile {
            path: "bin/rural.bin".to_owned(),
            size: payload.len() as u64,
            sha256: sha256_hex(&payload),
            critical: true,
            mirrors: vec![ManifestMirror {
                url: format!("http://127.0.0.1:{port}/data/rural.bin"),
                priority: 1,
            }],
        }],
        roots_hash: String::new(),
        signature: String::new(),
    };
    kp.sign_manifest(&mut manifest);

    let dest = tempfile::tempdir().unwrap();
    let cfg = DownloaderConfig {
        chunk_size: payload.len() as u64,
        max_concurrency: 1,
        slow_chunk_grace: Duration::from_millis(25),
        slow_chunk_min_bps: 50_000_000, // deliberately unreachable floor
        backoff_base: Duration::from_millis(5),
        api_base: None,
        fs_checker: Arc::new(MockFs("NTFS")),
        space_provider: Arc::new(MockSpace(Arc::new(AtomicU64::new(50_000_000)))),
        ..DownloaderConfig::default()
    };

    let out = download_game_data(
        &Client::new(),
        &manifest,
        &kp.pub_raw,
        dest.path(),
        DownloadMode::Full,
        &cfg,
        None,
        |_| {},
    )
    .await
    .unwrap();
    srv.abort();

    assert_eq!(out.status, "completed");
    assert_eq!(fs::read(dest.path().join("bin/rural.bin")).unwrap(), payload);
}

#[tokio::test]
async fn slow_multi_chunk_enters_host_fallback_without_repeating_aborts() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    let chunk_size = 512 * 1024u64;
    let payload = deterministic_bytes(91, (4 * chunk_size) as usize);
    let srv_payload = payload.clone();
    let get_requests = Arc::new(AtomicUsize::new(0));
    let get_requests_srv = Arc::clone(&get_requests);

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let srv = tokio::spawn(async move {
        loop {
            let Ok((mut s, _)) = listener.accept().await else { break };
            let p = srv_payload.clone();
            let req_counter = Arc::clone(&get_requests_srv);
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                let read_n = s.read(&mut buf).await.unwrap_or(0);
                let req_str = String::from_utf8_lossy(&buf[..read_n]);
                if req_str.starts_with("HEAD ") {
                    let hdr = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", p.len());
                    let _ = s.write_all(hdr.as_bytes()).await;
                    return;
                }
                req_counter.fetch_add(1, Ordering::SeqCst);
                let mut start = 0usize;
                let mut end = p.len() - 1;
                for line in req_str.lines() {
                    if let Some((k, v)) = line.split_once(':')
                        && k.eq_ignore_ascii_case("range")
                    {
                        if let Some(rest) = v.trim().strip_prefix("bytes=")
                            && let Some((a, b)) = rest.split_once('-')
                        {
                            start = a.parse().unwrap_or(0);
                            end = b.parse().unwrap_or(p.len() - 1).min(p.len() - 1);
                        }
                    }
                }
                let slice = &p[start..=end];
                let hdr = format!(
                    "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {start}-{end}/{}\r\nContent-Length: {}\r\n\r\n",
                    p.len(),
                    slice.len()
                );
                let _ = s.write_all(hdr.as_bytes()).await;
                let mut pos = 0usize;
                while pos < slice.len() {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                    let step = (16 * 1024).min(slice.len() - pos);
                    if s.write_all(&slice[pos..pos + step]).await.is_err() {
                        break;
                    }
                    pos += step;
                }
            });
        }
    });

    let kp = TestKeypair::generate();
    let mut manifest = GameManifestV2 {
        schema_version: 2,
        game_id: "dukkan-game-data".to_owned(),
        data_version: "2026.12.14".to_owned(),
        total_bytes: payload.len() as u64,
        min_client_version: "1.0.0".to_owned(),
        files: vec![ManifestFile {
            path: "bin/multi-slow.bin".to_owned(),
            size: payload.len() as u64,
            sha256: sha256_hex(&payload),
            critical: true,
            mirrors: vec![ManifestMirror {
                url: format!("http://127.0.0.1:{port}/data/multi-slow.bin"),
                priority: 1,
            }],
        }],
        roots_hash: String::new(),
        signature: String::new(),
    };
    kp.sign_manifest(&mut manifest);

    let dest = tempfile::tempdir().unwrap();
    let cfg = DownloaderConfig {
        chunk_size,
        max_concurrency: 2,
        slow_chunk_grace: Duration::from_millis(80),
        slow_chunk_min_bps: 20_000_000,
        backoff_base: Duration::from_millis(5),
        api_base: None,
        fs_checker: Arc::new(MockFs("NTFS")),
        space_provider: Arc::new(MockSpace(Arc::new(AtomicU64::new(50_000_000)))),
        ..DownloaderConfig::default()
    };

    let out = download_game_data(
        &Client::new(),
        &manifest,
        &kp.pub_raw,
        dest.path(),
        DownloadMode::Full,
        &cfg,
        None,
        |_| {},
    )
    .await
    .unwrap();
    srv.abort();

    assert_eq!(out.status, "completed");
    assert!(
        (1..=2).contains(&out.retry_count),
        "Host slow fallback must stop per-chunk disconnect storms across 4 chunks; got retries={}",
        out.retry_count
    );
    assert!(
        get_requests.load(Ordering::SeqCst) <= 6,
        "Expected at most 6 GET requests (4 chunks + <=2 slow probes), got {}",
        get_requests.load(Ordering::SeqCst)
    );
    assert_eq!(fs::read(dest.path().join("bin/multi-slow.bin")).unwrap(), payload);

    let defaults = DownloaderConfig::default();
    assert_eq!(defaults.chunk_size, 16 * 1024 * 1024);
    assert_eq!(defaults.max_concurrency, 8);
    assert_eq!(defaults.slow_chunk_min_bps, 128 * 1024);
}

#[tokio::test]
async fn smart_port_release_selects_v1_or_compat_and_enforces_rebar_bridge_gate() {
    let kp = TestKeypair::generate();
    let make_zip = |port_bytes: &[u8], changelog: &str, include_native: bool| -> Vec<u8> {
        let mut cursor = std::io::Cursor::new(Vec::new());
        {
            let mut zw = zip::ZipWriter::new(&mut cursor);
            let opts = SimpleFileOptions::default();
            zw.start_file("DukkanGamesPort.exe", opts).unwrap();
            zw.write_all(port_bytes).unwrap();
            zw.start_file("DukkanGamesEngine.exe", opts).unwrap();
            zw.write_all(b"MZ-engine").unwrap();
            zw.start_file("CHANGELOG.md", opts).unwrap();
            zw.write_all(changelog.as_bytes()).unwrap();
            if include_native {
                zw.start_file("native/tequila_native.dll", opts).unwrap();
                zw.write_all(b"native-v1").unwrap();
            }
            zw.finish().unwrap();
        }
        cursor.into_inner()
    };

    let zip_v1 = make_zip(b"MZ-port-v1", "## 1.0.0-dukkangames.1\n", true);
    let zip_084 = make_zip(b"MZ-port-084", "## 0.8.4-dukkangames.3\n", false);
    let sums_v1 = format!(
        "# DukkanGames Port Lhbsh12/dukkangames-port v1.0.0-dukkangames.1\n{}  dukkangames-port-win64.zip\n",
        sha256_hex(&zip_v1)
    )
    .into_bytes();
    let sig_v1 = kp.sign_bytes_hex(&sums_v1);
    let sums_084 = format!(
        "# DukkanGames Port Lhbsh12/dukkangames-port v0.8.4-dukkangames.3\n{}  dukkangames-port-win64.zip\n",
        sha256_hex(&zip_084)
    )
    .into_bytes();
    let sig_084 = kp.sign_bytes_hex(&sums_084);

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let base = format!("http://127.0.0.1:{port}");
    let releases_json = serde_json::json!([
        {
            "tag_name": "v0.8.4-dukkangames.3",
            "draft": false,
            "prerelease": false,
            "assets": [
                { "name": "dukkangames-port-win64.zip", "browser_download_url": format!("{base}/dl/084/zip"), "size": zip_084.len() },
                { "name": "SHA256SUMS.txt", "browser_download_url": format!("{base}/dl/084/sums"), "size": sums_084.len() },
                { "name": "SHA256SUMS.txt.sig", "browser_download_url": format!("{base}/dl/084/sig"), "size": sig_084.len() }
            ]
        },
        {
            "tag_name": "v1.0.0-dukkangames.1",
            "draft": false,
            "prerelease": false,
            "assets": [
                { "name": "dukkangames-port-win64.zip", "browser_download_url": format!("{base}/dl/v1/zip"), "size": zip_v1.len() },
                { "name": "SHA256SUMS.txt", "browser_download_url": format!("{base}/dl/v1/sums"), "size": sums_v1.len() },
                { "name": "SHA256SUMS.txt.sig", "browser_download_url": format!("{base}/dl/v1/sig"), "size": sig_v1.len() }
            ]
        }
    ]);
    let latest_json = releases_json[0].clone();
    let mut routes = BTreeMap::new();
    routes.insert(
        "/repos/Lhbsh12/dukkangames-port/releases?per_page=30".to_owned(),
        serde_json::to_vec(&releases_json).unwrap(),
    );
    routes.insert(
        "/repos/Lhbsh12/dukkangames-port/releases/latest".to_owned(),
        serde_json::to_vec(&latest_json).unwrap(),
    );
    routes.insert("/dl/v1/zip".to_owned(), zip_v1);
    routes.insert("/dl/v1/sums".to_owned(), sums_v1);
    routes.insert("/dl/v1/sig".to_owned(), sig_v1);
    routes.insert("/dl/084/zip".to_owned(), zip_084);
    routes.insert("/dl/084/sums".to_owned(), sums_084);
    routes.insert("/dl/084/sig".to_owned(), sig_084);
    let routes = Arc::new(routes);

    let srv = tokio::spawn(async move {
        loop {
            let Ok((mut s, _)) = listener.accept().await else { break };
            let r = Arc::clone(&routes);
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                let n = s.read(&mut buf).await.unwrap_or(0);
                let first = String::from_utf8_lossy(&buf[..n])
                    .lines()
                    .next()
                    .unwrap_or("")
                    .to_owned();
                let path = first.split_whitespace().nth(1).unwrap_or("/");
                if let Some(body) = r.get(path) {
                    let hdr = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = s.write_all(hdr.as_bytes()).await;
                    let _ = s.write_all(body).await;
                } else {
                    let _ = s
                        .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                        .await;
                }
            });
        }
    });

    let client = Client::new();
    let temp = tempfile::tempdir().unwrap();

    // 1) Fresh non-ReBAR PC gets v0.8.4-dukkangames.3 compatibility release
    let compat_dir = temp.path().join("CompatPort");
    let compat_cfg = temp.path().join("compat-config.json");
    let res_compat = install_verified_port_with_options(
        &client,
        &base,
        "Lhbsh12/dukkangames-port",
        &compat_dir,
        &compat_cfg,
        "ar",
        None,
        &kp.pub_raw,
        false,
        PortInstallOptions {
            prefer_v1: Some(false),
            enforce_rebar_for_v1_upgrade: true,
            rebar_override: None,
            min_port_version: Some("1.0.0".to_owned()),
        },
        |_| {},
    )
    .await
    .unwrap();
    assert_eq!(res_compat.version, "v0.8.4-dukkangames.3");
    assert_eq!(fs::read(compat_dir.join("DukkanGamesPort.exe")).unwrap(), b"MZ-port-084");

    // 2) Upgrading that existing v0.8.4 install to Dual-Engine v1.0 succeeds even when ReBAR is off AND captures rollback snapshot!
    let blocked_rebar = classify_rebar_status(
        "NVIDIA GeForce RTX 4070",
        0x10de,
        26100,
        true,
        RebarProbe::NvapiSmallAperture(256 << 20),
    );
    let res_v1_compat = install_verified_port_with_options(
        &client,
        &base,
        "Lhbsh12/dukkangames-port",
        &compat_dir,
        &compat_cfg,
        "ar",
        None,
        &kp.pub_raw,
        false,
        PortInstallOptions {
            prefer_v1: Some(true),
            enforce_rebar_for_v1_upgrade: true,
            rebar_override: Some(blocked_rebar),
            min_port_version: Some("1.0.0".to_owned()),
        },
        |_| {},
    )
    .await
    .unwrap();
    assert_eq!(res_v1_compat.version, "v1.0.0-dukkangames.1");
    assert_eq!(fs::read(compat_dir.join("DukkanGamesPort.exe")).unwrap(), b"MZ-port-v1");
    assert!(compat_dir.join("previous-update-backup/manifest.json").is_file());
    assert_eq!(
        fs::read(compat_dir.join("previous-update-backup/DukkanGamesPort.exe")).unwrap(),
        b"MZ-port-084"
    );

    // 3) Re-running with ReBAR ready on Dual-Engine v1.0 also succeeds cleanly and preserves the pre-v1 rollback snapshot.
    let ready_rebar = classify_rebar_status(
        "NVIDIA GeForce RTX 4070",
        0x10de,
        26100,
        true,
        RebarProbe::WindowsGpuUpload,
    );
    let res_v1 = install_verified_port_with_options(
        &client,
        &base,
        "Lhbsh12/dukkangames-port",
        &compat_dir,
        &compat_cfg,
        "en",
        None,
        &kp.pub_raw,
        false,
        PortInstallOptions {
            prefer_v1: Some(true),
            enforce_rebar_for_v1_upgrade: true,
            rebar_override: Some(ready_rebar),
            min_port_version: Some("1.0.0".to_owned()),
        },
        |_| {},
    )
    .await
    .unwrap();
    srv.abort();

    assert_eq!(res_v1.version, "v1.0.0-dukkangames.1");
    assert_eq!(fs::read(compat_dir.join("DukkanGamesPort.exe")).unwrap(), b"MZ-port-v1");
    assert!(compat_dir.join("native/tequila_native.dll").is_file());
    assert!(compat_dir.join("previous-update-backup/manifest.json").is_file());
    assert_eq!(
        fs::read(compat_dir.join("previous-update-backup/DukkanGamesPort.exe")).unwrap(),
        b"MZ-port-084"
    );
}

#[tokio::test]
async fn prefer_compat_never_silently_installs_v1_from_latest_fallback() {
    let kp = TestKeypair::generate();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let base = format!("http://127.0.0.1:{port}");
    let v1_json = format!(
        r#"{{"tag_name":"v1.0.0-dukkangames.1","draft":false,"prerelease":false,"assets":[{{"name":"dukkangames-port-win64.zip","browser_download_url":"{base}/dl/v1.zip","size":10}},{{"name":"SHA256SUMS.txt","browser_download_url":"{base}/dl/v1.sums","size":10}},{{"name":"SHA256SUMS.txt.sig","browser_download_url":"{base}/dl/v1.sig","size":10}}]}}"#
    );
    let srv = tokio::spawn(async move {
        loop {
            let Ok((mut s, _)) = listener.accept().await else { break };
            let latest_body = v1_json.clone();
            tokio::spawn(async move {
                let mut buf = vec![0u8; 4096];
                let n = s.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let path = req.lines().next().and_then(|l| l.split_whitespace().nth(1)).unwrap_or("");
                if path.starts_with("/repos/Lhbsh12/dukkangames-port/releases/latest") {
                    let hdr = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        latest_body.len()
                    );
                    let _ = s.write_all(hdr.as_bytes()).await;
                    let _ = s.write_all(latest_body.as_bytes()).await;
                } else if path.starts_with("/repos/Lhbsh12/dukkangames-port/releases") {
                    let body = format!("[{latest_body}]");
                    let hdr = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = s.write_all(hdr.as_bytes()).await;
                    let _ = s.write_all(body.as_bytes()).await;
                } else {
                    let _ = s.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await;
                }
            });
        }
    });

    let client = Client::new();
    let temp = tempfile::tempdir().unwrap();
    let err = install_verified_port_with_options(
        &client,
        &base,
        "Lhbsh12/dukkangames-port",
        &temp.path().join("CompatOnly"),
        &temp.path().join("cfg.json"),
        "en",
        None,
        &kp.pub_raw,
        false,
        PortInstallOptions {
            prefer_v1: Some(false),
            enforce_rebar_for_v1_upgrade: true,
            rebar_override: None,
            min_port_version: Some("1.0.0".to_owned()),
        },
        |_| {},
    )
    .await
    .unwrap_err();
    srv.abort();
    assert!(
        err.to_string().contains("Compatibility Edition"),
        "expected compatibility refusal, got: {err}"
    );
    assert!(!temp.path().join("CompatOnly/DukkanGamesPort.exe").exists());
}
