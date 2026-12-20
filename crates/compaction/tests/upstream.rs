//! Ported from `packages/coding-agent/test/compaction-serialization.test.ts`, with literal
//! expectations.

use compaction::serialize_conversation;
use ultron_json::{JsonMap, JsonValue};

fn text_block(text: &str) -> JsonValue {
    let mut block = JsonMap::new();
    block.insert("type".into(), "text".into());
    block.insert("text".into(), text.into());
    JsonValue::Object(block)
}

fn tool_result(text: &str) -> JsonValue {
    let mut map = JsonMap::new();
    map.insert("role".into(), "toolResult".into());
    map.insert("toolCallId".into(), "tc1".into());
    map.insert("toolName".into(), "read".into());
    map.insert("content".into(), JsonValue::Array(vec![text_block(text)]));
    map.insert("isError".into(), false.into());
    map.insert("timestamp".into(), 1i64.into());
    JsonValue::Object(map)
}

fn role_message(role: &str, text: &str, stop_reason: Option<&str>) -> JsonValue {
    let mut map = JsonMap::new();
    map.insert("role".into(), role.into());
    map.insert("content".into(), JsonValue::Array(vec![text_block(text)]));
    if let Some(reason) = stop_reason {
        map.insert("stopReason".into(), reason.into());
    }
    map.insert("timestamp".into(), 1i64.into());
    JsonValue::Object(map)
}

#[test]
fn truncates_long_tool_results() {
    let result = serialize_conversation(&[tool_result(&"x".repeat(5000))]);
    assert_eq!(
        result,
        format!(
            "[Tool result]: {}\n\n[... 3000 more characters truncated]",
            "x".repeat(2000)
        )
    );
}

#[test]
fn keeps_short_tool_results() {
    let short = "x".repeat(1500);
    assert_eq!(
        serialize_conversation(&[tool_result(&short)]),
        format!("[Tool result]: {short}")
    );
}

#[test]
fn keeps_user_and_assistant_text() {
    let long = "y".repeat(5000);
    let messages = [
        role_message("user", &long, None),
        role_message("assistant", &long, Some("stop")),
    ];
    assert_eq!(
        serialize_conversation(&messages),
        format!("[User]: {long}\n\n[Assistant]: {long}")
    );
}

/// Lengths count UTF-16 units like JavaScript; a cut inside a surrogate pair drops the half pair
/// instead of keeping a lone surrogate (Rust strings cannot hold one).
#[test]
fn truncates_utf16_pairs_whole() {
    let text = format!("{}😀tail", "a".repeat(1999));
    assert_eq!(
        serialize_conversation(&[tool_result(&text)]),
        format!(
            "[Tool result]: {}\n\n[... 5 more characters truncated]",
            "a".repeat(1999)
        )
    );
}
