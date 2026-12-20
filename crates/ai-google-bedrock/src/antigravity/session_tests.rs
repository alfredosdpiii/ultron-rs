//! Regression tests for Antigravity ACP tool filtering and live-session retention.

use std::time::Duration;

use ai_types::types::Message;
use ultron_json::{JsonDecode, JsonMap, JsonValue};

use super::client::{Step, agy_acp_args};
use super::prompt::{session_meta, supports_eager_mcp_servers};
use super::sessions::{IDLE, answer_held_call};
use crate::provider::json_object;

fn message(value: JsonValue) -> Message {
    Message::from_json(&value).unwrap()
}

#[test]
fn session_meta_omitted_when_empty() {
    assert_eq!(session_meta(None, &[]), None);
}

#[test]
fn session_meta_appends_system_prompt() {
    assert_eq!(
        session_meta(Some("ultron rules"), &[]),
        Some(json_object([(
            "antigravity",
            json_object([(
                "systemPrompt",
                json_object([("append", JsonValue::String("ultron rules".into()))]),
            )]),
        )]))
    );
}

#[test]
fn session_meta_exposes_ultron_eagerly() {
    assert_eq!(
        session_meta(Some("ultron rules"), &["ultron"]),
        Some(json_object([(
            "antigravity",
            json_object([
                (
                    "systemPrompt",
                    json_object([("append", JsonValue::String("ultron rules".into()))]),
                ),
                (
                    "eagerMcpServers",
                    JsonValue::Array(vec![JsonValue::String("ultron".into())]),
                ),
            ]),
        )])),
        "only antigravity meta, no agy.disabledTools denylist"
    );
}

#[test]
fn eager_mcp_servers_gated_on_agy_1_5_26() {
    let init = |version: &str| {
        json_object([(
            "agentInfo",
            json_object([("version", JsonValue::String(version.to_string()))]),
        )])
    };
    for version in ["1.5.26", "v1.5.30", "agy_acp_server_1.6.0"] {
        assert!(
            supports_eager_mcp_servers(&init(version)),
            "{version} supports eager MCP servers"
        );
    }
    for version in ["1.5.25", "1.4.9", "garbage"] {
        assert!(
            !supports_eager_mcp_servers(&init(version)),
            "{version} predates eager MCP servers"
        );
    }
    assert!(
        !supports_eager_mcp_servers(&JsonValue::Object(JsonMap::new())),
        "missing version is unsupported"
    );
}

#[test]
fn agy_launches_plain_acp() {
    assert_eq!(agy_acp_args(), ["acp"]);
}

#[test]
fn idle_window_matches_long_pauses() {
    assert!(IDLE >= Duration::from_mins(30));
}

#[test]
fn held_call_keeps_system_notice() {
    let zero_cost = json_object([
        ("input", JsonValue::from(0.0f64)),
        ("output", JsonValue::from(0.0f64)),
        ("cacheRead", JsonValue::from(0.0f64)),
        ("cacheWrite", JsonValue::from(0.0f64)),
        ("total", JsonValue::from(0.0f64)),
    ]);

    let zero_usage = json_object([
        ("input", JsonValue::from(0u64)),
        ("output", JsonValue::from(0u64)),
        ("cacheRead", JsonValue::from(0u64)),
        ("cacheWrite", JsonValue::from(0u64)),
        ("totalTokens", JsonValue::from(0u64)),
        ("cost", zero_cost),
    ]);

    let tool_call = json_object([
        ("type", JsonValue::String("toolCall".into())),
        ("id", JsonValue::String("call-1".into())),
        ("name", JsonValue::String("rlm".into())),
        (
            "arguments",
            json_object([("code", JsonValue::String("1+1".into()))]),
        ),
    ]);
    let delta = vec![
        message(json_object([
            ("role", JsonValue::String("assistant".into())),
            ("content", JsonValue::Array(vec![tool_call])),
            ("api", JsonValue::String("antigravity-cli".into())),
            ("provider", JsonValue::String("antigravity-cli".into())),
            ("model", JsonValue::String("offline-test".into())),
            ("usage", zero_usage),
            ("stopReason", JsonValue::String("toolUse".into())),
            ("timestamp", JsonValue::from(0i64)),
        ])),
        message(json_object([
            ("role", JsonValue::String("toolResult".into())),
            ("toolCallId", JsonValue::String("call-1".into())),
            ("toolName", JsonValue::String("rlm".into())),
            (
                "content",
                JsonValue::Array(vec![json_object([
                    ("type", JsonValue::String("text".into())),
                    ("text", JsonValue::String("2".into())),
                ])]),
            ),
            ("isError", JsonValue::Bool(false)),
            ("timestamp", JsonValue::from(0i64)),
        ])),
        message(json_object([
            ("role", JsonValue::String("system".into())),
            ("content", JsonValue::String("reminder: check tests".into())),
            ("timestamp", JsonValue::from(0i64)),
        ])),
    ];

    let Some(Step::Answer(answer)) = answer_held_call("call-1", &delta) else {
        panic!("expected Step::Answer to keep live session");
    };
    let blocks = answer
        .get("content")
        .and_then(JsonValue::as_array)
        .expect("content blocks");
    assert_eq!(blocks.len(), 2);
    assert_eq!(blocks[0].get("text"), Some(&JsonValue::String("2".into())));
    assert_eq!(
        blocks[1].get("text"),
        Some(&JsonValue::String(
            "[System notice while tool ran]\nreminder: check tests".into()
        ))
    );
}
