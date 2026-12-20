//! Outputs that follow JavaScript once the helpers moved to `jsrt` (expected values printed by
//! node).

use crate::common::{json_map, json_obj, parse_json, tempdir};
use mcp::results::{format_size, to_model_content};
use ultron_json::JsonValue;

#[test]
fn format_size_rounds_ties() {
    assert_eq!(format_size(1280), "1.3KB");
    assert_eq!(format_size(1_310_720), "1.3MB");
    assert_eq!(format_size(1126), "1.1KB");
    assert_eq!(format_size(1023), "1023B");
}

#[test]
fn binary_resource_base64_parity() {
    let block = parse_json(
        r#"{
            "type": "resource",
            "resource": { "uri": "file:///x.txt", "mimeType": "text/plain", "blob": "aGVs*bG8=" }
        }"#,
    );
    let save = |_: &[u8], _: &str| -> Result<String, String> { Err("unused".into()) };
    let content = to_model_content("s", &[block], false, &save);
    assert_eq!(
        content,
        [json_obj([
            ("type", JsonValue::from("text")),
            ("text", JsonValue::from("hello")),
        ])]
    );
}

#[test]
fn structured_content_stringify() {
    let content = mcp::content::to_llm_content(&parse_json(
        r#"{ "structuredContent": { "b": 1.0, "10": 2 } }"#,
    ));
    assert_eq!(
        content[0].get("text").and_then(JsonValue::as_str),
        Some("{\n  \"10\": 2,\n  \"b\": 1\n}")
    );
}

#[test]
fn config_edit_rounds_large_ints() {
    let dir = tempdir();
    let path = dir.path().join("mcp.json");
    std::fs::write(&path, "{\n    \"big\": 12345678901234567890\n}\n").unwrap();
    let config = json_map([("command", JsonValue::from("x"))]);
    mcp::edit::add_server_config(&path, "a", config).unwrap();
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(
        text.starts_with("{\n    \"big\": 12345678901234567000,\n"),
        "{text}"
    );
}

#[test]
fn log_line_iso_year_format() {
    let line = mcp::log::format_log_message(
        "s",
        Some(&json_obj([
            ("level", JsonValue::from("info")),
            ("data", JsonValue::from("hi")),
        ])),
        253_402_300_800_000,
    );
    assert!(
        line.starts_with("+010000-01-01T00:00:00.000Z [s] info"),
        "{line}"
    );
}
