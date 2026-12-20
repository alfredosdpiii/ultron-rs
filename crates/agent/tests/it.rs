//! This crate's integration tests as one test binary: each `tests/*.rs` file is a module of it,
//! so the tests link once rather than once per file.

use ultron_json::{JsonMap, JsonValue};

#[path = "loop.rs"]
mod r#loop;
#[path = "validation.rs"]
mod validation;

pub(crate) fn field<'a>(value: &'a JsonValue, key: &str) -> &'a JsonValue {
    value
        .get(key)
        .unwrap_or_else(|| panic!("missing field '{key}'"))
}

pub(crate) fn json_object(entries: &[(&str, JsonValue)]) -> JsonValue {
    let mut map = JsonMap::new();
    for (key, val) in entries {
        map.insert((*key).to_string(), val.clone());
    }
    JsonValue::Object(map)
}

pub(crate) fn text_blocks(text: &str) -> Vec<ai_types::UserContent> {
    vec![ai_types::UserContent::Text(ai_types::TextContent {
        text: text.to_string(),
        text_signature: None,
    })]
}

pub(crate) fn user_message(text: &str) -> ai_types::Message {
    ai_types::Message::User(ai_types::UserMessage {
        content: ai_types::UserMessageContent::Blocks(text_blocks(text)),
        timestamp: 1,
    })
}

fn zero_timestamps(value: &mut JsonValue) {
    if let JsonValue::Array(items) = value {
        items.iter_mut().for_each(zero_timestamps);
        return;
    }
    let JsonValue::Object(map) = value else {
        return;
    };
    for (key, val) in map.iter_mut() {
        if key == "timestamp" {
            *val = JsonValue::from(0);
        } else {
            zero_timestamps(val);
        }
    }
}

/// Concurrent tools finish in completion order, which differs between JS microtasks and Rust
/// polling: sort each run of consecutive update/end events by tool call id (stable).
fn order_concurrent_completions(events: &mut [JsonValue]) {
    let is_completion = |event: &JsonValue| {
        matches!(
            event.get("type").and_then(JsonValue::as_str),
            Some("tool_execution_update" | "tool_execution_end")
        )
    };
    let mut start = 0;
    while start < events.len() {
        let mut end = start;
        while end < events.len() && is_completion(&events[end]) {
            end += 1;
        }
        if end > start {
            events[start..end].sort_by(|lhs, rhs| {
                let left_id = lhs.get("toolCallId").and_then(JsonValue::as_str);
                let right_id = rhs.get("toolCallId").and_then(JsonValue::as_str);
                left_id.cmp(&right_id)
            });
            start = end;
        } else {
            start += 1;
        }
    }
}

/// JSON numbers compare as JS numbers do (0.0 is 0), timestamps compare as 0, and concurrent tool
/// completions are ordered deterministically by `toolCallId`.
pub(crate) fn normalize(value: JsonValue) -> JsonValue {
    let mut value = jsrt::json::normalize_numbers(value);
    zero_timestamps(&mut value);
    if let JsonValue::Array(items) = &mut value {
        order_concurrent_completions(items);
    }
    value
}
