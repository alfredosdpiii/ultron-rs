//! The streaming assistant message, folded from `message_update` frames.
//!
//! - `text_start` / `thinking_start` open an empty block at the frame's index; `*_delta` appends;
//!   `*_end` sets the block's final text.
//! - `toolcall_start` opens a call (`id`, `toolName` from the frame) with empty arguments;
//!   `toolcall_delta` appends to its streamed argument text, kept beside the call as `partialJson`,
//!   and parses it via `jsrt::json_parse::parse_streaming_json`; `toolcall_end` puts the finished
//!   call in its place.
//!
//! A `message_update` from an older worker still carries `message`: it replaces the fold
//! ([`message_of`]).

use ultron_json::{JsonMap as Map, JsonValue as Value, json_object};

/// The streamed argument text of a tool call still being written (dropped when the call ends).
pub const PARTIAL_JSON: &str = "partialJson";

/// Fold one `message_update` event into `message` (the streaming message so far): its frame, and
/// its usage.
pub fn fold_update(message: &mut Value, event: &Value) {
    if let Some(usage) = event.get("usage").filter(|usage| !usage.is_null())
        && let Some(map) = message.as_object_mut()
    {
        map.insert("usage".to_string(), usage.clone());
    }
    if let Some(frame) = event.get("frame") {
        fold_frame(message, frame);
    }
}

/// The message an update gives a watcher that had none: an older worker's whole message, else
/// nothing.
pub fn message_of(event: &Value) -> Option<&Value> {
    event.get("message").filter(|message| message.is_object())
}

fn replacement_block(kind: &str, frame: &Value) -> Option<Value> {
    match kind {
        "text_start" => Some(json_object!("type" => "text", "text" => "")),
        "thinking_start" => Some(json_object!("type" => "thinking", "thinking" => "")),
        "toolcall_start" => {
            let id = frame.get("id").cloned().unwrap_or(Value::Null);
            let name = frame.get("toolName").cloned().unwrap_or(Value::Null);
            Some(json_object!(
                "type" => "toolCall",
                "id" => id,
                "name" => name,
                "arguments" => Value::Object(Map::new()),
            ))
        }
        "toolcall_end" => frame
            .get("toolCall")
            .filter(|call| call.is_object())
            .cloned(),
        _ => None,
    }
}

fn set_content_block(content: &mut Vec<Value>, index: usize, block: Value) {
    if index < content.len() {
        content[index] = block;
    } else {
        content.resize(index, Value::Null);
        content.push(block);
    }
}

fn apply_block_delta(block: &mut Map, kind: &str, frame: &Value) {
    match kind {
        "text_delta" | "thinking_delta" => {
            let key = if kind == "text_delta" { "text" } else { "thinking" };
            let delta = frame.get("delta").and_then(Value::as_str).unwrap_or_default();
            append(block, key, delta);
        }
        "text_end" | "thinking_end" => {
            let key = if kind == "text_end" { "text" } else { "thinking" };
            if let Some(text) = frame.get("content").and_then(Value::as_str) {
                block.insert(key.into(), text.into());
            }
        }
        "toolcall_delta" => {
            let delta = frame.get("delta").and_then(Value::as_str).unwrap_or_default();
            append(block, PARTIAL_JSON, delta);
            let partial = block
                .get(PARTIAL_JSON)
                .and_then(Value::as_str)
                .unwrap_or_default();
            let arguments = jsrt::json_parse::parse_streaming_json(partial);
            block.insert("arguments".into(), arguments);
        }
        _ => {}
    }
}

pub fn fold_frame(message: &mut Value, frame: &Value) {
    let Some(kind) = frame.get("type").and_then(Value::as_str) else {
        return;
    };
    let Some(index) = frame
        .get("contentIndex")
        .and_then(Value::as_u64)
        .map(|idx| idx as usize)
    else {
        return;
    };
    let Some(map) = message.as_object_mut() else {
        return;
    };
    if !map.get("content").is_some_and(Value::is_array) {
        map.insert("content".to_string(), Value::Array(Vec::new()));
    }
    let Some(content) = map.get_mut("content").and_then(Value::as_array_mut) else {
        return;
    };
    if let Some(block) = replacement_block(kind, frame) {
        set_content_block(content, index, block);
        return;
    }
    if let Some(block) = content.get_mut(index).and_then(Value::as_object_mut) {
        apply_block_delta(block, kind, frame);
    }
}

fn append(block: &mut Map, key: &str, delta: &str) {
    match block.get_mut(key) {
        Some(Value::String(text)) => text.push_str(delta),
        _ => {
            block.insert(key.into(), delta.into());
        }
    }
}
