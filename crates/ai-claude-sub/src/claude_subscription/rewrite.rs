//! Request rewrites applied by the admission relay before forwarding the single admitted
//! Messages request upstream: restoring Ultron's queried tool-result frame, pinning the message
//! `cache_control` breakpoint onto stable content, dropping breakpoints on one-shot requests, and
//! enabling `eager_input_streaming` on tools.

use crate::json_ext::{parse_slice, set_field, to_vec};
use ultron_json::{JsonMap, JsonValue};

/// The queried frame could not be reconciled with native's request; payload forwards unchanged.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QueriedTurnMismatch;

pub const MISMATCH: &str = "Native request does not uniquely match Ultron tool results";

impl std::fmt::Display for QueriedTurnMismatch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(MISMATCH)
    }
}

const UNCACHEABLE: &[&str] = &["thinking", "redacted_thinking"];

fn strip_cache_control(block: &JsonValue) -> JsonValue {
    let JsonValue::Object(map) = block else {
        return block.clone();
    };
    let mut out = JsonMap::with_capacity(map.len());
    for (key, value) in map {
        if key != "cache_control" {
            out.insert(key.clone(), value.clone());
        }
    }
    JsonValue::Object(out)
}

fn block_type(block: &JsonValue) -> Option<&str> {
    block.as_object()?.get("type")?.as_str()
}

fn message_role(message: &JsonValue) -> Option<&str> {
    message.as_object()?.get("role")?.as_str()
}

fn block_at(messages: &[JsonValue], msg_idx: usize, block_idx: usize) -> Option<&JsonValue> {
    messages
        .get(msg_idx)?
        .get("content")?
        .as_array()?
        .get(block_idx)
}

fn block_at_mut(
    messages: &mut [JsonValue],
    msg_idx: usize,
    block_idx: usize,
) -> Option<&mut JsonValue> {
    messages
        .get_mut(msg_idx)?
        .get_mut("content")?
        .as_array_mut()?
        .get_mut(block_idx)
}

/// Drops plain-text context native prepends ahead of Ultron's first user turn on a conversation's
/// first request, preserving any `cache_control` from the dropped prefix onto the first host block.
fn frame_first(messages: &mut [JsonValue], queried: &[JsonValue]) -> bool {
    if messages.iter().any(|msg| message_role(msg) == Some("assistant")) {
        return false;
    }
    let Some(first) = messages.iter_mut().find(|msg| message_role(msg) == Some("user")) else {
        return false;
    };
    let Some(content) = first.get_mut("content").and_then(JsonValue::as_array_mut) else {
        return false;
    };
    if queried.is_empty() || content.len() <= queried.len() {
        return false;
    }

    let want: Vec<JsonValue> = queried.iter().map(strip_cache_control).collect();
    let starts: Vec<usize> = (0..=content.len() - queried.len())
        .filter(|&offset| {
            content[offset..offset + queried.len()]
                .iter()
                .map(strip_cache_control)
                .eq(want.iter().cloned())
        })
        .collect();
    let [offset] = starts[..] else { return false };
    let prefix_all_text = content[..offset]
        .iter()
        .all(|block| block.is_object() && block_type(block) == Some("text"));
    if offset == 0 || !prefix_all_text {
        return false;
    }

    let mark = content[..offset]
        .iter()
        .find_map(|block| block.get("cache_control").cloned());
    content.drain(..offset);
    if let (Some(mark), Some(first_host)) =
        (mark, content.first_mut().and_then(JsonValue::as_object_mut))
        && !first_host.contains_key("cache_control")
    {
        first_host.insert("cache_control".into(), mark);
    }
    true
}

/// Keeps the single message `cache_control` mark on content that the next request replays
/// unchanged. System and tool marks are never modified.
pub fn pin_message_breakpoint(payload: &[u8], queried: Option<&[JsonValue]>) -> Vec<u8> {
    let Some(queried) = queried.filter(|blocks| !blocks.is_empty()) else {
        return payload.to_vec();
    };
    pin(payload, queried).unwrap_or_else(|| payload.to_vec())
}

fn collect_block_positions(messages: &[JsonValue]) -> Vec<(usize, usize)> {
    let mut blocks = Vec::new();
    for (msg_idx, message) in messages.iter().enumerate() {
        if let Some(content) = message.get("content").and_then(JsonValue::as_array) {
            blocks.extend((0..content.len()).map(|block_idx| (msg_idx, block_idx)));
        }
    }
    blocks
}

fn stable_block_positions(
    messages: &[JsonValue],
    blocks: &[(usize, usize)],
    queried: &[JsonValue],
) -> Vec<(usize, usize)> {
    let last_assistant = messages
        .iter()
        .rposition(|msg| message_role(msg) == Some("assistant"));
    let next_idx = last_assistant.map_or(0, |last| last + 1);
    let mut stable: Vec<(usize, usize)> = blocks
        .iter()
        .copied()
        .filter(|(msg_idx, _)| last_assistant.is_some_and(|last| *msg_idx <= last))
        .collect();

    let Some(newest) = messages
        .get(next_idx)
        .filter(|msg| message_role(msg) == Some("user"))
    else {
        return stable;
    };
    let Some(content) = newest.get("content").and_then(JsonValue::as_array) else {
        return stable;
    };

    let prefix_len = content
        .iter()
        .zip(queried)
        .take_while(|(sent, host)| strip_cache_control(sent) == strip_cache_control(host))
        .count();
    let rest = &content[prefix_len..];
    if rest
        .first()
        .is_none_or(|block| block_type(block) != Some("tool_result"))
    {
        stable.extend((0..prefix_len).map(|block_idx| (next_idx, block_idx)));
    }
    stable
}

fn move_marks_to_target(
    messages: &mut [JsonValue],
    after: &[(usize, usize)],
    (target_msg, target_block): (usize, usize),
) -> Option<()> {
    let mut moved = None;
    for &(msg_idx, block_idx) in after {
        let removed = block_at_mut(messages, msg_idx, block_idx)?
            .as_object_mut()?
            .remove("cache_control");
        moved = moved.or(removed);
    }
    let target = block_at_mut(messages, target_msg, target_block)?.as_object_mut()?;
    if !target.contains_key("cache_control") {
        target.insert("cache_control".into(), moved?);
    }
    Some(())
}

fn is_cacheable(block: &JsonValue) -> bool {
    block.is_object() && !block_type(block).is_some_and(|kind| UNCACHEABLE.contains(&kind))
}

fn pin_marks(
    messages: &mut [JsonValue],
    blocks: &[(usize, usize)],
    marked: &[(usize, usize)],
    queried: &[JsonValue],
) -> Option<bool> {
    let stable = stable_block_positions(messages, blocks, queried);
    let Some(target) = stable.iter().rev().copied().find(|&(msg_idx, block_idx)| {
        block_at(messages, msg_idx, block_idx).is_some_and(is_cacheable)
    }) else {
        return Some(false);
    };

    let after: Vec<(usize, usize)> = marked
        .iter()
        .copied()
        .filter(|&pos| pos > target)
        .collect();
    if after.is_empty() {
        return Some(false);
    }
    move_marks_to_target(messages, &after, target)?;
    Some(true)
}

fn pin(payload: &[u8], queried: &[JsonValue]) -> Option<Vec<u8>> {
    let mut body = parse_slice(payload).ok()?;
    let messages = body.get_mut("messages")?.as_array_mut()?;
    if messages.iter().any(|msg| !msg.is_object()) {
        return None;
    }

    let reordered = frame_first(messages, queried);
    let blocks = collect_block_positions(messages);
    let marked: Vec<(usize, usize)> = blocks
        .iter()
        .copied()
        .filter(|&(msg_idx, block_idx)| {
            block_at(messages, msg_idx, block_idx)
                .and_then(|block| block.get("cache_control"))
                .is_some()
        })
        .collect();

    if marked.is_empty() && !reordered {
        return Some(payload.to_vec());
    }
    let moved = pin_marks(messages, &blocks, &marked, queried)?;
    if !moved && !reordered {
        return Some(payload.to_vec());
    }
    Some(to_vec(&body))
}

fn bare_text(block: &JsonValue) -> bool {
    block.as_object().is_some_and(|map| {
        map.len() == 2
            && map.get("type").and_then(JsonValue::as_str) == Some("text")
            && map.get("text").is_some_and(JsonValue::is_string)
    })
}

fn joined_text(blocks: &[JsonValue]) -> String {
    blocks
        .iter()
        .filter_map(|block| block.get("text").and_then(JsonValue::as_str))
        .collect()
}

fn restore_content(sent: &JsonValue, host: &JsonValue) -> Result<JsonValue, QueriedTurnMismatch> {
    if host.is_string() || sent.is_string() {
        let extract = |value: &JsonValue| match value {
            JsonValue::String(text) => Some(text.clone()),
            JsonValue::Array(items) if items.iter().all(bare_text) => Some(joined_text(items)),
            _ => None,
        };
        return match (extract(sent), extract(host)) {
            (Some(left), Some(right)) if left.starts_with(&right) => Ok(host.clone()),
            _ => Err(QueriedTurnMismatch),
        };
    }
    if let (JsonValue::Array(sent_items), JsonValue::Array(host_items)) = (sent, host) {
        return restore_sequence(sent_items, host_items).map(JsonValue::Array);
    }
    if sent != host {
        return Err(QueriedTurnMismatch);
    }
    Ok(host.clone())
}

fn map_without(map: &JsonMap, ignored: &[&str]) -> JsonMap {
    let mut out = JsonMap::new();
    for (key, value) in map {
        if !ignored.contains(&key.as_str()) {
            out.insert(key.clone(), value.clone());
        }
    }
    out
}

fn restore_tool_result_fields(
    sent_map: &JsonMap,
    host_map: &JsonMap,
    restored: &mut JsonMap,
) -> Result<(), QueriedTurnMismatch> {
    let error_flag = |map: &JsonMap| {
        map.get("is_error")
            .cloned()
            .unwrap_or(JsonValue::Bool(false))
    };
    match (error_flag(sent_map), error_flag(host_map)) {
        (JsonValue::Bool(left), JsonValue::Bool(right)) if left == right => {}
        _ => return Err(QueriedTurnMismatch),
    }

    let ignored = ["content", "is_error", "cache_control"];
    if map_without(sent_map, &ignored) != map_without(host_map, &ignored)
        || sent_map.contains_key("content") != host_map.contains_key("content")
    {
        return Err(QueriedTurnMismatch);
    }
    if let (Some(sent_content), Some(host_content)) =
        (sent_map.get("content"), host_map.get("content"))
    {
        restored.insert(
            "content".into(),
            restore_content(sent_content, host_content)?,
        );
    }
    Ok(())
}

fn restore_block(sent: &JsonValue, host: &JsonValue) -> Result<JsonValue, QueriedTurnMismatch> {
    let (Some(sent_map), Some(host_map)) = (sent.as_object(), host.as_object()) else {
        return Err(QueriedTurnMismatch);
    };
    let mut restored = host_map.clone();
    if block_type(host) == Some("tool_result") {
        restore_tool_result_fields(sent_map, host_map, &mut restored)?;
    } else if strip_cache_control(sent) != strip_cache_control(host) {
        return Err(QueriedTurnMismatch);
    }
    if let Some(marker) = sent_map.get("cache_control") {
        if host_map.get("cache_control").is_some_and(|own| own != marker) {
            return Err(QueriedTurnMismatch);
        }
        restored.insert("cache_control".into(), marker.clone());
    }
    Ok(JsonValue::Object(restored))
}

fn bare_text_run_end(blocks: &[JsonValue], start: usize) -> usize {
    let mut end = start + 1;
    while end < blocks.len() && bare_text(&blocks[end]) {
        end += 1;
    }
    end
}

fn restore_bare_text_run(
    sent: &[JsonValue],
    host: &[JsonValue],
    host_idx: usize,
    sent_idx: usize,
) -> Result<(usize, usize), QueriedTurnMismatch> {
    let host_end = bare_text_run_end(host, host_idx);
    let sent_end = bare_text_run_end(sent, sent_idx);
    let original = joined_text(&host[host_idx..host_end]);
    let actual = joined_text(&sent[sent_idx..sent_end]);
    let matches = if host_end == host.len() {
        actual.starts_with(&original)
    } else {
        actual == original
    };
    if !matches {
        return Err(QueriedTurnMismatch);
    }
    Ok((host_end, sent_end))
}

fn restore_sequence(
    sent: &[JsonValue],
    host: &[JsonValue],
) -> Result<Vec<JsonValue>, QueriedTurnMismatch> {
    let mut restored = Vec::new();
    let mut host_idx = 0;
    let mut sent_idx = 0;

    while host_idx < host.len() {
        if sent_idx >= sent.len() {
            return Err(QueriedTurnMismatch);
        }
        if bare_text(&host[host_idx]) && bare_text(&sent[sent_idx]) {
            let (next_host, next_sent) = restore_bare_text_run(sent, host, host_idx, sent_idx)?;
            restored.extend_from_slice(&host[host_idx..next_host]);
            host_idx = next_host;
            sent_idx = next_sent;
        } else {
            restored.push(restore_block(&sent[sent_idx], &host[host_idx])?);
            host_idx += 1;
            sent_idx += 1;
        }
    }

    if !sent[sent_idx..].iter().all(bare_text) {
        return Err(QueriedTurnMismatch);
    }
    Ok(restored)
}

fn tool_result_ids(blocks: &[JsonValue]) -> Vec<&JsonValue> {
    blocks
        .iter()
        .filter(|block| block.is_object() && block_type(block) == Some("tool_result"))
        .map(|block| block.get("tool_use_id").unwrap_or(&JsonValue::Null))
        .collect()
}

fn validate_result_ids(
    queried: &[JsonValue],
    native: &[JsonValue],
) -> Result<(), QueriedTurnMismatch> {
    let result_ids = tool_result_ids(queried);
    let mut unique = std::collections::HashSet::new();
    let invalid = result_ids
        .iter()
        .any(|id| id.as_str().is_none_or(str::is_empty) || !unique.insert(id.as_str()));
    if invalid || result_ids != tool_result_ids(native) {
        return Err(QueriedTurnMismatch);
    }
    Ok(())
}

fn newest_user_message_mut(body: &mut JsonValue) -> Result<&mut JsonValue, QueriedTurnMismatch> {
    let messages = body
        .get_mut("messages")
        .and_then(JsonValue::as_array_mut)
        .ok_or(QueriedTurnMismatch)?;
    if messages.iter().any(|msg| !msg.is_object()) {
        return Err(QueriedTurnMismatch);
    }
    let next_idx = messages
        .iter()
        .rposition(|msg| message_role(msg) == Some("assistant"))
        .map_or(0, |last| last + 1);
    let newest = messages.get_mut(next_idx).ok_or(QueriedTurnMismatch)?;
    if message_role(newest) != Some("user") {
        return Err(QueriedTurnMismatch);
    }
    Ok(newest)
}

/// Restores the queried tool-result frame anchored on Ultron's unique ordered tool result ids,
/// stripping unmarked plain text appended by native.
pub fn restore_queried_turn(
    payload: &[u8],
    queried: Option<&[JsonValue]>,
) -> Result<Vec<u8>, QueriedTurnMismatch> {
    let Some(queried) = queried.filter(|blocks| !blocks.is_empty()) else {
        return Ok(payload.to_vec());
    };
    let has_tool_result = queried
        .iter()
        .any(|block| block.is_object() && block_type(block) == Some("tool_result"));
    if !has_tool_result {
        return Ok(payload.to_vec());
    }

    let mut body = parse_slice(payload).map_err(|_| QueriedTurnMismatch)?;
    let newest = newest_user_message_mut(&mut body)?;
    let native = newest
        .get("content")
        .and_then(JsonValue::as_array)
        .ok_or(QueriedTurnMismatch)?
        .clone();
    validate_result_ids(queried, &native)?;
    let restored = restore_sequence(&native, queried)?;
    if native == restored {
        return Ok(payload.to_vec());
    }
    set_field(newest, "content", JsonValue::Array(restored));
    Ok(to_vec(&body))
}

fn rewrite_json_array(
    payload: &[u8],
    field: &str,
    mutate: impl FnOnce(&mut [JsonValue]) -> bool,
) -> Vec<u8> {
    let Ok(mut body) = parse_slice(payload) else {
        return payload.to_vec();
    };
    let Some(items) = body.get_mut(field).and_then(JsonValue::as_array_mut) else {
        return payload.to_vec();
    };
    if mutate(items) {
        to_vec(&body)
    } else {
        payload.to_vec()
    }
}

fn remove_cache_control_from_message(message: &mut JsonValue) -> bool {
    let mut dropped = false;
    let Some(blocks) = message.get_mut("content").and_then(JsonValue::as_array_mut) else {
        return false;
    };
    for block in blocks {
        if let Some(map) = block.as_object_mut()
            && map.remove("cache_control").is_some()
        {
            dropped = true;
        }
    }
    dropped
}

/// Removes message-level `cache_control` marks from tool-less one-shot requests.
pub fn drop_message_breakpoints(payload: &[u8]) -> Vec<u8> {
    rewrite_json_array(payload, "messages", |messages| {
        let mut dropped = false;
        for message in messages {
            if remove_cache_control_from_message(message) {
                dropped = true;
            }
        }
        dropped
    })
}

/// Adds `eager_input_streaming: true` to tools when absent so arguments stream behind the relay.
pub fn stream_tool_input(payload: &[u8]) -> Vec<u8> {
    rewrite_json_array(payload, "tools", |tools| {
        let mut changed = false;
        for tool in tools {
            if let Some(map) = tool.as_object_mut()
                && !map.contains_key("eager_input_streaming")
            {
                map.insert("eager_input_streaming".into(), JsonValue::Bool(true));
                changed = true;
            }
        }
        changed
    })
}
