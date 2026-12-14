//! Regression tests for Antigravity ACP tool filtering and live-session retention.

use super::client::{Step, agy_acp_args};
use super::prompt::{session_meta, supports_eager_mcp_servers};
use super::sessions::{IDLE, answer_held_call};
use crate::types::Message;
use serde_json::{Value, json};
use std::time::Duration;

fn message(value: Value) -> Message {
    serde_json::from_value(value).unwrap()
}

#[test]
fn session_meta_omitted_when_empty() {
    assert_eq!(session_meta(None, &[]), None);
}

#[test]
fn session_meta_appends_system_prompt_without_disabling_tools() {
    assert_eq!(
        session_meta(Some("ultron rules"), &[]),
        Some(json!({"antigravity": {"systemPrompt": {"append": "ultron rules"}}}))
    );
}

#[test]
fn session_meta_exposes_ultron_eagerly() {
    assert_eq!(
        session_meta(Some("ultron rules"), &["ultron"]),
        Some(json!({"antigravity": {"systemPrompt": {"append": "ultron rules"}, "eagerMcpServers": ["ultron"]}})),
        "only antigravity meta, no agy.disabledTools denylist"
    );
}

#[test]
fn eager_mcp_servers_gated_on_agy_1_5_26() {
    let init = |version: &str| json!({"agentInfo": {"version": version}});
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
        !supports_eager_mcp_servers(&json!({})),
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
    let zero_cost = json!({"input": 0.0, "output": 0.0, "cacheRead": 0.0, "cacheWrite": 0.0, "total": 0.0});
    let zero_usage = json!({
        "input": 0,
        "output": 0,
        "cacheRead": 0,
        "cacheWrite": 0,
        "totalTokens": 0,
        "cost": zero_cost
    });
    let delta = vec![
        message(json!({
            "role": "assistant",
            "content": [{"type": "toolCall", "id": "call-1", "name": "rlm", "arguments": {"code": "1+1"}}],
            "api": "antigravity-cli",
            "provider": "antigravity-cli",
            "model": "offline-test",
            "usage": zero_usage,
            "stopReason": "toolUse",
            "timestamp": 0
        })),
        message(json!({
            "role": "toolResult",
            "toolCallId": "call-1",
            "toolName": "rlm",
            "content": [{"type": "text", "text": "2"}],
            "isError": false,
            "timestamp": 0
        })),
        message(json!({
            "role": "system",
            "content": "reminder: check tests",
            "timestamp": 0
        })),
    ];

    let Some(Step::Answer(answer)) = answer_held_call("call-1", &delta) else {
        panic!("expected Step::Answer to keep live session");
    };
    let blocks = answer["content"].as_array().expect("content blocks");
    assert_eq!(blocks.len(), 2);
    assert_eq!(blocks[0]["text"], "2");
    assert_eq!(
        blocks[1]["text"],
        "[System notice while tool ran]\nreminder: check tests"
    );
}
