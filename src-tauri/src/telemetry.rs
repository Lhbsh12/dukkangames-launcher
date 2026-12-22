use std::time::Duration;

use reqwest::Client;
use serde::Serialize;

use crate::activation::{ActivationReceipt, encode_receipt_header, has_ed25519_signature};

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TelemetryReport {
    pub game_id: String,
    pub app_version: String,
    pub data_version: Option<String>,
    pub host_used: String,
    pub bytes_downloaded: u64,
    pub mirror_switches: u32,
    pub retry_count: u32,
    pub verify_result: String,
    pub degradation_step: u8,
    pub os_summary: Option<String>,
}

pub fn sanitize_host_label(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return "unknown".to_owned();
    }
    if let Ok(parsed) = reqwest::Url::parse(trimmed) {
        if let Some(host) = parsed.host_str() {
            return host.to_ascii_lowercase();
        }
    }
    let without_port = trimmed.split(':').next().unwrap_or(trimmed);
    let clean: String = without_port
        .to_ascii_lowercase()
        .chars()
        .filter(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '.' | '-'))
        .take(120)
        .collect();
    if clean.is_empty() {
        "unknown".to_owned()
    } else {
        clean
    }
}

pub async fn send_telemetry_with_receipt(
    client: &Client,
    api_base: &str,
    report: &TelemetryReport,
    receipt: Option<&ActivationReceipt>,
) -> bool {
    let endpoint = format!("{}/api/launcher/telemetry", api_base.trim_end_matches('/'));
    let sanitized = TelemetryReport {
        host_used: sanitize_host_label(&report.host_used),
        ..report.clone()
    };
    let mut req = client
        .post(&endpoint)
        .timeout(Duration::from_secs(5))
        .json(&sanitized);
    if let Some(encoded) = receipt.and_then(|r| {
        let has_sig = has_ed25519_signature(r)
            || r.signature.as_deref().is_some_and(|s| !s.trim().is_empty());
        has_sig.then(|| encode_receipt_header(r).ok()).flatten()
    }) {
        req = req.header("x-dukkan-receipt", encoded);
    }
    match req.send().await {
        Ok(resp) => resp.status().is_success() || resp.status().as_u16() == 202,
        Err(_) => false,
    }
}

pub async fn send_telemetry(client: &Client, api_base: &str, report: &TelemetryReport) -> bool {
    send_telemetry_with_receipt(client, api_base, report, None).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_credentials_paths_and_query_strings_from_host_label() {
        assert_eq!(
            sanitize_host_label("https://user:pass@cdn.dukkangames.com:8443/data/file.pak?token=abc"),
            "cdn.dukkangames.com"
        );
        assert_eq!(sanitize_host_label("127.0.0.1:8080"), "127.0.0.1");
        assert_eq!(sanitize_host_label("CDN.DukkanGames.COM:443"), "cdn.dukkangames.com");
        assert_eq!(sanitize_host_label("offline-bundle"), "offline-bundle");
    }

    #[test]
    fn encodes_signed_activation_receipt_as_ascii_base64_json() {
        let receipt = ActivationReceipt {
            version: Some(1),
            code_prefix: "DKN-ABCD".to_owned(),
            machine_hash: "a".repeat(64),
            activated_at: serde_json::json!("2026-12-13T10:00:00.000Z"),
            issued_at: Some(serde_json::json!("2026-12-13T10:00:00.000Z")),
            signature: Some("b".repeat(64)),
            ed25519_sig: None,
        };
        let encoded = encode_receipt_header(&receipt).expect("receipt header should encode");
        assert!(encoded.is_ascii());
        assert!(!encoded.contains('\n'));
        // Standard RFC 4648 base64 length is always a multiple of 4
        assert_eq!(encoded.len() % 4, 0);
        // Omitted HMAC signature is still encodable when Ed25519 or optional fields are used
        let no_hmac = ActivationReceipt {
            signature: None,
            ..receipt
        };
        let encoded_no_hmac = encode_receipt_header(&no_hmac).expect("receipt header should encode");
        assert!(!encoded_no_hmac.is_empty());
    }
}
