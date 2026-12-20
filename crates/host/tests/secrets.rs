//! Replays crates/host/fixtures/secrets.json from the TypeScript masking corpus.

use crate::common::{field, json_arr, parse_json};
use host::secrets::{
    OutputMasker, SecretDetector, contains_code_secret, contains_sensitive_memory,
    mask_secrets_enabled, preview_secret, shannon_entropy,
};
use std::path::Path;
use ultron_json::JsonValue;

fn fixture() -> JsonValue {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/secrets.json");
    parse_json(&std::fs::read_to_string(path).unwrap())
}

fn joined(value: &JsonValue) -> String {
    value
        .as_array()
        .unwrap()
        .iter()
        .map(|part| part.as_str().unwrap())
        .collect()
}

#[test]
fn redaction_matches_corpus() {
    let data = fixture();
    let detector = SecretDetector::shipped();
    let mut failures = Vec::new();
    for case in field(&data, "cases").as_array().unwrap() {
        let text = joined(field(case, "text"));
        let (redacted, masked) = detector.redact_counted(&text);
        let want = (
            joined(field(case, "redacted")),
            field(case, "masked").as_u64().unwrap() as usize,
        );
        if (redacted.clone(), masked) != want {
            failures.push(format!("{text:?}: got {redacted:?}/{masked}, want {want:?}"));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn scan_scope_matches_corpus() {
    let data = fixture();
    let mut failures = Vec::new();
    for case in field(&data, "cases").as_array().unwrap() {
        let text = joined(field(case, "text"));
        let got: Vec<JsonValue> = SecretDetector::shipped()
            .scan(&text, false)
            .into_iter()
            .map(|finding| {
                json_arr([
                    JsonValue::from(finding.kind),
                    JsonValue::from(&text[finding.start..finding.end]),
                    JsonValue::from(finding.preview),
                ])
            })
            .collect();
        let want: Vec<JsonValue> = field(case, "scan")
            .as_array()
            .unwrap()
            .iter()
            .map(|finding| {
                json_arr([
                    field(finding, "kind").clone(),
                    JsonValue::from(joined(field(finding, "value"))),
                    field(finding, "preview").clone(),
                ])
            })
            .collect();
        if got != want {
            failures.push(format!("{text:?}: got {got:?}, want {want:?}"));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn sensitive_checks_match_corpus() {
    let data = fixture();
    for case in field(&data, "cases").as_array().unwrap() {
        let text = joined(field(case, "text"));
        assert_eq!(
            contains_sensitive_memory(&text),
            field(case, "sensitive_memory").as_bool().unwrap(),
            "{text:?}"
        );
        assert_eq!(
            contains_code_secret(&text),
            field(case, "code_secret").as_bool().unwrap(),
            "{text:?}"
        );
    }
}

#[test]
fn entropy_and_preview_match_ts() {
    for case in field(&fixture(), "entropy").as_array().unwrap() {
        let value = field(case, "value").as_str().unwrap();
        assert!(
            (shannon_entropy(value) - field(case, "bits").as_f64().unwrap()).abs() < 1e-12,
            "{value:?}"
        );
        assert_eq!(preview_secret(value), field(case, "preview").as_str().unwrap());
    }
}

#[test]
fn mask_switch_matches_ts() {
    let data = fixture();
    let masker = OutputMasker::default();
    let key = joined(field(&data, "known_key"));
    for case in field(&data, "off").as_array().unwrap() {
        let value = field(case, "value").as_str().unwrap();
        let (text, masked) = masker.mask_counted(&format!("k {key}"), Some(value));
        assert_eq!(
            (text, masked as u64),
            (
                joined(field(case, "text")),
                field(case, "masked").as_u64().unwrap()
            ),
            "{value:?}"
        );
    }
    assert!(mask_secrets_enabled(None));
}

#[test]
fn known_values_match_ts() {
    let data = fixture();
    let masker = OutputMasker::default();
    masker.register_secret_values(field(&data, "known").as_array().unwrap());
    for case in field(&data, "known_cases").as_array().unwrap() {
        let text = joined(field(case, "text"));
        let (out, masked) = masker.mask_counted(&text, None);
        assert_eq!(out, field(case, "redacted").as_str().unwrap(), "{text:?}");
        assert_eq!(masked as u64, field(case, "masked").as_u64().unwrap(), "{text:?}");
    }
}
