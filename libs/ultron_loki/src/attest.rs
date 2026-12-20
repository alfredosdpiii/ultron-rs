//! Signed DSSE Proof-of-Guardrail attestations (`in-toto` Statement v1 + HMAC-SHA256).

use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};
use ultron_hash::{Sha256, constant_time_eq, hmac_sha256};
use ultron_json::{JsonMap, JsonValue};

pub const IN_TOTO_STATEMENT_TYPE: &str = "https://in-toto.io/Statement/v1";
pub const LOKI_PREDICATE_TYPE: &str = "https://loki.dev/attestation/guardrail/v1";
pub const DSSE_PAYLOAD_TYPE: &str = "application/vnd.in-toto+json";

const B64_TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

#[derive(Debug, Clone)]
pub struct AttestInput {
    pub subject_name: String,
    pub subject_sha256: String,
    pub git_head: String,
    pub policy_bundle_sha256: String,
    pub blocking_count: usize,
    pub warning_count: usize,
    pub targets: Vec<String>,
    pub passed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedAttestation {
    pub subject_name: String,
    pub subject_sha256: String,
    pub policy_bundle_sha256: String,
    pub engine_sha256: String,
    pub passed: bool,
    pub blocking_count: usize,
    pub warning_count: usize,
}

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |dur| dur.as_secs())
}

fn base64_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let byte0 = u32::from(chunk[0]);
        let byte1 = chunk.get(1).copied().map_or(0, u32::from);
        let byte2 = chunk.get(2).copied().map_or(0, u32::from);
        let triple = (byte0 << 16) | (byte1 << 8) | byte2;

        out.push(B64_TABLE[((triple >> 18) & 0x3F) as usize] as char);
        out.push(B64_TABLE[((triple >> 12) & 0x3F) as usize] as char);
        out.push(if chunk.len() > 1 {
            B64_TABLE[((triple >> 6) & 0x3F) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            B64_TABLE[(triple & 0x3F) as usize] as char
        } else {
            '='
        });
    }
    out
}

fn b64_val(byte: u8) -> Option<u8> {
    match byte {
        b'A'..=b'Z' => Some(byte - b'A'),
        b'a'..=b'z' => Some(byte - b'a' + 26),
        b'0'..=b'9' => Some(byte - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

fn base64_decode(input: &str) -> Result<Vec<u8>, String> {
    let clean: Vec<u8> = input
        .bytes()
        .filter(|byte| !byte.is_ascii_whitespace())
        .collect();
    if !clean.len().is_multiple_of(4) {
        return Err("invalid base64 length".to_string());
    }

    let mut out = Vec::with_capacity((clean.len() / 4) * 3);
    for chunk in clean.chunks(4) {
        let val0 = b64_val(chunk[0]).ok_or_else(|| "invalid base64 char".to_string())?;
        let val1 = b64_val(chunk[1]).ok_or_else(|| "invalid base64 char".to_string())?;
        out.push((val0 << 2) | (val1 >> 4));
        if chunk[2] != b'=' {
            let val2 = b64_val(chunk[2]).ok_or_else(|| "invalid base64 char".to_string())?;
            out.push((val1 << 4) | (val2 >> 2));
            if chunk[3] != b'=' {
                let val3 = b64_val(chunk[3]).ok_or_else(|| "invalid base64 char".to_string())?;
                out.push((val2 << 6) | val3);
            }
        }
    }

    Ok(out)
}

fn dsse_pae(payload_type: &str, payload: &[u8]) -> Vec<u8> {
    let header = format!(
        "DSSEv1 {} {} {} ",
        payload_type.len(),
        payload_type,
        payload.len()
    );
    let mut buf = Vec::with_capacity(header.len() + payload.len());
    buf.extend_from_slice(header.as_bytes());
    buf.extend_from_slice(payload);
    buf
}

fn engine_sha256() -> String {
    crate::compat::sha256_hex(format!("ultron-loki-{}", crate::VERSION).as_bytes())
}

pub fn policy_bundle_sha256(root: &Path) -> String {
    let policy_file = root.join(".loki/loki.json");
    match std::fs::read(&policy_file) {
        Ok(bytes) => crate::compat::sha256_hex(&bytes),
        Err(_) => crate::compat::sha256_hex(b"loki-default-policy"),
    }
}

pub fn git_subject_digest(root: &Path) -> (String, String) {
    let head = crate::compat::git_text(root, &["rev-parse", "HEAD"])
        .unwrap_or_else(|| "no-git-head".to_string());
    let diff = crate::compat::git_output(root, &["diff", "HEAD"]).unwrap_or_default();

    let mut hasher = Sha256::new();
    hasher.update(head.as_bytes());
    hasher.update(b"\n");
    hasher.update(&diff);
    let digest = crate::compat::hex(&hasher.finalize());
    (head, digest)
}

pub fn build_envelope(input: &AttestInput, signing_key: Option<&[u8]>) -> JsonValue {
    let mut digest_map = JsonMap::new();
    digest_map.insert("sha256".into(), JsonValue::from(input.subject_sha256.as_str()));

    let mut subject_map = JsonMap::new();
    subject_map.insert("name".into(), JsonValue::from(input.subject_name.as_str()));
    subject_map.insert("digest".into(), JsonValue::Object(digest_map));

    let mut predicate = JsonMap::new();
    predicate.insert("loki_version".into(), JsonValue::from(crate::VERSION));
    predicate.insert("engine_sha256".into(), JsonValue::from(engine_sha256()));
    predicate.insert("git_head".into(), JsonValue::from(input.git_head.as_str()));
    predicate.insert(
        "policy_bundle_sha256".into(),
        JsonValue::from(input.policy_bundle_sha256.as_str()),
    );
    predicate.insert("blocking_count".into(), JsonValue::from(input.blocking_count as u64));
    predicate.insert("warning_count".into(), JsonValue::from(input.warning_count as u64));
    predicate.insert(
        "targets".into(),
        JsonValue::Array(input.targets.iter().cloned().map(JsonValue::from).collect()),
    );
    predicate.insert("passed".into(), JsonValue::Bool(input.passed));
    predicate.insert("timestamp_unix".into(), JsonValue::from(now_unix_secs()));

    let mut statement = JsonMap::new();
    statement.insert("_type".into(), JsonValue::from(IN_TOTO_STATEMENT_TYPE));
    statement.insert("subject".into(), JsonValue::Array(vec![JsonValue::Object(subject_map)]));
    statement.insert("predicateType".into(), JsonValue::from(LOKI_PREDICATE_TYPE));
    statement.insert("predicate".into(), JsonValue::Object(predicate));

    let payload_bytes = crate::py::dumps(&JsonValue::Object(statement)).into_bytes();
    let payload_b64 = base64_encode(&payload_bytes);

    let signatures = match signing_key {
        Some(key) if !key.is_empty() => {
            let pae = dsse_pae(DSSE_PAYLOAD_TYPE, &payload_bytes);
            let mac = hmac_sha256(key, &pae);
            let keyid = &crate::compat::sha256_hex(key)[..16];
            let mut sig_entry = JsonMap::new();
            sig_entry.insert("keyid".into(), JsonValue::from(format!("hmac-sha256:{keyid}")));
            sig_entry.insert("sig".into(), JsonValue::from(base64_encode(&mac)));
            vec![JsonValue::Object(sig_entry)]
        }
        _ => Vec::new(),
    };

    let mut envelope = JsonMap::new();
    envelope.insert("payloadType".into(), JsonValue::from(DSSE_PAYLOAD_TYPE));
    envelope.insert("payload".into(), JsonValue::from(payload_b64));
    envelope.insert("signatures".into(), JsonValue::Array(signatures));
    JsonValue::Object(envelope)
}

fn verify_dsse_signature(
    envelope: &JsonValue,
    payload_type: &str,
    payload_bytes: &[u8],
    signing_key: &[u8],
) -> Result<(), String> {
    let sigs = envelope
        .get("signatures")
        .and_then(JsonValue::as_array)
        .ok_or_else(|| "missing DSSE signatures array".to_string())?;
    let expected = hmac_sha256(signing_key, &dsse_pae(payload_type, payload_bytes));

    for entry in sigs {
        if let Some(sig_b64) = entry.get("sig").and_then(JsonValue::as_str)
            && let Ok(sig_bytes) = base64_decode(sig_b64)
            && constant_time_eq(&sig_bytes, &expected)
        {
            return Ok(());
        }
    }

    Err("DSSE signature verification failed (tampered payload or wrong key)".to_string())
}

fn parse_in_toto_statement(payload_bytes: &[u8]) -> Result<JsonValue, String> {
    let raw = std::str::from_utf8(payload_bytes)
        .map_err(|err| format!("invalid in-toto statement UTF-8: {err}"))?;
    let stmt = ultron_json::parse(raw)
        .map_err(|err| format!("invalid in-toto statement JSON: {err}"))?;

    if stmt.get("_type").and_then(JsonValue::as_str) != Some(IN_TOTO_STATEMENT_TYPE) {
        return Err("invalid in-toto statement _type".to_string());
    }
    if stmt.get("predicateType").and_then(JsonValue::as_str) != Some(LOKI_PREDICATE_TYPE) {
        return Err("invalid Loki predicateType".to_string());
    }
    Ok(stmt)
}

fn validate_predicate(
    subject: &JsonValue,
    predicate: &JsonMap,
    expected_policy_sha256: Option<&str>,
) -> Result<VerifiedAttestation, String> {
    let policy_sha = predicate
        .get("policy_bundle_sha256")
        .and_then(JsonValue::as_str)
        .unwrap_or("")
        .to_string();

    if let Some(expected_policy) = expected_policy_sha256
        && policy_sha != expected_policy
    {
        return Err(format!(
            "policy bundle hash mismatch: attested `{policy_sha}` != expected `{expected_policy}`"
        ));
    }

    let passed = predicate
        .get("passed")
        .and_then(JsonValue::as_bool)
        .unwrap_or(false);
    let blocking_count = predicate
        .get("blocking_count")
        .and_then(JsonValue::as_u64)
        .unwrap_or(0) as usize;

    if !passed || blocking_count > 0 {
        return Err(format!(
            "attestation recorded a failed check (passed={passed}, blocking={blocking_count})"
        ));
    }

    Ok(VerifiedAttestation {
        subject_name: subject
            .get("name")
            .and_then(JsonValue::as_str)
            .unwrap_or("")
            .to_string(),
        subject_sha256: subject
            .get("digest")
            .and_then(|digest| digest.get("sha256"))
            .and_then(JsonValue::as_str)
            .unwrap_or("")
            .to_string(),
        policy_bundle_sha256: policy_sha,
        engine_sha256: predicate
            .get("engine_sha256")
            .and_then(JsonValue::as_str)
            .unwrap_or("")
            .to_string(),
        passed,
        blocking_count,
        warning_count: predicate
            .get("warning_count")
            .and_then(JsonValue::as_u64)
            .unwrap_or(0) as usize,
    })
}

pub fn verify_envelope(
    envelope: &JsonValue,
    signing_key: Option<&[u8]>,
    expected_policy_sha256: Option<&str>,
) -> Result<VerifiedAttestation, String> {
    let payload_type = envelope
        .get("payloadType")
        .and_then(JsonValue::as_str)
        .ok_or_else(|| "missing payloadType".to_string())?;
    if payload_type != DSSE_PAYLOAD_TYPE {
        return Err(format!("unexpected payloadType `{payload_type}`"));
    }

    let payload_b64 = envelope
        .get("payload")
        .and_then(JsonValue::as_str)
        .ok_or_else(|| "missing payload".to_string())?;
    let payload_bytes = base64_decode(payload_b64)?;

    if let Some(key) = signing_key {
        verify_dsse_signature(envelope, payload_type, &payload_bytes, key)?;
    }

    let stmt = parse_in_toto_statement(&payload_bytes)?;
    let subject = stmt
        .get("subject")
        .and_then(JsonValue::as_array)
        .and_then(|arr| arr.first())
        .ok_or_else(|| "missing statement subject".to_string())?;
    let Some(JsonValue::Object(predicate)) = stmt.get("predicate") else {
        return Err("missing statement predicate".to_string());
    };
    validate_predicate(subject, predicate, expected_policy_sha256)
}
