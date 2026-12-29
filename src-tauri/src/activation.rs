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

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ActivationReceipt {
    pub version: Option<u32>,
    pub code_prefix: String,
    pub machine_hash: String,
    pub activated_at: String,
    pub issued_at: Option<String>,
    pub signature: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ed25519_sig: Option<String>,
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
    Ok(encode_base64(&raw))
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
        && !receipt.signature.is_empty()
        && has_ed25519_signature(&receipt)
    {
        Some(receipt)
    } else {
        None
    }
}

fn load_legacy_port_receipt_prefix(port_receipt_path: &Path, current_machine_hash: &str) -> Option<String> {
    let bytes = fs::read(port_receipt_path).ok()?;
    let receipt: ActivationReceipt = serde_json::from_slice(&bytes).ok()?;
    if receipt.machine_hash.eq_ignore_ascii_case(current_machine_hash)
        && !receipt.signature.is_empty()
        && !receipt.code_prefix.trim().is_empty()
    {
        Some(receipt.code_prefix)
    } else {
        None
    }
}

/// Resolves an Ed25519-signed cached activation for CDN downloads, automatically healing legacy
/// Setup caches from Port's Ed25519 receipt when present (checking both `port_receipt_path` and
/// any discovered `extra_port_receipts`). Returns `(None, Some(prefix))` if only an older
/// pre-Ed25519 cache/receipt exists so Step 3 prompts for a 1-second same-PC refresh.
pub fn resolve_verified_activation_with_fallbacks(
    setup_cache_path: &Path,
    port_receipt_path: &Path,
    extra_port_receipts: &[PathBuf],
    current_machine_hash: &str,
    default_port_repo: &str,
) -> (Option<CachedActivation>, Option<String>) {
    let legacy_setup = load_cached_activation(setup_cache_path, current_machine_hash);
    if let Some(ref cached) = legacy_setup
        && has_ed25519_signature(&cached.receipt)
    {
        if port_receipt_path.parent().is_some()
            && load_port_receipt_for_machine(port_receipt_path, current_machine_hash).is_none()
            && let Ok(mut encoded) = serde_json::to_vec_pretty(&cached.receipt)
        {
            encoded.push(b'\n');
            let _ = atomic_write_bytes(port_receipt_path, &encoded);
        }
        return (Some(cached.clone()), None);
    }

    let mut receipt_candidates: Vec<&Path> = Vec::with_capacity(1 + extra_port_receipts.len());
    receipt_candidates.push(port_receipt_path);
    for extra in extra_port_receipts {
        if !extra.as_os_str().is_empty() && extra.as_path() != port_receipt_path {
            receipt_candidates.push(extra.as_path());
        }
    }

    for candidate in &receipt_candidates {
        if let Some(port_receipt) = load_port_receipt_for_machine(candidate, current_machine_hash) {
            let mut upgraded = legacy_setup.unwrap_or_else(|| CachedActivation {
                code_prefix: port_receipt.code_prefix.clone(),
                machine_hash: port_receipt.machine_hash.clone(),
                activated_at: port_receipt.activated_at.clone(),
                receipt: port_receipt.clone(),
                release: ReleasePointer {
                    repo: default_port_repo.to_owned(),
                    min_version: "0.8.0".to_owned(),
                },
            });
            upgraded.code_prefix = port_receipt.code_prefix.clone();
            upgraded.machine_hash = port_receipt.machine_hash.clone();
            upgraded.activated_at = port_receipt.activated_at.clone();
            upgraded.receipt = port_receipt.clone();
            if let Ok(mut encoded) = serde_json::to_vec_pretty(&upgraded) {
                encoded.push(b'\n');
                let _ = atomic_write_bytes(setup_cache_path, &encoded);
            }
            if *candidate != port_receipt_path
                && port_receipt_path.parent().is_some()
                && load_port_receipt_for_machine(port_receipt_path, current_machine_hash).is_none()
                && let Ok(mut encoded) = serde_json::to_vec_pretty(&port_receipt)
            {
                encoded.push(b'\n');
                let _ = atomic_write_bytes(port_receipt_path, &encoded);
            }
            return (Some(upgraded), None);
        }
    }

    let legacy_prefix = legacy_setup.map(|c| c.code_prefix).or_else(|| {
        receipt_candidates
            .iter()
            .find_map(|p| load_legacy_port_receipt_prefix(p, current_machine_hash))
    });
    (None, legacy_prefix)
}

pub fn resolve_verified_activation(
    setup_cache_path: &Path,
    port_receipt_path: &Path,
    current_machine_hash: &str,
    default_port_repo: &str,
) -> (Option<CachedActivation>, Option<String>) {
    resolve_verified_activation_with_fallbacks(
        setup_cache_path,
        port_receipt_path,
        &[],
        current_machine_hash,
        default_port_repo,
    )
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

pub fn load_verified_cdn_receipt_with_fallbacks(
    setup_cache_path: &Path,
    port_receipt_path: &Path,
    extra_port_receipts: &[PathBuf],
    current_machine_hash: &str,
    default_port_repo: &str,
) -> Option<ActivationReceipt> {
    resolve_verified_activation_with_fallbacks(
        setup_cache_path,
        port_receipt_path,
        extra_port_receipts,
        current_machine_hash,
        default_port_repo,
    )
    .0
    .map(|cached| cached.receipt)
}

pub fn load_cached_activation(cache_path: &Path, current_machine_hash: &str) -> Option<CachedActivation> {
    let bytes = fs::read(cache_path).ok()?;
    let cached: CachedActivation = serde_json::from_slice(&bytes).ok()?;
    if cached.machine_hash.eq_ignore_ascii_case(current_machine_hash) && !cached.receipt.signature.is_empty() {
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
                activated_at: "2026-12-14T10:00:00Z".to_owned(),
                issued_at: Some("2026-12-14T10:00:00Z".to_owned()),
                signature: "legacy-hmac".to_owned(),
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
            activated_at: "2026-12-15T20:00:00Z".to_owned(),
            issued_at: Some("2026-12-15T20:00:00Z".to_owned()),
            signature: "hmac".to_owned(),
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
    fn heals_setup_cache_from_portable_detected_port_receipt_fallback() {
        let tmp = tempfile::tempdir().unwrap();
        let setup_cache = tmp.path().join("Setup").join("activation.json");
        let default_port_receipt = tmp.path().join("LocalPort").join("activation-receipt.json");
        let detected_port_receipt = tmp.path().join("G_GTA6_Port").join("activation-receipt.json");
        let machine = "d".repeat(64);
        let valid_ed_sig = "e".repeat(128);

        let portable_receipt = ActivationReceipt {
            version: Some(1),
            code_prefix: "DKN-PORT".to_owned(),
            machine_hash: machine.clone(),
            activated_at: "2026-12-20T12:00:00Z".to_owned(),
            issued_at: Some("2026-12-20T12:01:00Z".to_owned()),
            signature: "hmac".to_owned(),
            ed25519_sig: Some(valid_ed_sig.clone()),
        };
        atomic_write_bytes(
            &detected_port_receipt,
            &serde_json::to_vec_pretty(&portable_receipt).unwrap(),
        )
        .unwrap();

        let (resolved, legacy_prefix) = resolve_verified_activation_with_fallbacks(
            &setup_cache,
            &default_port_receipt,
            &[detected_port_receipt.clone()],
            &machine,
            "Lhbsh12/dukkangames-port",
        );
        assert!(legacy_prefix.is_none());
        let cached = resolved.expect("portable detected_port_dir receipt must heal setup_cache");
        assert_eq!(cached.code_prefix, "DKN-PORT");
        assert_eq!(cached.receipt.ed25519_sig.as_deref(), Some(valid_ed_sig.as_str()));
        assert!(load_cached_activation(&setup_cache, &machine).is_some());
        assert!(load_port_receipt_for_machine(&default_port_receipt, &machine).is_some());
    }
}
