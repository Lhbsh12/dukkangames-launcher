use std::{
    env, fs,
    io::Write,
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context, Result, anyhow, bail, ensure};
use reqwest::blocking::Client;
use ring::signature::{ED25519, UnparsedPublicKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tempfile::NamedTempFile;

use crate::{dukkan_config, hardware, updater};

const ACTIVATE_API_URL: &str = "https://dukkangames.com/api/launcher/activate";
const WHATSAPP_SUPPORT_BASE: &str = "https://wa.me/962776473265";

/// Ed25519 public key matching `dukkangames.com` backend `ActivationReceipt.ed25519Sig`.
pub const RECEIPT_ED25519_PUBLIC_KEY: [u8; 32] = [
    0x40, 0xcb, 0x90, 0x89, 0xb0, 0xdf, 0xf0, 0x7f, 0x6a, 0xb5, 0x7f, 0x72, 0x2e, 0xca, 0xa4, 0xde,
    0x90, 0xef, 0xa9, 0x64, 0x9f, 0x13, 0x33, 0xdf, 0x6a, 0xe4, 0xf4, 0x11, 0xa8, 0xa3, 0x07, 0x09,
];

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ActivationReceipt {
    #[serde(default = "default_version")]
    pub version: u32,
    pub code_prefix: String,
    pub machine_hash: String,
    pub activated_at: serde_json::Value,
    #[serde(default)]
    pub issued_at: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature: Option<String>,
    #[serde(default)]
    pub ed25519_sig: Option<String>,
}

fn default_version() -> u32 {
    1
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ActivationStatus {
    pub valid: bool,
    pub reason: String,
    pub code_prefix: Option<String>,
    pub activated_at: Option<String>,
    pub receipt_path: String,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PortActivationResult {
    pub ok: bool,
    pub status: String,
    pub activated_at: Option<String>,
    pub retry: bool,
    pub code_prefix: Option<String>,
    pub whatsapp_url: Option<String>,
    pub message_en: String,
    pub message_ar: String,
    pub activation: ActivationStatus,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ActivateRequest<'a> {
    code: &'a str,
    machine_hash: &'a str,
    app_version: &'a str,
    os_summary: &'a str,
    gpu_summary: &'a str,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ActivateOkResponse {
    #[serde(default)]
    ok: bool,
    #[serde(default)]
    activated_at: Option<serde_json::Value>,
    #[serde(default)]
    retry: Option<bool>,
    #[serde(default)]
    receipt: Option<ActivationReceipt>,
}

#[derive(Deserialize)]
struct ActivateErrResponse {
    #[serde(default)]
    error: String,
    #[serde(default)]
    code: String,
}

impl ActivationStatus {
    fn invalid(reason: impl Into<String>, receipt_path: &Path) -> Self {
        Self {
            valid: false,
            reason: reason.into(),
            code_prefix: None,
            activated_at: None,
            receipt_path: receipt_path.display().to_string(),
        }
    }
}

pub fn default_receipt_path(base: Option<&Path>) -> Option<PathBuf> {
    if let Some(override_path) = env::var_os("DUKKAN_PORT_RECEIPT").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(override_path));
    }
    if let Some(cfg_path) = dukkan_config::default_config_path()
        && let Some(parent) = cfg_path.parent()
    {
        let primary = parent.join("activation-receipt.json");
        if primary.is_file() || base.is_none() {
            return Some(primary);
        }
        if let Some(b) = base {
            let beside = b.join("activation-receipt.json");
            if beside.is_file() {
                return Some(beside);
            }
        }
        return Some(primary);
    }
    base.map(|b| b.join("activation-receipt.json"))
}

pub fn compute_machine_hash(machine_guid: &str, smbios_uuid: &str) -> Result<String> {
    let guid = machine_guid.trim().to_ascii_lowercase();
    let uuid = smbios_uuid.trim().to_ascii_lowercase();
    ensure!(
        !guid.is_empty() && guid != "unavailable",
        "MachineGuid unavailable"
    );
    ensure!(!uuid.is_empty(), "SMBIOS UUID token unavailable");
    let material = format!("dukkan-pc-v1:{guid}|{uuid}");
    let digest = Sha256::digest(material.as_bytes());
    Ok(hex_encode(&digest))
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

fn decode_hex_bytes(input: &str) -> Result<Vec<u8>> {
    let clean = input.trim();
    ensure!(clean.len() % 2 == 0 && !clean.is_empty(), "Invalid hex length");
    let mut out = Vec::with_capacity(clean.len() / 2);
    for pair in clean.as_bytes().chunks_exact(2) {
        let hi = (pair[0] as char)
            .to_digit(16)
            .ok_or_else(|| anyhow!("Invalid hex digit"))?;
        let lo = (pair[1] as char)
            .to_digit(16)
            .ok_or_else(|| anyhow!("Invalid hex digit"))?;
        out.push(((hi << 4) | lo) as u8);
    }
    Ok(out)
}

pub fn parse_smbios_type1_uuid(raw: &[u8]) -> Option<String> {
    if raw.len() < 12 {
        return None;
    }
    let declared_len = u32::from_le_bytes([raw[4], raw[5], raw[6], raw[7]]) as usize;
    let table_end = raw.len().min(8usize.saturating_add(declared_len));
    let mut pos = 8usize;

    while pos + 4 <= table_end {
        let stype = raw[pos];
        let slen = raw[pos + 1] as usize;
        if slen < 4 || pos + slen > table_end {
            break;
        }
        if stype == 1 && slen >= 24 {
            let u = &raw[pos + 8..pos + 24];
            if u.iter().any(|&b| b != 0x00) && u.iter().any(|&b| b != 0xff) {
                return Some(format!(
                    "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
                    u[3], u[2], u[1], u[0],
                    u[5], u[4],
                    u[7], u[6],
                    u[8], u[9],
                    u[10], u[11], u[12], u[13], u[14], u[15]
                ));
            }
        }
        if stype == 127 {
            break;
        }
        let mut next = pos + slen;
        while next + 1 < table_end && !(raw[next] == 0 && raw[next + 1] == 0) {
            next += 1;
        }
        if next + 1 >= table_end {
            break;
        }
        pos = next + 2;
    }
    None
}

#[cfg(windows)]
fn read_machine_guid() -> Result<String> {
    use windows::{
        Win32::Foundation::ERROR_SUCCESS,
        Win32::System::Registry::{
            HKEY, HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_64KEY, REG_VALUE_TYPE, RegCloseKey,
            RegOpenKeyExW, RegQueryValueExW,
        },
        core::w,
    };

    unsafe {
        let mut hkey = HKEY::default();
        let status = RegOpenKeyExW(
            HKEY_LOCAL_MACHINE,
            w!("SOFTWARE\\Microsoft\\Cryptography"),
            Some(0),
            KEY_READ | KEY_WOW64_64KEY,
            &mut hkey,
        );
        ensure!(
            status == ERROR_SUCCESS,
            "Failed opening Cryptography registry key: {status:?}"
        );

        let mut buf_bytes = vec![0u8; 512];
        let mut size = buf_bytes.len() as u32;
        let mut val_type = REG_VALUE_TYPE::default();
        let qstatus = RegQueryValueExW(
            hkey,
            w!("MachineGuid"),
            None,
            Some(&mut val_type),
            Some(buf_bytes.as_mut_ptr()),
            Some(&mut size),
        );
        let _ = RegCloseKey(hkey);
        ensure!(
            qstatus == ERROR_SUCCESS,
            "Failed reading MachineGuid registry value: {qstatus:?}"
        );

        let units: Vec<u16> = buf_bytes[..size as usize]
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        let text = String::from_utf16_lossy(&units)
            .trim_end_matches('\0')
            .trim()
            .to_owned();
        ensure!(!text.is_empty(), "Registry MachineGuid is empty");
        Ok(text)
    }
}

#[cfg(not(windows))]
fn read_machine_guid() -> Result<String> {
    bail!("Windows MachineGuid unavailable")
}

#[cfg(windows)]
fn read_smbios_uuid() -> Option<String> {
    use windows::Win32::System::SystemInformation::{FIRMWARE_TABLE_PROVIDER, GetSystemFirmwareTable};

    const RSMB: FIRMWARE_TABLE_PROVIDER = FIRMWARE_TABLE_PROVIDER(0x5253_4D42);
    unsafe {
        let needed = GetSystemFirmwareTable(RSMB, 0, None);
        if needed == 0 || needed > 1024 * 1024 {
            return None;
        }
        let mut buf = vec![0u8; needed as usize];
        let written = GetSystemFirmwareTable(RSMB, 0, Some(&mut buf));
        if written == 0 {
            return None;
        }
        buf.truncate(written as usize);
        parse_smbios_type1_uuid(&buf)
    }
}

#[cfg(not(windows))]
fn read_smbios_uuid() -> Option<String> {
    None
}

pub fn local_machine_hash() -> Result<String> {
    let guid = read_machine_guid()?;
    let uuid = read_smbios_uuid().unwrap_or_else(|| "no-smbios-uuid".to_owned());
    compute_machine_hash(&guid, &uuid)
}

fn decode_base64(input: &str) -> Result<Vec<u8>> {
    fn val(b: u8) -> Result<u8> {
        match b {
            b'A'..=b'Z' => Ok(b - b'A'),
            b'a'..=b'z' => Ok(b - b'a' + 26),
            b'0'..=b'9' => Ok(b - b'0' + 52),
            b'+' => Ok(62),
            b'/' => Ok(63),
            _ => Err(anyhow!("Invalid base64 byte")),
        }
    }

    let bytes: Vec<u8> = input
        .bytes()
        .filter(|b| !b.is_ascii_whitespace())
        .collect();
    ensure!(bytes.len() % 4 == 0 && !bytes.is_empty(), "Invalid base64 length");
    let mut out = Vec::with_capacity((bytes.len() / 4) * 3);
    for chunk in bytes.chunks_exact(4) {
        if chunk[0] == b'=' || chunk[1] == b'=' {
            bail!("Invalid base64 padding");
        }
        let a = val(chunk[0])?;
        let b = val(chunk[1])?;
        out.push((a << 2) | (b >> 4));
        if chunk[2] != b'=' {
            let c = val(chunk[2])?;
            out.push((b << 4) | (c >> 2));
            if chunk[3] != b'=' {
                let d = val(chunk[3])?;
                out.push((c << 6) | d);
            }
        } else {
            ensure!(chunk[3] == b'=', "Invalid base64 padding tail");
        }
    }
    Ok(out)
}

fn decode_sig_bytes(sig_text: &str) -> Result<Vec<u8>> {
    let trimmed = sig_text.trim();
    if trimmed.len() == 128 && trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        return decode_hex_bytes(trimmed);
    }
    let b64_bytes = decode_base64(trimmed)?;
    ensure!(b64_bytes.len() == 64, "Invalid Ed25519 signature byte length");
    Ok(b64_bytes)
}

fn value_to_scalar_string(value: &serde_json::Value) -> Option<String> {
    match value {
        serde_json::Value::String(s) => Some(s.clone()),
        serde_json::Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

pub fn receipt_payload_string(receipt: &ActivationReceipt) -> String {
    let activated = value_to_scalar_string(&receipt.activated_at).unwrap_or_default();
    let issued = receipt
        .issued_at
        .as_ref()
        .and_then(value_to_scalar_string)
        .unwrap_or_default();
    format!(
        "v{}|{}|{}|{}|{}",
        receipt.version, receipt.code_prefix, receipt.machine_hash, activated, issued
    )
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SetupCachedActivationEnvelope {
    receipt: ActivationReceipt,
}

fn read_bytes_with_retry(path: &Path) -> std::io::Result<Vec<u8>> {
    let mut last_err = None;
    for attempt in 0..4 {
        match fs::read(path) {
            Ok(bytes) => return Ok(bytes),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Err(err),
            Err(err) => {
                last_err = Some(err);
                if attempt < 3 {
                    std::thread::sleep(Duration::from_millis(35));
                }
            }
        }
    }
    Err(last_err.unwrap_or_else(|| std::io::Error::other("Failed reading receipt file")))
}

fn parse_receipt_from_bytes(bytes: &[u8]) -> Option<ActivationReceipt> {
    // Try Setup's `{ codePrefix, machineHash, receipt: { ... } }` envelope first, since its
    // outer fields otherwise deserialize as a signature-less ActivationReceipt.
    if let Ok(env) = serde_json::from_slice::<SetupCachedActivationEnvelope>(bytes) {
        return Some(env.receipt);
    }
    serde_json::from_slice::<ActivationReceipt>(bytes).ok()
}

fn verify_parsed_receipt(
    receipt: ActivationReceipt,
    receipt_path: &Path,
    expected_machine_hash: Option<&str>,
    pubkey_bytes: &[u8],
) -> ActivationStatus {
    let Some(activated_str) = value_to_scalar_string(&receipt.activated_at)
        .filter(|s| !s.trim().is_empty())
    else {
        return ActivationStatus::invalid("invalid_receipt_fields", receipt_path);
    };
    if receipt.version != 1
        || receipt.code_prefix.trim().is_empty()
        || receipt.machine_hash.trim().is_empty()
    {
        return ActivationStatus::invalid("invalid_receipt_fields", receipt_path);
    }
    let Some(sig_text) = receipt.ed25519_sig.as_deref() else {
        return ActivationStatus::invalid("missing_signature", receipt_path);
    };
    let Ok(sig_bytes) = decode_sig_bytes(sig_text) else {
        return ActivationStatus::invalid("invalid_signature", receipt_path);
    };
    let payload = receipt_payload_string(&receipt);
    let pk = UnparsedPublicKey::new(&ED25519, pubkey_bytes);
    if pk.verify(payload.as_bytes(), &sig_bytes).is_err() {
        return ActivationStatus::invalid("invalid_signature", receipt_path);
    }
    let Some(local_hash) = expected_machine_hash else {
        return ActivationStatus::invalid("machine_id_unavailable", receipt_path);
    };
    if receipt.machine_hash.trim().to_ascii_lowercase() != local_hash.trim().to_ascii_lowercase() {
        return ActivationStatus {
            valid: false,
            reason: "pc_mismatch".to_owned(),
            code_prefix: Some(receipt.code_prefix),
            activated_at: Some(activated_str),
            receipt_path: receipt_path.display().to_string(),
        };
    }
    ActivationStatus {
        valid: true,
        reason: "valid".to_owned(),
        code_prefix: Some(receipt.code_prefix),
        activated_at: Some(activated_str),
        receipt_path: receipt_path.display().to_string(),
    }
}

pub fn verify_receipt_with_key(
    receipt_path: &Path,
    expected_machine_hash: Option<&str>,
    pubkey_bytes: &[u8],
) -> ActivationStatus {
    let Ok(bytes) = read_bytes_with_retry(receipt_path) else {
        return ActivationStatus::invalid("missing_receipt", receipt_path);
    };
    let Some(receipt) = parse_receipt_from_bytes(&bytes) else {
        return ActivationStatus::invalid("invalid_receipt_json", receipt_path);
    };
    verify_parsed_receipt(receipt, receipt_path, expected_machine_hash, pubkey_bytes)
}

fn setup_activation_cache_path() -> Option<PathBuf> {
    env::var_os("LOCALAPPDATA")
        .filter(|v| !v.is_empty())
        .map(|base| {
            PathBuf::from(base)
                .join("DukkanGames")
                .join("Setup")
                .join("activation.json")
        })
}

fn mirror_receipt_bytes(receipt: &ActivationReceipt, targets: &[PathBuf]) {
    let Ok(mut encoded) = serde_json::to_vec_pretty(receipt) else {
        return;
    };
    encoded.push(b'\n');
    for target in targets {
        let _ = atomic_write_bytes(target, &encoded);
    }
}

fn receipt_epoch_secs(receipt: &ActivationReceipt) -> i64 {
    let activated = crate::activation::parse_timestamp_epoch_secs(&receipt.activated_at);
    let issued = receipt
        .issued_at
        .as_ref()
        .map(crate::activation::parse_timestamp_epoch_secs)
        .unwrap_or(0);
    activated.max(issued)
}

pub fn verify_receipt_candidates(
    candidates: &[PathBuf],
    heal_targets: &[PathBuf],
    expected_machine_hash: Option<&str>,
    pubkey_bytes: &[u8],
) -> ActivationStatus {
    let mut primary_status: Option<ActivationStatus> = None;
    let mut mismatch_status: Option<ActivationStatus> = None;
    let mut best: Option<(i64, PathBuf, ActivationReceipt, ActivationStatus)> = None;

    for (idx, path) in candidates.iter().enumerate() {
        let Ok(bytes) = read_bytes_with_retry(path) else {
            if idx == 0 {
                primary_status = Some(ActivationStatus::invalid("missing_receipt", path));
            }
            continue;
        };
        let Some(receipt) = parse_receipt_from_bytes(&bytes) else {
            if idx == 0 {
                primary_status = Some(ActivationStatus::invalid("invalid_receipt_json", path));
            }
            continue;
        };
        let status = verify_parsed_receipt(receipt.clone(), path, expected_machine_hash, pubkey_bytes);
        if status.valid {
            let ts = receipt_epoch_secs(&receipt);
            if best.as_ref().is_none_or(|(best_ts, _, _, _)| ts > *best_ts) {
                best = Some((ts, path.clone(), receipt, status));
            }
            continue;
        }
        if status.reason == "pc_mismatch" && mismatch_status.is_none() {
            mismatch_status = Some(status.clone());
        }
        if idx == 0 {
            primary_status = Some(status);
        }
    }

    if let Some((best_ts, best_path, best_receipt, best_status)) = best {
        // Self-heal missing, invalid, or older mirror copies without downgrading newer valid ones.
        let mut missing_or_stale: Vec<PathBuf> = Vec::new();
        for target in heal_targets {
            if target == &best_path {
                continue;
            }
            let target_is_fresh = read_bytes_with_retry(target)
                .ok()
                .and_then(|bytes| parse_receipt_from_bytes(&bytes))
                .is_some_and(|existing| {
                    let existing_ts = receipt_epoch_secs(&existing);
                    existing_ts >= best_ts
                        && verify_parsed_receipt(existing, target, expected_machine_hash, pubkey_bytes).valid
                });
            if !target_is_fresh {
                missing_or_stale.push(target.clone());
            }
        }
        if !missing_or_stale.is_empty() {
            mirror_receipt_bytes(&best_receipt, &missing_or_stale);
        }
        return best_status;
    }

    mismatch_status
        .or(primary_status)
        .unwrap_or_else(|| ActivationStatus {
            valid: false,
            reason: "missing_receipt".to_owned(),
            code_prefix: None,
            activated_at: None,
            receipt_path: candidates
                .first()
                .map(|p| p.display().to_string())
                .unwrap_or_default(),
        })
}

pub fn verify_local_receipt(base: Option<&Path>) -> ActivationStatus {
    let hash = local_machine_hash().ok();
    if let Some(override_path) = env::var_os("DUKKAN_PORT_RECEIPT").filter(|v| !v.is_empty()) {
        return verify_receipt_with_key(
            &PathBuf::from(override_path),
            hash.as_deref(),
            &RECEIPT_ED25519_PUBLIC_KEY,
        );
    }

    let mut candidates: Vec<PathBuf> = Vec::new();
    let mut heal_targets: Vec<PathBuf> = Vec::new();
    if let Some(cfg_path) = dukkan_config::default_config_path()
        && let Some(parent) = cfg_path.parent()
    {
        let primary = parent.join("activation-receipt.json");
        candidates.push(primary.clone());
        heal_targets.push(primary);
    }
    if let Some(b) = base {
        let beside = b.join("activation-receipt.json");
        if !candidates.contains(&beside) {
            candidates.push(beside.clone());
        }
        if !heal_targets.contains(&beside) {
            heal_targets.push(beside);
        }
    }
    if let Some(setup_cache) = setup_activation_cache_path()
        && !candidates.contains(&setup_cache)
    {
        candidates.push(setup_cache);
    }
    if let Some(appdata) = env::var_os("APPDATA").filter(|v| !v.is_empty()).map(PathBuf::from) {
        let roaming_receipt = appdata.join("com.dukkangames.port").join("activation-receipt.json");
        if !candidates.contains(&roaming_receipt) {
            candidates.push(roaming_receipt);
        }
    }
    if let Some(b) = base {
        let cfg_path = b.join("launcher-config.json");
        if let Ok(raw) = fs::read_to_string(&cfg_path)
            && let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw)
            && let Some(game_dir) = val["paths"]["gameDir"].as_str().filter(|s| !s.trim().is_empty())
            && let Some(parent) = Path::new(game_dir).parent()
        {
            let legacy_receipt = parent.join("DukkanGames Port").join("activation-receipt.json");
            if !candidates.contains(&legacy_receipt) {
                candidates.push(legacy_receipt);
            }
        }
    }

    verify_receipt_candidates(
        &candidates,
        &heal_targets,
        hash.as_deref(),
        &RECEIPT_ED25519_PUBLIC_KEY,
    )
}

fn atomic_write_bytes(path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .context("Missing receipt parent folder")?;
    fs::create_dir_all(parent).with_context(|| format!("Creating {}", parent.display()))?;
    let mut tmp = NamedTempFile::new_in(parent).context("Creating temporary receipt file")?;
    tmp.write_all(bytes)
        .context("Writing activation receipt")?;
    tmp.as_file()
        .sync_all()
        .context("Flushing activation receipt")?;
    match tmp.persist(path) {
        Ok(_) => Ok(()),
        Err(persist_err) => {
            if path.exists() {
                let _ = fs::remove_file(path);
            }
            persist_err
                .file
                .persist(path)
                .map_err(|err| err.error)
                .with_context(|| format!("Saving {}", path.display()))?;
            Ok(())
        }
    }
}

const CODE_ALPHABET: &str = "ABCDEFGHJKMNPQRSTUVWXYZ23456789";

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

/// Normalize freeform input (whitespace, dashes, lowercase, Arabic digits) into `DKN-XXXX-XXXX-XXXX`.
pub fn normalize_activation_code(raw: &str) -> Option<(String, String)> {
    let cleaned: String = raw
        .chars()
        .map(map_digit_char)
        .filter(|c| !is_ignorable_code_char(*c))
        .map(|c| c.to_ascii_uppercase())
        .collect();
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
        let normalized = format!("DKN-{b1}-{b2}-{b3}");
        let prefix = format!("DKN-{b1}");
        return Some((normalized, prefix));
    }
    None
}

pub fn contains_ambiguous_chars(raw: &str) -> bool {
    let cleaned: String = raw
        .chars()
        .map(map_digit_char)
        .filter(|c| !is_ignorable_code_char(*c))
        .map(|c| c.to_ascii_uppercase())
        .collect();
    let body = cleaned.strip_prefix("DKN").unwrap_or(&cleaned);
    body.chars().any(|c| matches!(c, '0' | 'O' | '1' | 'I' | 'L'))
}

pub fn build_whatsapp_support_url(code_prefix: &str) -> String {
    let prefix = if code_prefix.trim().is_empty() {
        "DKN"
    } else {
        code_prefix.trim()
    };
    let msg = format!(
        "Hello Dukkan Support, please help reset 1-PC binding for activation code {prefix}-XXXX-XXXX."
    );
    let mut encoded = String::with_capacity(msg.len() * 2);
    for byte in msg.as_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                encoded.push(*byte as char);
            }
            b' ' => encoded.push_str("%20"),
            _ => encoded.push_str(&format!("%{:02X}", byte)),
        }
    }
    format!("{WHATSAPP_SUPPORT_BASE}?text={encoded}")
}

fn verify_in_memory_receipt(
    receipt: &ActivationReceipt,
    expected_machine_hash: &str,
    pubkey_bytes: &[u8],
) -> Result<String> {
    let activated_str = value_to_scalar_string(&receipt.activated_at)
        .filter(|s| !s.trim().is_empty())
        .context("Missing activatedAt in server receipt")?;
    ensure!(
        receipt.version == 1
            && !receipt.code_prefix.trim().is_empty()
            && !receipt.machine_hash.trim().is_empty(),
        "Invalid activation receipt fields"
    );
    ensure!(
        receipt.machine_hash.trim().eq_ignore_ascii_case(expected_machine_hash.trim()),
        "Server receipt machineHash mismatch"
    );
    let sig_text = receipt
        .ed25519_sig
        .as_deref()
        .context("Missing Ed25519 signature in server receipt")?;
    let sig_bytes = decode_sig_bytes(sig_text)?;
    let payload = receipt_payload_string(receipt);
    let pk = UnparsedPublicKey::new(&ED25519, pubkey_bytes);
    pk.verify(payload.as_bytes(), &sig_bytes)
        .map_err(|_| anyhow!("Activation receipt Ed25519 signature verification failed"))?;
    Ok(activated_str)
}

pub fn activate_code_with_api(
    receipt_path: &Path,
    code_input: &str,
    machine_hash: &str,
    api_base: &str,
    pubkey_bytes: &[u8],
    os_summary: &str,
    gpu_summary: &str,
) -> PortActivationResult {
    let current = verify_receipt_with_key(receipt_path, Some(machine_hash), pubkey_bytes);
    let Some((code, prefix)) = normalize_activation_code(code_input) else {
        if contains_ambiguous_chars(code_input) {
            return PortActivationResult {
                ok: false,
                status: "ambiguous_chars".to_owned(),
                activated_at: None,
                retry: false,
                code_prefix: None,
                whatsapp_url: None,
                message_en: "Activation codes only use letters (no O, I, L) and digits 2-9 (no 0 or 1). Re-paste directly from your order page.".to_owned(),
                message_ar: "أكواد التفعيل لا تستخدم الحروف O أو I أو L ولا الأرقام 0 أو 1 أبداً. انسخ الكود مباشرة من صفحة طلبك.".to_owned(),
                activation: current,
            };
        }
        return PortActivationResult {
            ok: false,
            status: "invalid_format".to_owned(),
            activated_at: None,
            retry: false,
            code_prefix: None,
            whatsapp_url: None,
            message_en: "Enter a valid 1-PC code formatted like DKN-XXXX-XXXX-XXXX.".to_owned(),
            message_ar: "أدخل كود تفعيل صحيح بالشكل DKN-XXXX-XXXX-XXXX.".to_owned(),
            activation: current,
        };
    };

    let endpoint = format!("{}/api/launcher/activate", api_base.trim_end_matches('/'));
    let allow_http = endpoint.starts_with("http://127.0.0.1") || endpoint.starts_with("http://localhost");
    let client = match Client::builder()
        .timeout(Duration::from_secs(20))
        .user_agent(format!("DukkanGamesPort/{}", updater::CURRENT_VERSION))
        .https_only(!allow_http)
        .build()
    {
        Ok(c) => c,
        Err(_) => {
            return PortActivationResult {
                ok: false,
                status: "network_error".to_owned(),
                activated_at: None,
                retry: false,
                code_prefix: Some(prefix),
                whatsapp_url: Some(WHATSAPP_SUPPORT_BASE.to_owned()),
                message_en: "Could not initialize secure activation client.".to_owned(),
                message_ar: "تعذر تهيئة اتصال التفعيل الآمن.".to_owned(),
                activation: current,
            };
        }
    };

    let req_body = ActivateRequest {
        code: &code,
        machine_hash,
        app_version: updater::CURRENT_VERSION,
        os_summary,
        gpu_summary,
    };
    let Ok(body_bytes) = serde_json::to_vec(&req_body) else {
        return PortActivationResult {
            ok: false,
            status: "network_error".to_owned(),
            activated_at: None,
            retry: false,
            code_prefix: Some(prefix),
            whatsapp_url: Some(WHATSAPP_SUPPORT_BASE.to_owned()),
            message_en: "Could not encode activation request.".to_owned(),
            message_ar: "تعذر تجهيز طلب التفعيل.".to_owned(),
            activation: current,
        };
    };

    let response = match client
        .post(&endpoint)
        .header("content-type", "application/json")
        .body(body_bytes)
        .send()
    {
        Ok(r) => r,
        Err(_) => {
            return PortActivationResult {
                ok: false,
                status: "network_error".to_owned(),
                activated_at: None,
                retry: false,
                code_prefix: Some(prefix),
                whatsapp_url: Some(WHATSAPP_SUPPORT_BASE.to_owned()),
                message_en: "Could not reach dukkangames.com to verify your code. Check your internet connection and retry.".to_owned(),
                message_ar: "تعذر الوصول إلى dukkangames.com لتفعيل الكود. تأكد من اتصالك بالإنترنت ثم أعد المحاولة.".to_owned(),
                activation: current,
            };
        }
    };

    let status_code = response.status();
    let body_text = response.text().unwrap_or_default();

    if status_code.is_success() {
        let Ok(parsed) = serde_json::from_str::<ActivateOkResponse>(&body_text) else {
            return PortActivationResult {
                ok: false,
                status: "network_error".to_owned(),
                activated_at: None,
                retry: false,
                code_prefix: Some(prefix),
                whatsapp_url: Some(WHATSAPP_SUPPORT_BASE.to_owned()),
                message_en: "Unexpected activation server response.".to_owned(),
                message_ar: "استجابة غير متوقعة من خادم التفعيل.".to_owned(),
                activation: current,
            };
        };
        if parsed.ok {
            let Some(receipt) = parsed.receipt else {
                return PortActivationResult {
                    ok: false,
                    status: "receipt_unverified".to_owned(),
                    activated_at: None,
                    retry: false,
                    code_prefix: Some(prefix),
                    whatsapp_url: Some(WHATSAPP_SUPPORT_BASE.to_owned()),
                    message_en: "Server did not return a signed 1-PC receipt. Update DukkanGames Port or contact Dukkan Support.".to_owned(),
                    message_ar: "لم يُرجع الخادم شهادة تفعيل موقّعة. حدّث المشغّل أو تواصل مع دعم دكّان.".to_owned(),
                    activation: current,
                };
            };
            if verify_in_memory_receipt(&receipt, machine_hash, pubkey_bytes).is_err() {
                return PortActivationResult {
                    ok: false,
                    status: "receipt_unverified".to_owned(),
                    activated_at: None,
                    retry: false,
                    code_prefix: Some(prefix),
                    whatsapp_url: Some(WHATSAPP_SUPPORT_BASE.to_owned()),
                    message_en: "Activation receipt signature could not be verified on this PC.".to_owned(),
                    message_ar: "تعذر التحقق من التوقيع الرقمي لشهادة التفعيل على هذا الجهاز.".to_owned(),
                    activation: current,
                };
            }
            if let Ok(receipt_bytes) = serde_json::to_vec_pretty(&receipt) {
                let _ = atomic_write_bytes(receipt_path, &receipt_bytes);
            }
            let updated = verify_receipt_with_key(receipt_path, Some(machine_hash), pubkey_bytes);
            if !updated.valid {
                return PortActivationResult {
                    ok: false,
                    status: "receipt_unverified".to_owned(),
                    activated_at: None,
                    retry: false,
                    code_prefix: Some(prefix),
                    whatsapp_url: Some(WHATSAPP_SUPPORT_BASE.to_owned()),
                    message_en: "Could not save activation receipt to your local profile folder.".to_owned(),
                    message_ar: "تعذر حفظ ملف التفعيل داخل مجلد البيانات المحلي.".to_owned(),
                    activation: updated,
                };
            }
            let retry = parsed.retry.unwrap_or(false);
            let activated_at = parsed
                .activated_at
                .as_ref()
                .and_then(value_to_scalar_string)
                .or_else(|| updated.activated_at.clone());
            return PortActivationResult {
                ok: true,
                status: "activated".to_owned(),
                activated_at,
                retry,
                code_prefix: updated.code_prefix.clone().or(Some(prefix.clone())),
                whatsapp_url: None,
                message_en: if retry {
                    format!("This PC is already activated ({prefix}) — receipt refreshed!")
                } else {
                    format!("Activated on this PC ({prefix})!")
                },
                message_ar: if retry {
                    format!("هذا الجهاز مفعّل مسبقاً ({prefix}) — تم تحديث الشهادة!")
                } else {
                    format!("تم تفعيل اللعبة بنجاح على هذا الجهاز ({prefix})!")
                },
                activation: updated,
            };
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
        return PortActivationResult {
            ok: false,
            status: "bound_to_other_pc".to_owned(),
            activated_at: None,
            retry: false,
            code_prefix: Some(prefix.clone()),
            whatsapp_url: Some(build_whatsapp_support_url(&prefix)),
            message_en: format!(
                "This code ({prefix}-…) is already linked to another PC. Contact Dukkan Support on WhatsApp to request a PC binding reset."
            ),
            message_ar: format!(
                "هذا الكود ({prefix}-…) مرتبط مسبقاً بجهاز آخر. تواصل مع دعم دكّان عبر واتساب لإعادة ربط الجهاز."
            ),
            activation: current,
        };
    }

    if status_code.as_u16() == 403 || err_tag == "revoked" {
        return PortActivationResult {
            ok: false,
            status: "revoked".to_owned(),
            activated_at: None,
            retry: false,
            code_prefix: Some(prefix.clone()),
            whatsapp_url: Some(build_whatsapp_support_url(&prefix)),
            message_en: "This activation code has been revoked. Contact Dukkan Support on WhatsApp.".to_owned(),
            message_ar: "تم إيقاف كود التفعيل هذا. يرجى التواصل مع دعم دكّان عبر واتساب.".to_owned(),
            activation: current,
        };
    }

    if status_code.as_u16() == 429 || err_tag == "rate_limited" {
        return PortActivationResult {
            ok: false,
            status: "rate_limited".to_owned(),
            activated_at: None,
            retry: false,
            code_prefix: Some(prefix),
            whatsapp_url: Some(WHATSAPP_SUPPORT_BASE.to_owned()),
            message_en: "Too many activation attempts. Please wait a few minutes and try again.".to_owned(),
            message_ar: "عدد محاولات التفعيل كبير جداً. انتظر بضع دقائق ثم أعد المحاولة.".to_owned(),
            activation: current,
        };
    }

    if status_code.as_u16() == 404 || err_tag == "invalid_code" {
        return PortActivationResult {
            ok: false,
            status: "invalid_code".to_owned(),
            activated_at: None,
            retry: false,
            code_prefix: Some(prefix),
            whatsapp_url: Some(WHATSAPP_SUPPORT_BASE.to_owned()),
            message_en: "Activation code was not recognized. Double-check the characters and try again.".to_owned(),
            message_ar: "كود التفعيل غير صحيح. تأكد من الأحرف والأرقام وأعد المحاولة.".to_owned(),
            activation: current,
        };
    }

    PortActivationResult {
        ok: false,
        status: "network_error".to_owned(),
        activated_at: None,
        retry: false,
        code_prefix: Some(prefix),
        whatsapp_url: Some(WHATSAPP_SUPPORT_BASE.to_owned()),
        message_en: format!("Activation server error ({}). Please retry shortly.", status_code.as_u16()),
        message_ar: "حدث خطأ مؤقت في خادم التفعيل. أعد المحاولة بعد قليل.".to_owned(),
        activation: current,
    }
}

pub fn activate_local_code(base: Option<&Path>, code: &str) -> Result<PortActivationResult> {
    let receipt_path = default_receipt_path(base).context("Could not resolve local activation receipt path")?;
    let Ok(machine_hash) = local_machine_hash() else {
        return Ok(PortActivationResult {
            ok: false,
            status: "machine_id_unavailable".to_owned(),
            activated_at: None,
            retry: false,
            code_prefix: None,
            whatsapp_url: Some(WHATSAPP_SUPPORT_BASE.to_owned()),
            message_en: "Could not read your Windows Machine ID to bind this activation.".to_owned(),
            message_ar: "تعذر قراءة معرّف جهاز ويندوز لإتمام ربط التفعيل.".to_owned(),
            activation: ActivationStatus::invalid("machine_id_unavailable", &receipt_path),
        });
    };
    let hw = hardware::detect();
    let gpu_summary = hw.gpu.unwrap_or_else(|| "Unknown GPU".to_owned());
    let api_base = env::var("DUKKAN_PORT_API_BASE")
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| ACTIVATE_API_URL.trim_end_matches("/api/launcher/activate").to_owned());
    let result = activate_code_with_api(
        &receipt_path,
        code,
        &machine_hash,
        &api_base,
        &RECEIPT_ED25519_PUBLIC_KEY,
        &hw.os,
        &gpu_summary,
    );
    if result.ok
        && env::var_os("DUKKAN_PORT_RECEIPT").filter(|v| !v.is_empty()).is_none()
        && let Some(b) = base
    {
        let mirror = b.join("activation-receipt.json");
        if mirror != receipt_path
            && let Ok(bytes) = fs::read(&receipt_path)
        {
            let _ = atomic_write_bytes(&mirror, &bytes);
        }
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ring::{
        rand::SystemRandom,
        signature::{Ed25519KeyPair, KeyPair},
    };

    #[test]
    fn verifies_website_iso8601_hex_ed25519_receipt_and_rejects_tamper_or_wrong_pc() {
        let rng = SystemRandom::new();
        let pkcs8 = Ed25519KeyPair::generate_pkcs8(&rng).unwrap();
        let kp = Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).unwrap();
        let machine_hash = compute_machine_hash("guid-1", "uuid-1").unwrap();

        let mut receipt = ActivationReceipt {
            version: 1,
            code_prefix: "DKN-AB12".into(),
            machine_hash: machine_hash.clone(),
            activated_at: serde_json::json!("2026-12-14T17:20:00.000Z"),
            issued_at: Some(serde_json::json!("2026-12-14T17:20:01.000Z")),
            signature: Some("hmac-legacy".into()),
            ed25519_sig: None,
        };
        let payload = receipt_payload_string(&receipt);
        let sig = kp.sign(payload.as_bytes());
        receipt.ed25519_sig = Some(hex_encode(sig.as_ref()));

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("activation-receipt.json");
        fs::write(&path, serde_json::to_vec_pretty(&receipt).unwrap()).unwrap();

        let ok = verify_receipt_with_key(&path, Some(&machine_hash), kp.public_key().as_ref());
        assert!(ok.valid, "{ok:?}");
        assert_eq!(ok.reason, "valid");
        assert_eq!(ok.activated_at.as_deref(), Some("2026-12-14T17:20:00.000Z"));

        // Wrong PC hash
        let wrong_pc = compute_machine_hash("guid-2", "uuid-2").unwrap();
        let mismatch = verify_receipt_with_key(&path, Some(&wrong_pc), kp.public_key().as_ref());
        assert!(!mismatch.valid);
        assert_eq!(mismatch.reason, "pc_mismatch");

        // Tampered code prefix invalidates Ed25519 signature
        receipt.code_prefix = "DKN-XXXX".into();
        fs::write(&path, serde_json::to_vec_pretty(&receipt).unwrap()).unwrap();
        let tampered = verify_receipt_with_key(&path, Some(&machine_hash), kp.public_key().as_ref());
        assert!(!tampered.valid);
        assert_eq!(tampered.reason, "invalid_signature");

        // Missing file
        let missing = verify_receipt_with_key(
            &dir.path().join("nope.json"),
            Some(&machine_hash),
            kp.public_key().as_ref(),
        );
        assert!(!missing.valid);
        assert_eq!(missing.reason, "missing_receipt");
    }

    #[test]
    fn verifies_live_website_ed25519_pubkey_against_js_signed_fixture() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("activation-receipt.json");
        let fixture = r#"{
          "version": 1,
          "codePrefix": "DKN-TEST",
          "machineHash": "0000000000000000000000000000000000000000000000000000000000000000",
          "activatedAt": "2026-12-14T17:35:00.000Z",
          "issuedAt": "2026-12-14T17:35:01.000Z",
          "signature": "89737504280cb8ef15dc2dff06a3590e83236966a7b1fac6ccafefd18cdfa601",
          "ed25519Sig": "c83c8ba64aadeb9f5329a493f0d695e8fe93518c7f63640a34aa14df20030b5d8256d181f210c569ff8a72a3b1673d42517a1bb2070d247e6f61cd764e10a707"
        }"#;
        fs::write(&path, fixture).unwrap();
        let res = verify_receipt_with_key(
            &path,
            Some("0000000000000000000000000000000000000000000000000000000000000000"),
            &RECEIPT_ED25519_PUBLIC_KEY,
        );
        assert!(res.valid, "{res:?}");
        assert_eq!(res.reason, "valid");
        assert_eq!(res.code_prefix.as_deref(), Some("DKN-TEST"));
    }

    #[test]
    fn normalizes_crockford_codes_and_detects_ambiguous_chars() {
        assert_eq!(
            normalize_activation_code(" dkn abcd 2345 efgh "),
            Some(("DKN-ABCD-2345-EFGH".to_owned(), "DKN-ABCD".to_owned()))
        );
        // Canonical Dukkan alphabet includes 'U' (e.g. DKN-SCUK-WAZD-ARDJ) and excludes 0/O/1/I/L
        assert_eq!(
            normalize_activation_code("DKN-SCUK-WAZD-ARDJ"),
            Some(("DKN-SCUK-WAZD-ARDJ".to_owned(), "DKN-SCUK".to_owned()))
        );
        assert_eq!(
            normalize_activation_code("كود التفعيل:\u{200F} DKN–ABCD—٢٣٤٥−EFGH\u{200E}"),
            Some(("DKN-ABCD-2345-EFGH".to_owned(), "DKN-ABCD".to_owned()))
        );
        assert_eq!(normalize_activation_code("DKN-O1IL-2345-ABCD"), None);
        assert!(contains_ambiguous_chars("DKN-0O1I-2345-ABCD"));
        assert_eq!(normalize_activation_code("DKN-ABCDE مرحبا بكم"), None);
        assert_eq!(normalize_activation_code("DKN-XXXX-XXXX-XXXX"), None);
        let url = build_whatsapp_support_url("DKN-ABCD");
        assert!(url.starts_with("https://wa.me/962776473265?text="));
        assert!(url.contains("DKN-ABCD"));
        assert!(!url.contains("2345"));
    }

    fn spawn_mock_activate_server(status_line: &str, json_body: String) -> (String, std::thread::JoinHandle<()>) {
        use std::{io::{Read, Write}, net::TcpListener};
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let status = status_line.to_owned();
        let handle = std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut buf = [0u8; 4096];
                let _ = stream.read(&mut buf);
                let resp = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{json_body}",
                    json_body.len()
                );
                let _ = stream.write_all(resp.as_bytes());
                let _ = stream.flush();
            }
        });
        (format!("http://{addr}"), handle)
    }

    #[test]
    fn activate_code_with_api_verifies_ed25519_writes_receipt_and_maps_errors() {
        let rng = SystemRandom::new();
        let pkcs8 = Ed25519KeyPair::generate_pkcs8(&rng).unwrap();
        let kp = Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).unwrap();
        let pubkey = kp.public_key().as_ref();
        let machine_hash = compute_machine_hash("guid-1", "uuid-1").unwrap();
        let dir = tempfile::tempdir().unwrap();
        let receipt_path = dir.path().join("Port").join("activation-receipt.json");

        // 1) Invalid format & ambiguous char guard never hit network
        let amb = activate_code_with_api(&receipt_path, "DKN-O1IL-2345-ABCD", &machine_hash, "http://127.0.0.1:1", pubkey, "Windows 11", "RTX 3070");
        assert!(!amb.ok);
        assert_eq!(amb.status, "ambiguous_chars");

        // 2) 409 bound_to_other_pc returns prefilled WhatsApp URL without saving receipt
        let (url_409, h_409) = spawn_mock_activate_server("409 Conflict", r#"{"error":"bound_to_other_pc"}"#.into());
        let res_409 = activate_code_with_api(&receipt_path, "DKN-ABCD-2345-EFGH", &machine_hash, &url_409, pubkey, "Windows 11", "RTX 3070");
        h_409.join().unwrap();
        assert!(!res_409.ok);
        assert_eq!(res_409.status, "bound_to_other_pc");
        assert!(res_409.whatsapp_url.as_deref().unwrap().contains("DKN-ABCD"));
        assert!(!receipt_path.exists());

        // 3) Bad signature in 200 response must be rejected cleanly before writing disk
        let bad_body = format!(
            r#"{{"ok":true,"activatedAt":"2026-12-14T20:00:00.000Z","retry":false,"receipt":{{"version":1,"codePrefix":"DKN-ABCD","machineHash":"{machine_hash}","activatedAt":"2026-12-14T20:00:00.000Z","issuedAt":"2026-12-14T20:00:01.000Z","ed25519Sig":"{}"}}}}"#,
            "00".repeat(64)
        );
        let (url_bad, h_bad) = spawn_mock_activate_server("200 OK", bad_body);
        let res_bad = activate_code_with_api(&receipt_path, "DKN-ABCD-2345-EFGH", &machine_hash, &url_bad, pubkey, "Windows 11", "RTX 3070");
        h_bad.join().unwrap();
        assert!(!res_bad.ok);
        assert_eq!(res_bad.status, "receipt_unverified");
        assert!(!receipt_path.exists());

        // 4) Valid signed 200 response writes receipt and unlocks verification
        let mut receipt = ActivationReceipt {
            version: 1,
            code_prefix: "DKN-ABCD".into(),
            machine_hash: machine_hash.clone(),
            activated_at: serde_json::json!("2026-12-14T20:00:00.000Z"),
            issued_at: Some(serde_json::json!("2026-12-14T20:00:01.000Z")),
            signature: Some("hmac".into()),
            ed25519_sig: None,
        };
        let payload = receipt_payload_string(&receipt);
        receipt.ed25519_sig = Some(hex_encode(kp.sign(payload.as_bytes()).as_ref()));
        let ok_body = serde_json::json!({
            "ok": true,
            "activatedAt": "2026-12-14T20:00:00.000Z",
            "retry": false,
            "receipt": receipt,
        })
        .to_string();
        let (url_ok, h_ok) = spawn_mock_activate_server("200 OK", ok_body);
        let res_ok = activate_code_with_api(&receipt_path, "dkn abcd 2345 efgh", &machine_hash, &url_ok, pubkey, "Windows 11", "RTX 3070");
        h_ok.join().unwrap();
        assert!(res_ok.ok, "{res_ok:?}");
        assert_eq!(res_ok.status, "activated");
        assert!(res_ok.activation.valid);
        assert!(receipt_path.is_file());
    }

    #[test]
    fn recovers_and_self_heals_signed_receipt_from_portable_mirror_or_setup_cache() {
        let rng = SystemRandom::new();
        let pkcs8 = Ed25519KeyPair::generate_pkcs8(&rng).unwrap();
        let kp = Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).unwrap();
        let pubkey = kp.public_key().as_ref();
        let machine_hash = compute_machine_hash("guid-heal", "uuid-heal").unwrap();

        let mut receipt = ActivationReceipt {
            version: 1,
            code_prefix: "DKN-HEAL".into(),
            machine_hash: machine_hash.clone(),
            activated_at: serde_json::json!("2026-12-15T18:00:00.000Z"),
            issued_at: Some(serde_json::json!("2026-12-15T18:00:01.000Z")),
            signature: Some("hmac".into()),
            ed25519_sig: None,
        };
        let payload = receipt_payload_string(&receipt);
        receipt.ed25519_sig = Some(hex_encode(kp.sign(payload.as_bytes()).as_ref()));

        let dir = tempfile::tempdir().unwrap();
        let primary = dir.path().join("LocalAppData").join("Port").join("activation-receipt.json");
        let mirror = dir.path().join("Portable").join("activation-receipt.json");
        let setup_cache = dir.path().join("LocalAppData").join("Setup").join("activation.json");
        fs::create_dir_all(primary.parent().unwrap()).unwrap();
        fs::create_dir_all(mirror.parent().unwrap()).unwrap();
        fs::create_dir_all(setup_cache.parent().unwrap()).unwrap();

        // Simulate legacy unsigned receipt clobbering primary while Setup cache has a signed receipt.
        let unsigned = serde_json::json!({
            "version": 1,
            "codePrefix": "DKN-OLD1",
            "machineHash": machine_hash,
            "activatedAt": "2026-12-14T00:00:00.000Z",
            "signature": "legacy-hmac-only"
        });
        fs::write(&primary, serde_json::to_vec_pretty(&unsigned).unwrap()).unwrap();
        let setup_envelope = serde_json::json!({
            "codePrefix": "DKN-HEAL",
            "machineHash": machine_hash,
            "activatedAt": "2026-12-15T18:00:00.000Z",
            "receipt": receipt,
        });
        fs::write(&setup_cache, serde_json::to_vec_pretty(&setup_envelope).unwrap()).unwrap();

        let res = verify_receipt_candidates(
            &[primary.clone(), mirror.clone(), setup_cache.clone()],
            &[primary.clone(), mirror.clone()],
            Some(&machine_hash),
            pubkey,
        );
        assert!(res.valid, "{res:?}");
        assert_eq!(res.code_prefix.as_deref(), Some("DKN-HEAL"));
        // Both primary and portable mirror must now be self-healed and independently valid.
        assert!(verify_receipt_with_key(&primary, Some(&machine_hash), pubkey).valid);
        assert!(verify_receipt_with_key(&mirror, Some(&machine_hash), pubkey).valid);

        // Even if primary is later wiped again, portable mirror still recovers it seamlessly.
        fs::remove_file(&primary).unwrap();
        let res2 = verify_receipt_candidates(
            &[primary.clone(), mirror.clone()],
            &[primary.clone(), mirror.clone()],
            Some(&machine_hash),
            pubkey,
        );
        assert!(res2.valid, "{res2:?}");
        assert!(verify_receipt_with_key(&primary, Some(&machine_hash), pubkey).valid);
    }
}
