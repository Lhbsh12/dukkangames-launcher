use std::{
    env, fs,
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context, Result};
use reqwest::Client;
use serde::{Deserialize, Serialize};

pub const DEFAULT_API_BASE: &str = env!("DUKKAN_SETUP_API_BASE");
pub const WHATSAPP_SUPPORT_BASE: &str = "https://wa.me/962776473265";
const CODE_ALPHABET: &str = "ABCDEFGHJKMNPQRSTUVWXYZ23456789";

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReleasePointer {
    pub repo: String,
    pub min_version: String,
}

pub const MAX_RECEIPT_HEADER_B64_LEN: usize = 1024;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ActivationReceipt {
    pub version: Option<u32>,
    pub code_prefix: String,
    pub machine_hash: String,
    pub activated_at: serde_json::Value,
    #[serde(default)]
    pub issued_at: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ed25519_sig: Option<String>,
}

pub fn value_to_scalar_string(value: &serde_json::Value) -> Option<String> {
    match value {
        serde_json::Value::String(s) => Some(s.clone()),
        serde_json::Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let m = month as u64;
    let d = day as u64;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe as i64 - 719_468
}

fn parse_rfc3339_epoch_secs(raw: &str) -> Option<i64> {
    let s = raw.trim();
    if s.len() < 20 {
        return None;
    }
    let bytes = s.as_bytes();
    if bytes.get(4) != Some(&b'-')
        || bytes.get(7) != Some(&b'-')
        || !matches!(bytes.get(10), Some(b'T' | b't' | b' '))
        || bytes.get(13) != Some(&b':')
        || bytes.get(16) != Some(&b':')
    {
        return None;
    }
    let year: i64 = s.get(0..4)?.parse().ok()?;
    let month: u32 = s.get(5..7)?.parse().ok()?;
    let day: u32 = s.get(8..10)?.parse().ok()?;
    let hour: i64 = s.get(11..13)?.parse().ok()?;
    let minute: i64 = s.get(14..16)?.parse().ok()?;
    let second: i64 = s.get(17..19)?.parse().ok()?;
    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || !(0..=23).contains(&hour)
        || !(0..=59).contains(&minute)
        || !(0..=60).contains(&second)
    {
        return None;
    }
    let mut rest = &s[19..];
    if let Some(after_dot) = rest.strip_prefix('.') {
        let frac_end = after_dot
            .find(|c: char| !c.is_ascii_digit())
            .unwrap_or(after_dot.len());
        if frac_end == 0 {
            return None;
        }
        rest = &after_dot[frac_end..];
    }
    let offset_secs: i64 = if rest.eq_ignore_ascii_case("Z") {
        0
    } else if let Some(sign_byte) = rest.as_bytes().first()
        && (*sign_byte == b'+' || *sign_byte == b'-')
        && rest.len() == 6
        && rest.as_bytes().get(3) == Some(&b':')
    {
        let off_h: i64 = rest.get(1..3)?.parse().ok()?;
        let off_m: i64 = rest.get(4..6)?.parse().ok()?;
        if off_h > 23 || off_m > 59 {
            return None;
        }
        let mag = off_h * 3600 + off_m * 60;
        if *sign_byte == b'+' { mag } else { -mag }
    } else {
        return None;
    };
    let days = days_from_civil(year, month, day);
    Some(days * 86_400 + hour * 3600 + minute * 60 + second - offset_secs)
}

/// Normalizes RFC3339 string or numeric epoch-seconds timestamps to UTC `i64` seconds (`0` if unparseable).
pub fn parse_timestamp_epoch_secs(value: &serde_json::Value) -> i64 {
    match value {
        serde_json::Value::Number(n) => n
            .as_i64()
            .or_else(|| n.as_u64().and_then(|u| i64::try_from(u).ok()))
            .unwrap_or(0),
        serde_json::Value::String(s) => {
            let trimmed = s.trim();
            if let Ok(epoch) = trimmed.parse::<i64>() {
                epoch
            } else {
                parse_rfc3339_epoch_secs(trimmed).unwrap_or(0)
            }
        }
        _ => 0,
    }
}

fn receipt_timestamp_epoch_secs(receipt: &ActivationReceipt) -> i64 {
    let activated = parse_timestamp_epoch_secs(&receipt.activated_at);
    let issued = receipt
        .issued_at
        .as_ref()
        .map(parse_timestamp_epoch_secs)
        .unwrap_or(0);
    activated.max(issued)
}

pub fn encode_base64(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as usize;
        let b1 = *chunk.get(1).unwrap_or(&0) as usize;
        let b2 = *chunk.get(2).unwrap_or(&0) as usize;
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[(triple >> 18) & 0x3f] as char);
        out.push(TABLE[(triple >> 12) & 0x3f] as char);
        out.push(if chunk.len() > 1 { TABLE[(triple >> 6) & 0x3f] as char } else { '=' });
        out.push(if chunk.len() > 2 { TABLE[triple & 0x3f] as char } else { '=' });
    }
    out
}

pub fn encode_receipt_header(receipt: &ActivationReceipt) -> Result<String> {
    let raw = serde_json::to_vec(receipt)?;
    let encoded = encode_base64(&raw);
    anyhow::ensure!(
        encoded.len() <= MAX_RECEIPT_HEADER_B64_LEN,
        "Encoded receipt header exceeds {MAX_RECEIPT_HEADER_B64_LEN} base64 chars (got {})",
        encoded.len()
    );
    Ok(encoded)
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CachedActivation {
    pub code_prefix: String,
    pub machine_hash: String,
    pub activated_at: String,
    pub receipt: ActivationReceipt,
    pub release: ReleasePointer,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ActivationResult {
    pub ok: bool,
    pub status: String,
    pub activated_at: Option<String>,
    pub retry: bool,
    pub code_prefix: Option<String>,
    pub whatsapp_url: Option<String>,
    pub release: Option<ReleasePointer>,
    pub receipt: Option<ActivationReceipt>,
    pub message_en: String,
    pub message_ar: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ActivateApiRequest<'a> {
    code: &'a str,
    machine_hash: &'a str,
    app_version: &'a str,
    os_summary: &'a str,
    gpu_summary: &'a str,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ActivateOkResponse {
    ok: bool,
    activated_at: String,
    #[serde(default)]
    retry: bool,
    receipt: ActivationReceipt,
    release: ReleasePointer,
}

#[derive(Deserialize)]
struct ActivateErrResponse {
    #[serde(default)]
    error: String,
    #[serde(default)]
    code: String,
}

fn map_digit_char(c: char) -> char {
    match c {
        '\u{0660}'..='\u{0669}' => char::from_u32(('0' as u32) + (c as u32 - 0x0660)).unwrap_or(c),
        '\u{06F0}'..='\u{06F9}' => char::from_u32(('0' as u32) + (c as u32 - 0x06F0)).unwrap_or(c),
        _ => c,
    }
}

fn is_ignorable_code_char(c: char) -> bool {
    c.is_whitespace()
        || matches!(
            c,
            '-' | '\u{2010}'..='\u{2015}'
                | '\u{2212}'
                | '\u{200B}'..='\u{200F}'
                | '\u{202A}'..='\u{202E}'
                | '\u{2066}'..='\u{2069}'
                | '\u{FEFF}'
        )
}

fn contains_ambiguous_chars(raw: &str) -> bool {
    let cleaned: String = raw
        .chars()
        .map(map_digit_char)
        .filter(|c| !is_ignorable_code_char(*c))
        .map(|c| c.to_ascii_uppercase())
        .collect();
    let body = cleaned.strip_prefix("DKN").unwrap_or(&cleaned);
    body.chars().any(|c| matches!(c, '0' | 'O' | '1' | 'I' | 'L'))
}

pub fn normalize_activation_code(raw: &str) -> Option<(String, String)> {
    // Convert Arabic-Indic digits and strip whitespace, dashes, and invisible WhatsApp BiDi marks.
    let cleaned: String = raw
        .chars()
        .map(map_digit_char)
        .filter(|c| !is_ignorable_code_char(*c))
        .map(|c| c.to_ascii_uppercase())
        .collect();

    // Scan every "DKN" occurrence safely by Unicode char (never raw byte slicing, avoiding UTF-8 panics
    // on Arabic WhatsApp text) so earlier "DKN" mentions in a message never shadow the real code.
    for (idx, _) in cleaned.match_indices("DKN") {
        let chars: Vec<char> = cleaned[idx..].chars().take(15).collect();
        if chars.len() < 15 {
            continue;
        }
        let body = &chars[3..15];
        if !body.iter().all(|c| c.is_ascii() && CODE_ALPHABET.contains(*c)) {
            continue;
        }
        let b1: String = body[0..4].iter().collect();
        let b2: String = body[4..8].iter().collect();
        let b3: String = body[8..12].iter().collect();
        if b1 == "XXXX" && b2 == "XXXX" && b3 == "XXXX" {
            continue;
        }
        let formatted = format!("DKN-{b1}-{b2}-{b3}");
        let prefix = format!("DKN-{b1}");
        return Some((formatted, prefix));
    }
    None
}

pub fn default_activation_cache_path() -> PathBuf {
    if let Some(override_path) = env::var_os("DUKKAN_SETUP_ACTIVATION_CACHE").filter(|v| !v.is_empty()) {
        return PathBuf::from(override_path);
    }
    let base = env::var_os("LOCALAPPDATA")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(env::temp_dir);
    base.join("DukkanGames").join("Setup").join("activation.json")
}

pub fn default_port_receipt_path() -> PathBuf {
    crate::installer::default_port_config_path()
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join("activation-receipt.json")
}

pub fn sync_receipt_to_port_cache(receipt: &ActivationReceipt) -> Result<()> {
    let dest = default_port_receipt_path();
    let incoming_signed = receipt
        .ed25519_sig
        .as_deref()
        .is_some_and(|s| !s.trim().is_empty());
    // Never clobber an existing Port receipt with a legacy cached receipt that lacks ed25519Sig.
    if !incoming_signed && dest.is_file() {
        return Ok(());
    }
    let mut encoded = serde_json::to_vec_pretty(receipt)?;
    encoded.push(b'\n');
    atomic_write_bytes(&dest, &encoded)
}

fn write_atomic_bytes_with_sync(path: &Path, bytes: &[u8], sync: bool) -> Result<()> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent).with_context(|| format!("Creating directory {}", parent.display()))?;
    let mut tmp = tempfile::Builder::new()
        .prefix(".tmp-dukkan-")
        .tempfile_in(parent)
        .with_context(|| format!("Creating temp file in {}", parent.display()))?;
    std::io::Write::write_all(&mut tmp, bytes)?;
    if sync {
        tmp.as_file().sync_all()?;
    }
    match tmp.persist(path) {
        Ok(_) => Ok(()),
        Err(persist_err) => {
            if path.exists() {
                let _ = fs::remove_file(path);
            }
            persist_err
                .file
                .persist(path)
                .map_err(|e| e.error)
                .with_context(|| format!("Persisting {}", path.display()))?;
            Ok(())
        }
    }
}

pub fn atomic_write_bytes(path: &Path, bytes: &[u8]) -> Result<()> {
    write_atomic_bytes_with_sync(path, bytes, true)
}

pub fn atomic_write_bytes_unsynced(path: &Path, bytes: &[u8]) -> Result<()> {
    write_atomic_bytes_with_sync(path, bytes, false)
}

pub fn has_ed25519_signature(receipt: &ActivationReceipt) -> bool {
    receipt.ed25519_sig.as_deref().is_some_and(|sig| {
        let trimmed = sig.trim();
        trimmed.len() == 128 && trimmed.bytes().all(|b| b.is_ascii_hexdigit())
    })
}

pub fn load_port_receipt_for_machine(
    port_receipt_path: &Path,
    current_machine_hash: &str,
) -> Option<ActivationReceipt> {
    let bytes = fs::read(port_receipt_path).ok()?;
    let receipt: ActivationReceipt = serde_json::from_slice(&bytes).ok()?;
    if receipt.machine_hash.eq_ignore_ascii_case(current_machine_hash)
        && has_ed25519_signature(&receipt)
    {
        Some(receipt)
    } else {
        None
    }
}

/// Resolves the newest Ed25519-signed activation across Setup cache, Port AppData receipt, and
/// optional portable install-dir receipt, performing anti-downgrade atomic heals so an older
/// valid receipt never overwrites a newer one. Returns `(None, Some(prefix))` if only an older
/// pre-Ed25519 cache exists so Step 2 prompts for a 1-second same-PC refresh.
pub fn resolve_verified_activation_with_portable(
    setup_cache_path: &Path,
    port_receipt_path: &Path,
    portable_receipt_path: Option<&Path>,
    current_machine_hash: &str,
    default_port_repo: &str,
) -> (Option<CachedActivation>, Option<String>) {
    let legacy_setup = load_cached_activation(setup_cache_path, current_machine_hash);
    let setup_ed = legacy_setup
        .as_ref()
        .filter(|cached| has_ed25519_signature(&cached.receipt))
        .map(|cached| (receipt_timestamp_epoch_secs(&cached.receipt), cached.receipt.clone()));
    let port_ed = load_port_receipt_for_machine(port_receipt_path, current_machine_hash)
        .map(|receipt| (receipt_timestamp_epoch_secs(&receipt), receipt));
    let portable_ed = portable_receipt_path
        .and_then(|p| load_port_receipt_for_machine(p, current_machine_hash))
        .map(|receipt| (receipt_timestamp_epoch_secs(&receipt), receipt));

    let mut best: Option<(i64, ActivationReceipt)> = None;
    for candidate in [setup_ed.as_ref(), port_ed.as_ref(), portable_ed.as_ref()]
        .into_iter()
        .flatten()
    {
        if best.as_ref().is_none_or(|(best_ts, _)| candidate.0 > *best_ts) {
            best = Some((candidate.0, candidate.1.clone()));
        }
    }

    let Some((best_ts, best_receipt)) = best else {
        return (None, legacy_setup.map(|c| c.code_prefix));
    };

    let activated_str = value_to_scalar_string(&best_receipt.activated_at).unwrap_or_default();
    let mut upgraded = legacy_setup.clone().unwrap_or_else(|| CachedActivation {
        code_prefix: best_receipt.code_prefix.clone(),
        machine_hash: best_receipt.machine_hash.clone(),
        activated_at: activated_str.clone(),
        receipt: best_receipt.clone(),
        release: ReleasePointer {
            repo: default_port_repo.to_owned(),
            min_version: "0.8.0".to_owned(),
        },
    });
    upgraded.code_prefix = best_receipt.code_prefix.clone();
    upgraded.machine_hash = best_receipt.machine_hash.clone();
    upgraded.activated_at = activated_str;
    upgraded.receipt = best_receipt.clone();

    if setup_cache_path.parent().is_some()
        && setup_ed.as_ref().is_none_or(|(ts, _)| *ts < best_ts)
        && let Ok(mut encoded) = serde_json::to_vec_pretty(&upgraded)
    {
        encoded.push(b'\n');
        let _ = atomic_write_bytes(setup_cache_path, &encoded);
    }

    let receipt_bytes = serde_json::to_vec_pretty(&best_receipt).ok().map(|mut b| {
        b.push(b'\n');
        b
    });
    if let Some(encoded) = &receipt_bytes {
        if port_receipt_path.parent().is_some()
            && port_ed.as_ref().is_none_or(|(ts, _)| *ts < best_ts)
        {
            let _ = atomic_write_bytes(port_receipt_path, encoded);
        }
        if let Some(portable_path) = portable_receipt_path
            && portable_path.parent().is_some()
            && portable_ed.as_ref().is_none_or(|(ts, _)| *ts < best_ts)
        {
            let _ = atomic_write_bytes(portable_path, encoded);
        }
    }

    (Some(upgraded), None)
}

pub fn resolve_verified_activation(
    setup_cache_path: &Path,
    port_receipt_path: &Path,
    current_machine_hash: &str,
    default_port_repo: &str,
) -> (Option<CachedActivation>, Option<String>) {
    resolve_verified_activation_with_portable(
        setup_cache_path,
        port_receipt_path,
        None,
        current_machine_hash,
        default_port_repo,
    )
}

pub fn legacy_receipt_candidates() -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Some(appdata) = env::var_os("APPDATA").filter(|v| !v.is_empty()).map(PathBuf::from) {
        out.push(appdata.join("com.dukkangames.port").join("activation-receipt.json"));
    }
    let install_dir = crate::installer::default_port_install_dir();
    if let Ok(raw) = fs::read_to_string(install_dir.join("launcher-config.json"))
        && let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw)
        && let Some(game_dir) = val["paths"]["gameDir"].as_str().filter(|s| !s.trim().is_empty())
        && let Some(parent) = Path::new(game_dir).parent()
    {
        out.push(parent.join("DukkanGames Port").join("activation-receipt.json"));
    }
    if let Ok(raw) = fs::read_to_string(install_dir.join("bridge-prefs.json"))
        && let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw)
    {
        for key in ["activation_receipt_path", "port_install_dir"] {
            if let Some(s) = val[key].as_str().filter(|v| !v.trim().is_empty()) {
                let p = PathBuf::from(s);
                let cand = if key == "port_install_dir" {
                    p.join("activation-receipt.json")
                } else {
                    p
                };
                if !out.contains(&cand) {
                    out.push(cand);
                }
            }
        }
    }
    out
}

pub fn resolve_verified_activation_with_extras(
    setup_cache_path: &Path,
    port_receipt_path: &Path,
    extras: &[PathBuf],
    current_machine_hash: &str,
    default_port_repo: &str,
) -> (Option<CachedActivation>, Option<String>) {
    let (mut best, mut legacy_prefix) = resolve_verified_activation(
        setup_cache_path,
        port_receipt_path,
        current_machine_hash,
        default_port_repo,
    );
    let mut best_ts = best
        .as_ref()
        .map(|c| receipt_timestamp_epoch_secs(&c.receipt))
        .unwrap_or(i64::MIN);
    for extra in extras {
        if let Some(receipt) = load_port_receipt_for_machine(extra, current_machine_hash) {
            let ts = receipt_timestamp_epoch_secs(&receipt);
            if best.is_none() || ts > best_ts {
                let activated_str = value_to_scalar_string(&receipt.activated_at).unwrap_or_default();
                let healed = CachedActivation {
                    code_prefix: receipt.code_prefix.clone(),
                    machine_hash: receipt.machine_hash.clone(),
                    activated_at: activated_str,
                    receipt: receipt.clone(),
                    release: ReleasePointer {
                        repo: default_port_repo.to_owned(),
                        min_version: "0.8.0".to_owned(),
                    },
                };
                if let Ok(mut encoded) = serde_json::to_vec_pretty(&healed) {
                    encoded.push(b'\n');
                    let _ = atomic_write_bytes(setup_cache_path, &encoded);
                }
                if let Ok(mut rbytes) = serde_json::to_vec_pretty(&receipt) {
                    rbytes.push(b'\n');
                    let _ = atomic_write_bytes(port_receipt_path, &rbytes);
                }
                best = Some(healed);
                best_ts = ts;
                legacy_prefix = None;
            }
        }
    }
    (best, legacy_prefix)
}

pub fn load_verified_cdn_receipt(
    setup_cache_path: &Path,
    port_receipt_path: &Path,
    current_machine_hash: &str,
    default_port_repo: &str,
) -> Option<ActivationReceipt> {
    resolve_verified_activation(
        setup_cache_path,
        port_receipt_path,
        current_machine_hash,
        default_port_repo,
    )
    .0
    .map(|cached| cached.receipt)
}

pub fn load_cached_activation(cache_path: &Path, current_machine_hash: &str) -> Option<CachedActivation> {
    let bytes = fs::read(cache_path).ok()?;
    let cached: CachedActivation = serde_json::from_slice(&bytes).ok()?;
    let has_sig = has_ed25519_signature(&cached.receipt)
        || cached
            .receipt
            .signature
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty());
    if cached.machine_hash.eq_ignore_ascii_case(current_machine_hash) && has_sig {
        Some(cached)
    } else {
        None
    }
}

pub fn build_whatsapp_support_url(code_prefix: &str) -> String {
    let clean_prefix: String = code_prefix
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
        .take(12)
        .collect();
    let msg = format!(
        "Hello Dukkan Support, please help reset 1-PC binding for launcher code prefix: {clean_prefix}"
    );
    let encoded: String = msg
        .bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (b as char).to_string()
            }
            b' ' => "%20".to_owned(),
            other => format!("%{:02X}", other),
        })
        .collect();
    format!("{WHATSAPP_SUPPORT_BASE}?text={encoded}")
}

pub async fn activate_code_with_api(
    client: &Client,
    api_base: &str,
    cache_path: &Path,
    raw_code: &str,
    machine_hash: &str,
    app_version: &str,
    os_summary: &str,
    gpu_summary: &str,
) -> ActivationResult {
    let Some((formatted, prefix)) = normalize_activation_code(raw_code) else {
        let has_ambiguous = contains_ambiguous_chars(raw_code);
        return ActivationResult {
            ok: false,
            status: "invalid_code".to_owned(),
            activated_at: None,
            retry: false,
            code_prefix: None,
            whatsapp_url: Some(WHATSAPP_SUPPORT_BASE.to_owned()),
            release: None,
            receipt: None,
            message_en: if has_ambiguous {
                "Invalid character in code — Dukkan codes never use 0, O, 1, I, or L. Try copying & pasting directly from WhatsApp."
                    .to_owned()
            } else {
                "Invalid code format. Paste the full code like DKN-XXXX-XXXX-XXXX.".to_owned()
            },
            message_ar: if has_ambiguous {
                "الكود يحتوي على حرف غير صحيح — أكواد دكّان لا تحتوي أبداً على (0 أو O أو 1 أو I أو L). جرّب نسخه ولصقه مباشرة من واتساب."
                    .to_owned()
            } else {
                "صيغة الكود غير مكتملة. الصق الكود كاملاً بالشكل: DKN-XXXX-XXXX-XXXX.".to_owned()
            },
        };
    };

    let endpoint = format!("{}/api/launcher/activate", api_base.trim_end_matches('/'));
    let payload = ActivateApiRequest {
        code: &formatted,
        machine_hash,
        app_version,
        os_summary,
        gpu_summary,
    };

    let resp = match client
        .post(&endpoint)
        .timeout(Duration::from_secs(15))
        .json(&payload)
        .send()
        .await
    {
        Ok(r) => r,
        Err(_) => {
            return ActivationResult {
                ok: false,
                status: "network_error".to_owned(),
                activated_at: None,
                retry: false,
                code_prefix: Some(prefix),
                whatsapp_url: Some(WHATSAPP_SUPPORT_BASE.to_owned()),
                release: None,
                receipt: None,
                message_en: "Could not reach activation server. Check your internet connection and try again.".to_owned(),
                message_ar: "تعذر الاتصال بخادم التفعيل. تحقق من الاتصال بالإنترنت ثم أعد المحاولة.".to_owned(),
            };
        }
    };

    let status_code = resp.status();
    let body_text = resp.text().await.unwrap_or_default();

    if status_code.is_success() {
        match serde_json::from_str::<ActivateOkResponse>(&body_text) {
            Ok(ok_body) if ok_body.ok => {
                let cached = CachedActivation {
                    code_prefix: prefix.clone(),
                    machine_hash: machine_hash.to_owned(),
                    activated_at: ok_body.activated_at.clone(),
                    receipt: ok_body.receipt.clone(),
                    release: ok_body.release.clone(),
                };
                if let Ok(encoded) = serde_json::to_vec_pretty(&cached) {
                    let _ = atomic_write_bytes(cache_path, &encoded);
                }
                let _ = sync_receipt_to_port_cache(&ok_body.receipt);
                let retry = ok_body.retry;
                return ActivationResult {
                    ok: true,
                    status: "activated".to_owned(),
                    activated_at: Some(ok_body.activated_at),
                    retry,
                    code_prefix: Some(prefix),
                    whatsapp_url: None,
                    release: Some(ok_body.release),
                    receipt: Some(ok_body.receipt),
                    message_en: if retry {
                        "Activation verified for this PC (same-PC retry).".to_owned()
                    } else {
                        "Activation code verified and bound to this PC.".to_owned()
                    },
                    message_ar: if retry {
                        "تم التحقق من التفعيل لهذا الجهاز بنجاح.".to_owned()
                    } else {
                        "تم تفعيل الكود وربطه بهذا الجهاز بنجاح.".to_owned()
                    },
                };
            }
            _ => {
                return ActivationResult {
                    ok: false,
                    status: "network_error".to_owned(),
                    activated_at: None,
                    retry: false,
                    code_prefix: Some(prefix),
                    whatsapp_url: Some(WHATSAPP_SUPPORT_BASE.to_owned()),
                    release: None,
                    receipt: None,
                    message_en: "Unexpected activation server response.".to_owned(),
                    message_ar: "استجابة غير متوقعة من خادم التفعيل.".to_owned(),
                };
            }
        }
    }

    let err_body: ActivateErrResponse = serde_json::from_str(&body_text).unwrap_or(ActivateErrResponse {
        error: String::new(),
        code: String::new(),
    });
    let err_tag = if !err_body.error.is_empty() {
        err_body.error.as_str()
    } else {
        err_body.code.as_str()
    };

    if status_code.as_u16() == 409 || err_tag == "bound_to_other_pc" {
        return ActivationResult {
            ok: false,
            status: "bound_to_other_pc".to_owned(),
            activated_at: None,
            retry: false,
            code_prefix: Some(prefix.clone()),
            whatsapp_url: Some(build_whatsapp_support_url(&prefix)),
            release: None,
            receipt: None,
            message_en: format!(
                "This code ({prefix}-…) is already linked to another PC. Contact Dukkan Support on WhatsApp to request a PC binding reset."
            ),
            message_ar: format!(
                "هذا الكود ({prefix}-…) مرتبط مسبقاً بجهاز آخر. تواصل مع دعم دكّان عبر واتساب لإعادة ربط الجهاز."
            ),
        };
    }

    if status_code.as_u16() == 403 || err_tag == "revoked" {
        return ActivationResult {
            ok: false,
            status: "revoked".to_owned(),
            activated_at: None,
            retry: false,
            code_prefix: Some(prefix.clone()),
            whatsapp_url: Some(build_whatsapp_support_url(&prefix)),
            release: None,
            receipt: None,
            message_en: "This activation code has been revoked. Contact Dukkan Support on WhatsApp.".to_owned(),
            message_ar: "تم إيقاف كود التفعيل هذا. يرجى التواصل مع دعم دكّان عبر واتساب.".to_owned(),
        };
    }

    if status_code.as_u16() == 429 || err_tag == "rate_limited" {
        return ActivationResult {
            ok: false,
            status: "rate_limited".to_owned(),
            activated_at: None,
            retry: false,
            code_prefix: Some(prefix),
            whatsapp_url: Some(WHATSAPP_SUPPORT_BASE.to_owned()),
            release: None,
            receipt: None,
            message_en: "Too many activation attempts. Please wait a few minutes and try again.".to_owned(),
            message_ar: "عدد محاولات التفعيل كبير جداً. انتظر بضع دقائق ثم أعد المحاولة.".to_owned(),
        };
    }

    if status_code.as_u16() == 404 || err_tag == "invalid_code" {
        return ActivationResult {
            ok: false,
            status: "invalid_code".to_owned(),
            activated_at: None,
            retry: false,
            code_prefix: Some(prefix),
            whatsapp_url: Some(WHATSAPP_SUPPORT_BASE.to_owned()),
            release: None,
            receipt: None,
            message_en: "Activation code was not recognized. Double-check the characters and try again.".to_owned(),
            message_ar: "كود التفعيل غير صحيح. تأكد من الأحرف والأرقام وأعد المحاولة.".to_owned(),
        };
    }

    ActivationResult {
        ok: false,
        status: "network_error".to_owned(),
        activated_at: None,
        retry: false,
        code_prefix: Some(prefix),
        whatsapp_url: Some(WHATSAPP_SUPPORT_BASE.to_owned()),
        release: None,
        receipt: None,
        message_en: format!("Activation server error ({}). Please retry shortly.", status_code.as_u16()),
        message_ar: "حدث خطأ مؤقت في خادم التفعيل. أعد المحاولة بعد قليل.".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_crockford_codes_and_rejects_ambiguous_chars() {
        assert_eq!(
            normalize_activation_code(" dkn abcd 2345 efgh "),
            Some(("DKN-ABCD-2345-EFGH".to_owned(), "DKN-ABCD".to_owned()))
        );
        // Handles Arabic-Indic digits, Unicode dashes, BiDi marks, and pasted WhatsApp text
        assert_eq!(
            normalize_activation_code("كود التفعيل:\u{200F} DKN–ABCD—٢٣٤٥−EFGH\u{200E}"),
            Some(("DKN-ABCD-2345-EFGH".to_owned(), "DKN-ABCD".to_owned()))
        );
        // Reject ambiguous 0/O/1/I/L
        assert_eq!(normalize_activation_code("DKN-O1IL-2345-ABCD"), None);
        assert!(contains_ambiguous_chars("DKN-0O1I-2345-ABCD"));
        assert_eq!(normalize_activation_code("DKN-SHORT"), None);
        // Must NEVER panic on UTF-8 multi-byte Arabic characters crossing byte offset 15
        assert_eq!(normalize_activation_code("DKN-ABCDE مرحبا بكم"), None);
        // Must skip earlier "DKN" mentions and DKN-XXXX-XXXX-XXXX placeholders
        assert_eq!(
            normalize_activation_code("Dukkan (DKN) Example: DKN-XXXX-XXXX-XXXX -> Yours: DKN-ABCD-2345-EFGH enjoy!"),
            Some(("DKN-ABCD-2345-EFGH".to_owned(), "DKN-ABCD".to_owned()))
        );
        assert_eq!(normalize_activation_code("DKN-XXXX-XXXX-XXXX"), None);
    }

    #[test]
    fn whatsapp_url_contains_prefix_only_never_full_code() {
        let url = build_whatsapp_support_url("DKN-ABCD");
        assert!(url.starts_with("https://wa.me/962776473265?text="));
        assert!(url.contains("DKN-ABCD"));
        assert!(!url.contains("2345"));
    }

    #[test]
    fn receipt_preserves_ed25519_sig_and_encodes_base64_header() {
        let json_str = r#"{"version":1,"codePrefix":"DKN-ABCD","machineHash":"aaaa","activatedAt":"2026-12-14T00:00:00Z","issuedAt":"2026-12-14T00:01:00Z","signature":"hmac","ed25519Sig":"deadbeef"}"#;
        let parsed: ActivationReceipt = serde_json::from_str(json_str).unwrap();
        assert_eq!(parsed.ed25519_sig.as_deref(), Some("deadbeef"));
        let b64 = encode_receipt_header(&parsed).unwrap();
        assert!(b64.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '/' | '=')));
        assert_eq!(encode_base64(b"hi"), "aGk=");
        assert_eq!(encode_base64(b"hey"), "aGV5");
        assert_eq!(encode_base64(b"h"), "aA==");
    }

    #[test]
    fn heals_legacy_setup_cache_from_ed25519_port_receipt_or_requires_refresh() {
        let tmp = tempfile::tempdir().unwrap();
        let setup_cache = tmp.path().join("Setup").join("activation.json");
        let port_receipt = tmp.path().join("Port").join("activation-receipt.json");
        let machine = "a".repeat(64);
        let valid_ed_sig = "b".repeat(128);

        let legacy = CachedActivation {
            code_prefix: "DKN-OLD1".to_owned(),
            machine_hash: machine.clone(),
            activated_at: "2026-12-14T10:00:00Z".to_owned(),
            receipt: ActivationReceipt {
                version: Some(1),
                code_prefix: "DKN-OLD1".to_owned(),
                machine_hash: machine.clone(),
                activated_at: serde_json::json!("2026-12-14T10:00:00Z"),
                issued_at: Some(serde_json::json!("2026-12-14T10:00:00Z")),
                signature: Some("legacy-hmac".to_owned()),
                ed25519_sig: None,
            },
            release: ReleasePointer {
                repo: "Lhbsh12/dukkangames-port".to_owned(),
                min_version: "0.7.5".to_owned(),
            },
        };
        atomic_write_bytes(&setup_cache, &serde_json::to_vec_pretty(&legacy).unwrap()).unwrap();

        // Without Port Ed25519 receipt, legacy cache must NOT authorize CDN download and exposes prefix for prompt.
        let (resolved_none, legacy_prefix) = resolve_verified_activation(
            &setup_cache,
            &port_receipt,
            &machine,
            "Lhbsh12/dukkangames-port",
        );
        assert!(resolved_none.is_none());
        assert_eq!(legacy_prefix.as_deref(), Some("DKN-OLD1"));
        assert!(load_verified_cdn_receipt(&setup_cache, &port_receipt, &machine, "Lhbsh12/dukkangames-port").is_none());

        // Different machine Port receipt must be ignored cleanly.
        let other_port = ActivationReceipt {
            version: Some(1),
            code_prefix: "DKN-OTHR".to_owned(),
            machine_hash: "c".repeat(64),
            activated_at: serde_json::json!("2026-12-15T20:00:00Z"),
            issued_at: Some(serde_json::json!("2026-12-15T20:00:00Z")),
            signature: Some("hmac".to_owned()),
            ed25519_sig: Some(valid_ed_sig.clone()),
        };
        atomic_write_bytes(&port_receipt, &serde_json::to_vec_pretty(&other_port).unwrap()).unwrap();
        assert!(load_verified_cdn_receipt(&setup_cache, &port_receipt, &machine, "Lhbsh12/dukkangames-port").is_none());

        // Valid Ed25519 Port receipt for THIS machine heals Setup/activation.json automatically.
        let fresh_port = ActivationReceipt {
            machine_hash: machine.clone(),
            code_prefix: "DKN-NEW2".to_owned(),
            ed25519_sig: Some(valid_ed_sig.clone()),
            ..other_port
        };
        atomic_write_bytes(&port_receipt, &serde_json::to_vec_pretty(&fresh_port).unwrap()).unwrap();
        let (healed, prefix_after) = resolve_verified_activation(
            &setup_cache,
            &port_receipt,
            &machine,
            "Lhbsh12/dukkangames-port",
        );
        assert!(prefix_after.is_none());
        let healed = healed.expect("Ed25519 Port receipt must heal Setup cache");
        assert_eq!(healed.receipt.ed25519_sig.as_deref(), Some(valid_ed_sig.as_str()));
        let persisted = load_cached_activation(&setup_cache, &machine).unwrap();
        assert_eq!(persisted.receipt.ed25519_sig.as_deref(), Some(valid_ed_sig.as_str()));
    }

    #[test]
    fn omitted_signature_deserializes_and_skips_serializing() {
        let json_str = r#"{"version":1,"codePrefix":"DKN-NOSG","machineHash":"aaaa","activatedAt":"2026-12-14T00:00:00Z","ed25519Sig":"deadbeef"}"#;
        let parsed: ActivationReceipt = serde_json::from_str(json_str).unwrap();
        assert!(parsed.signature.is_none());
        assert!(parsed.issued_at.is_none());
        let encoded = serde_json::to_string(&parsed).unwrap();
        assert!(!encoded.contains("\"signature\""));
    }

    #[test]
    fn normalizes_json_value_timestamps_safely() {
        assert_eq!(parse_timestamp_epoch_secs(&serde_json::json!(1_700_000_000_i64)), 1_700_000_000);
        assert_eq!(parse_timestamp_epoch_secs(&serde_json::json!("1700000000")), 1_700_000_000);
        assert_eq!(parse_timestamp_epoch_secs(&serde_json::json!("1970-01-01T00:00:05Z")), 5);
        assert_eq!(parse_timestamp_epoch_secs(&serde_json::json!("2026-12-14T01:00:00+01:00")),
            parse_timestamp_epoch_secs(&serde_json::json!("2026-12-14T00:00:00Z")));
        assert_eq!(parse_timestamp_epoch_secs(&serde_json::json!("not-a-timestamp")), 0);
        assert_eq!(parse_timestamp_epoch_secs(&serde_json::json!(null)), 0);
    }

    #[test]
    fn encode_receipt_header_enforces_1024_base64_limit() {
        let small = ActivationReceipt {
            version: Some(1),
            code_prefix: "DKN-ABCD".to_owned(),
            machine_hash: "a".repeat(64),
            activated_at: serde_json::json!("2026-12-14T00:00:00Z"),
            issued_at: None,
            signature: None,
            ed25519_sig: Some("b".repeat(128)),
        };
        let encoded = encode_receipt_header(&small).unwrap();
        assert!(encoded.len() <= MAX_RECEIPT_HEADER_B64_LEN);

        let oversized = ActivationReceipt {
            code_prefix: "X".repeat(900),
            ..small
        };
        assert!(encode_receipt_header(&oversized).is_err());
    }

    #[test]
    fn three_path_resolution_heals_older_copies_without_downgrade() {
        let tmp = tempfile::tempdir().unwrap();
        let setup_cache = tmp.path().join("Setup").join("activation.json");
        let port_receipt = tmp.path().join("Port").join("activation-receipt.json");
        let portable_receipt = tmp.path().join("Portable").join("activation-receipt.json");
        let machine = "a".repeat(64);
        let sig = "b".repeat(128);

        let older = ActivationReceipt {
            version: Some(1),
            code_prefix: "DKN-OLD1".to_owned(),
            machine_hash: machine.clone(),
            activated_at: serde_json::json!(1_700_000_100_i64),
            issued_at: None,
            signature: None,
            ed25519_sig: Some(sig.clone()),
        };
        let newer = ActivationReceipt {
            code_prefix: "DKN-NEW2".to_owned(),
            activated_at: serde_json::json!(1_700_000_500_i64),
            ..older.clone()
        };

        atomic_write_bytes(&port_receipt, &serde_json::to_vec_pretty(&older).unwrap()).unwrap();
        atomic_write_bytes(&portable_receipt, &serde_json::to_vec_pretty(&newer).unwrap()).unwrap();

        let (resolved, _) = resolve_verified_activation_with_portable(
            &setup_cache,
            &port_receipt,
            Some(&portable_receipt),
            &machine,
            "Lhbsh12/dukkangames-port",
        );
        let resolved = resolved.expect("must select newest valid Ed25519 receipt");
        assert_eq!(resolved.code_prefix, "DKN-NEW2");

        // Older port receipt must have been healed upward to DKN-NEW2.
        let healed_port = load_port_receipt_for_machine(&port_receipt, &machine).unwrap();
        assert_eq!(healed_port.code_prefix, "DKN-NEW2");

        // Setup cache must also contain DKN-NEW2.
        let healed_setup = load_cached_activation(&setup_cache, &machine).unwrap();
        assert_eq!(healed_setup.code_prefix, "DKN-NEW2");

        // Calling again with an older portable receipt must NOT downgrade setup or port.
        atomic_write_bytes(&portable_receipt, &serde_json::to_vec_pretty(&older).unwrap()).unwrap();
        let (still_new, _) = resolve_verified_activation_with_portable(
            &setup_cache,
            &port_receipt,
            Some(&portable_receipt),
            &machine,
            "Lhbsh12/dukkangames-port",
        );
        assert_eq!(still_new.unwrap().code_prefix, "DKN-NEW2");
        assert_eq!(
            load_port_receipt_for_machine(&portable_receipt, &machine)
                .unwrap()
                .code_prefix,
            "DKN-NEW2"
        );
    }
}
