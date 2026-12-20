//! Settings values printed, trimmed and rewritten as JavaScript does.

use config::keys;
use config::models_store::ModelsStore;
use config::settings::{Settings, model_ref};
use ultron_json::JsonValue;

use crate::common::TempDir;

fn settings(key: &str, value: JsonValue) -> Settings {
    std::iter::once((key.to_string(), value)).collect()
}

#[test]
fn invalid_setting_errors_like_js() {
    let value = ultron_json::parse("-1.0").unwrap();
    assert_eq!(
        keys::websocket_connect_timeout_ms(&settings("websocketConnectTimeoutMs", value)),
        Err("Invalid websocketConnectTimeoutMs setting: -1".into())
    );
    let nested = ultron_json::parse("[1, null, [2, 3]]").unwrap();
    assert_eq!(
        keys::http_idle_timeout_ms(&settings("httpIdleTimeoutMs", nested)),
        Err("Invalid httpIdleTimeoutMs setting: 1,,2,3".into())
    );
    assert_eq!(
        keys::http_idle_timeout_ms(&settings("httpIdleTimeoutMs", JsonValue::Null)),
        Err("Invalid httpIdleTimeoutMs setting: null".into())
    );
}

#[test]
fn timeout_settings_parse_like_ts() {
    let cases = [
        (JsonValue::from(30_000), Some(30_000.0)),
        (JsonValue::from(1.9), Some(1.0)),
        (JsonValue::from(0), Some(0.0)),
        (JsonValue::from(-1), None),
        (JsonValue::from(" 1500 "), Some(1500.0)),
        (JsonValue::from("0x10"), Some(16.0)),
        (JsonValue::from("1e3"), Some(1000.0)),
        (JsonValue::from("Disabled"), Some(0.0)),
        (JsonValue::from(""), None),
        (JsonValue::from("soon"), None),
        (JsonValue::from("Infinity"), None),
        (JsonValue::Bool(true), None),
        (JsonValue::Null, None),
    ];
    for (value, expected) in cases {
        assert_eq!(keys::parse_timeout_ms(&value), expected, "{value}");
    }
}

#[test]
fn model_ref_keeps_nel_like_js_trim() {
    assert_eq!(
        model_ref(Some(&JsonValue::from(" p/m\u{85} "))),
        Some("p/m\u{85}".to_string())
    );
    assert_eq!(
        model_ref(Some(&JsonValue::from("\u{feff}p/m\u{a0}"))),
        Some("p/m".to_string())
    );
}

#[test]
fn store_rounds_large_ints_like_js() {
    let dir = TempDir::new("js-ints");
    let store = ModelsStore::new(dir.path().join("models-store.json"));
    store
        .write("p", ultron_json::parse(r#"{"limit":12345678901234567890}"#).unwrap())
        .unwrap();
    let text = std::fs::read_to_string(store.path()).unwrap();
    assert!(text.contains("\"limit\": 12345678901234567000"), "{text}");
}
