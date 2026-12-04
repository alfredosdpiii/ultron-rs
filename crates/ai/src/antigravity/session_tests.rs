//! Regression tests for Antigravity ACP tool filtering and live-session retention.

use super::client::Step;
use super::prompt::session_meta;
use super::sessions::{IDLE, answer_held_call};
use crate::types::Message;
use serde_json::{Value, json};
use std::time::Duration;

fn message(value: Value) -> Message {
    serde_json::from_value(value).unwrap()
}

#[test]
fn session_meta_disables_builtin_tools() {
    let base = session_meta(None);
    assert!(base["agy"].get("enabledTools").is_none());
    let disabled = base["agy"]["disabledTools"].as_array().expect("disabledTools list");
    assert!(disabled.iter().any(|t| t == "run_command"));
    assert!(disabled.iter().any(|t| t == "read_file"));
    assert!(!disabled.iter().any(|t| t == "call_mcp_tool"));
    assert!(!disabled.iter().any(|t| t == "rlm"));
    assert!(!disabled.iter().any(|t| t == "mcp_ultron_rlm"));

    let with_append = session_meta(Some("ultron rules"));
    assert_eq!(with_append["agy"]["disabledTools"], base["agy"]["disabledTools"]);
    assert_eq!(with_append["antigravity"]["systemPrompt"]["append"], "ultron rules");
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
