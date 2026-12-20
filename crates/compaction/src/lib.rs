//! Context compaction and branch summarization, ported from
//! `packages/coding-agent/src/core/compaction/` (`compaction.ts`, `branch-summarization.ts`,
//! `utils.ts`).
//!
//! Session entries and agent messages are JSON values in the session file format (see
//! `session-file`), so custom roles (`bashExecution`, `custom`, `branchSummary`,
//! `compactionSummary`) and unknown fields pass through untouched. Summaries are produced by a
//! caller-supplied async model call that receives a [`SummaryRequest`] built from `ai_types` and
//! returns the provider's [`AssistantMessage`]; this crate does no I/O.

#![forbid(unsafe_code)]

mod branch;
mod bug_summary;
mod ordered_set;

use std::collections::HashSet;

use ai_types::transcript::{ContextUsageEstimate, normalize_context};
use ai_types::{
    AssistantContent, AssistantMessage, Context, Cost, Message, Model, StopReason, TextContent,
    TranscriptContext, Usage, UserContent, UserMessage, UserMessageContent,
};
use jsrt::utf16;
use protocol::custom_types;
use session_file::{
    Leaf,
    ProjectedEntry,
    SessionProjection,
    build_projected_entries,
    current_system_message,
    js,
};
use session_journal::context::convert_to_llm;
use ultron_json::{JsonEncode, JsonMap, JsonValue};

pub use branch::{
    BranchPreparation,
    BranchSummary,
    BranchSummaryError,
    BranchSummaryOptions,
    collect_entries_for_branch_summary,
    generate_branch_summary,
    prepare_branch_entries,
};
pub use bug_summary::{bug_summary_request, bug_summary_text};
pub use ordered_set::OrderedSet;

pub(crate) fn str_of<'a>(value: &'a JsonValue, key: &str) -> Option<&'a str> {
    value.get(key).and_then(JsonValue::as_str)
}

fn role(message: &JsonValue) -> Option<&str> {
    str_of(message, "role")
}

pub(crate) fn entry_type(entry: &JsonValue) -> Option<&str> {
    str_of(entry, "type")
}

/// `contentText(content, separator)`: a string as is, else the text blocks joined.
fn content_text(content: Option<&JsonValue>, separator: &str) -> String {
    match content {
        Some(JsonValue::String(text)) => text.clone(),
        Some(JsonValue::Array(blocks)) => blocks
            .iter()
            .filter(|block| str_of(block, "type") == Some("text"))
            .map(|block| js::join_string(block.get("text")))
            .collect::<Vec<_>>()
            .join(separator),
        _ => String::new(),
    }
}

/// Files touched by `read`, `write` and `edit` tool calls, in first-seen order.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FileOperations {
    pub read: OrderedSet<String>,
    pub written: OrderedSet<String>,
    pub edited: OrderedSet<String>,
}

/// `extractFileOpsFromMessage`: records the `path` argument of assistant `read`/`write`/`edit`
/// tool calls.
pub fn extract_file_ops_from_message(message: &JsonValue, ops: &mut FileOperations) {
    if role(message) != Some("assistant") {
        return;
    }
    let Some(blocks) = message.get("content").and_then(JsonValue::as_array) else {
        return;
    };

    for block in blocks {
        if str_of(block, "type") != Some("toolCall") || block.get("name").is_none() {
            continue;
        }
        let Some(path) = block.get("arguments").and_then(|args| str_of(args, "path")) else {
            continue;
        };
        if path.is_empty() {
            continue;
        }
        let target = match str_of(block, "name") {
            Some("read") => &mut ops.read,
            Some("write") => &mut ops.written,
            Some("edit") => &mut ops.edited,
            _ => continue,
        };
        target.insert(path.to_string());
    }
}

/// `computeFileLists`: `(read-only files, modified files)`, each sorted.
pub fn compute_file_lists(ops: &FileOperations) -> (Vec<String>, Vec<String>) {
    let modified: OrderedSet<&String> = ops.edited.iter().chain(&ops.written).collect();
    let mut read_files: Vec<String> = ops
        .read
        .iter()
        .filter(|file| !modified.contains(file))
        .cloned()
        .collect();
    let mut modified_files: Vec<String> = modified.into_iter().cloned().collect();

    utf16::sort(&mut read_files);
    utf16::sort(&mut modified_files);
    (read_files, modified_files)
}

/// `formatFileOperations`: the `<read-files>`/`<modified-files>` sections appended to a summary.
pub fn format_file_operations(read_files: &[String], modified_files: &[String]) -> String {
    let mut sections = Vec::new();
    if !read_files.is_empty() {
        sections.push(format!("<read-files>\n{}\n</read-files>", read_files.join("\n")));
    }
    if !modified_files.is_empty() {
        sections.push(format!(
            "<modified-files>\n{}\n</modified-files>",
            modified_files.join("\n")
        ));
    }
    if sections.is_empty() {
        return String::new();
    }
    format!("\n\n{}", sections.join("\n\n"))
}

const TOOL_RESULT_MAX_CHARS: usize = 2000;

fn truncate_for_summary(text: &str, max_chars: usize) -> String {
    let len = utf16::len(text);
    if len <= max_chars {
        return text.to_string();
    }
    format!(
        "{}\n\n[... {} more characters truncated]",
        utf16::head(text, max_chars),
        len - max_chars
    )
}

fn format_tool_call(block: &JsonValue) -> String {
    let args = match block.get("arguments") {
        Some(JsonValue::Object(map)) => jsrt::json::object_entries(map)
            .into_iter()
            .map(|(key, val)| format!("{key}={}", jsrt::json::stringify(val)))
            .collect::<Vec<_>>()
            .join(", "),
        _ => String::new(),
    };
    format!("{}({args})", js::join_string(block.get("name")))
}

fn push_assistant_parts(message: &JsonValue, parts: &mut Vec<String>) {
    let blocks = message
        .get("content")
        .and_then(JsonValue::as_array)
        .map_or(&[][..], Vec::as_slice);
    let mut thinking = Vec::new();
    let mut calls = Vec::new();

    for block in blocks {
        match str_of(block, "type") {
            Some("thinking") => thinking.push(js::join_string(block.get("thinking"))),
            Some("toolCall") => calls.push(format_tool_call(block)),
            _ => {}
        }
    }

    if !thinking.is_empty() {
        parts.push(format!("[Assistant thinking]: {}", thinking.join("\n")));
    }
    if blocks.iter().any(|block| str_of(block, "type") == Some("text")) {
        parts.push(format!("[Assistant]: {}", content_text(message.get("content"), "\n")));
    }
    if !calls.is_empty() {
        parts.push(format!("[Assistant tool calls]: {}", calls.join("; ")));
    }
}

fn push_user_part(message: &JsonValue, parts: &mut Vec<String>) {
    let content = content_text(message.get("content"), "");
    if !content.is_empty() {
        parts.push(format!("[User]: {content}"));
    }
}

fn push_tool_result_part(message: &JsonValue, parts: &mut Vec<String>) {
    let content = content_text(message.get("content"), "");
    if !content.is_empty() {
        let truncated = truncate_for_summary(&content, TOOL_RESULT_MAX_CHARS);
        parts.push(format!("[Tool result]: {truncated}"));
    }
}

/// `serializeConversation`: LLM messages (see [`convert_to_llm`]) as `[Role]: ...` text, so the
/// summarizer reads the transcript instead of continuing it. Tool results are cut to 2000 chars.
pub fn serialize_conversation(messages: &[JsonValue]) -> String {
    let mut parts = Vec::new();
    for message in messages {
        match role(message) {
            Some("user") => push_user_part(message, &mut parts),
            Some("assistant") => push_assistant_parts(message, &mut parts),
            Some("toolResult") => push_tool_result_part(message, &mut parts),
            _ => {}
        }
    }
    parts.join("\n\n")
}

/// [`convert_to_llm`] for a summary's conversation (Rust-only): recalled long-term memory and the
/// active refinements are left out. They came from memory and the ledger; a summary that repeated
/// them would be kept or proposed again as if the session had learned them.
pub fn convert_for_summary(messages: &[JsonValue]) -> Vec<JsonValue> {
    let is_recalled = |msg: &JsonValue| {
        role(msg) == Some("custom")
            && matches!(
                msg.get("customType").and_then(JsonValue::as_str),
                Some(custom_types::RECALLED_MEMORY | custom_types::REFINEMENTS)
            )
    };
    if !messages.iter().any(is_recalled) {
        return convert_to_llm(messages);
    }
    let kept: Vec<JsonValue> = messages
        .iter()
        .filter(|msg| !is_recalled(msg))
        .cloned()
        .collect();
    convert_to_llm(&kept)
}

const SUMMARIZATION_SYSTEM_PROMPT: &str = concat!(
    "You are a context summarization assistant. Your task is to read a conversation between a ",
    "user and an AI assistant, then produce a structured summary following the exact format ",
    "specified.\n\n",
    "Do NOT continue the conversation. Do NOT respond to any questions in the conversation. ",
    "ONLY output the structured summary.",
);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CompactionSettings {
    pub enabled: bool,
    pub reserve_tokens: u64,
    pub keep_recent_tokens: u64,
}

impl Default for CompactionSettings {
    fn default() -> Self {
        CompactionSettings {
            enabled: true,
            reserve_tokens: 16384,
            keep_recent_tokens: 20000,
        }
    }
}

fn number(value: &JsonValue, key: &str) -> u64 {
    value
        .get(key)
        .and_then(JsonValue::as_f64)
        .map_or(0, |num| num as u64)
}

/// `calculateContextTokens`: `totalTokens`, else the sum of input, output and cache tokens.
pub fn calculate_context_tokens(usage: &JsonValue) -> u64 {
    match number(usage, "totalTokens") {
        0 => {
            number(usage, "input")
                + number(usage, "output")
                + number(usage, "cacheRead")
                + number(usage, "cacheWrite")
        }
        total => total,
    }
}

/// Usage of an assistant message that completed and reported a non-zero count.
fn assistant_usage(message: &JsonValue) -> Option<&JsonValue> {
    if role(message) != Some("assistant")
        || matches!(str_of(message, "stopReason"), Some("aborted" | "error"))
    {
        return None;
    }
    message
        .get("usage")
        .filter(|usage| jsrt::value::truthy(Some(usage)) && calculate_context_tokens(usage) > 0)
}

const ESTIMATED_IMAGE_CHARS: usize = 4800;

fn text_and_image_chars(content: Option<&JsonValue>) -> usize {
    match content {
        Some(JsonValue::String(text)) => utf16::len(text),
        Some(JsonValue::Array(blocks)) => blocks
            .iter()
            .map(|block| match str_of(block, "type") {
                Some("text") => str_of(block, "text").map_or(0, utf16::len),
                Some("image") => ESTIMATED_IMAGE_CHARS,
                _ => 0,
            })
            .sum(),
        _ => 0,
    }
}

fn assistant_content_chars(message: &JsonValue) -> usize {
    message
        .get("content")
        .and_then(JsonValue::as_array)
        .map_or(&[][..], Vec::as_slice)
        .iter()
        .map(|block| match str_of(block, "type") {
            Some("text") => str_of(block, "text").map_or(0, utf16::len),
            Some("thinking") => str_of(block, "thinking").map_or(0, utf16::len),
            Some("toolCall") => {
                let name_len = str_of(block, "name").map_or(0, utf16::len);
                let args_len = block
                    .get("arguments")
                    .map_or(0, |args| utf16::len(&jsrt::json::stringify(args)));
                name_len + args_len
            }
            _ => 0,
        })
        .sum()
}

fn system_message_chars(message: &JsonValue) -> usize {
    let sections: usize = match message.get("sections") {
        Some(JsonValue::Object(map)) => map
            .values()
            .filter_map(JsonValue::as_str)
            .map(utf16::len)
            .sum(),
        _ => 0,
    };
    let tools = message
        .get("toolsAdded")
        .filter(|tools| jsrt::value::truthy(Some(tools)))
        .map_or(0, |tools| utf16::len(&jsrt::json::stringify(tools)));
    text_and_image_chars(message.get("content")) + sections + tools
}

/// `estimateTokens`: characters / 4, rounded up (an overestimate); images count 4800 characters.
pub fn estimate_tokens(message: &JsonValue) -> u64 {
    let field_len = |key: &str| str_of(message, key).map_or(0, utf16::len);
    let chars = match role(message) {
        Some("system") => system_message_chars(message),
        Some("user" | "custom" | "toolResult") => text_and_image_chars(message.get("content")),
        Some("assistant") => assistant_content_chars(message),
        Some("bashExecution") => field_len("command") + field_len("output"),
        Some("branchSummary" | "compactionSummary") => field_len("summary"),
        _ => 0,
    };
    chars.div_ceil(4) as u64
}

/// `estimateContextTokens`: the newest valid assistant usage plus estimates for the messages after it.
pub fn estimate_context_tokens(messages: &[JsonValue]) -> ContextUsageEstimate {
    let last = messages
        .iter()
        .enumerate()
        .rev()
        .find_map(|(idx, msg)| assistant_usage(msg).map(|usage| (calculate_context_tokens(usage), idx)));

    match last {
        None => {
            let tokens = messages.iter().map(estimate_tokens).sum();
            ContextUsageEstimate {
                tokens,
                usage_tokens: 0,
                trailing_tokens: tokens,
                last_usage_index: None,
            }
        }
        Some((usage_tokens, index)) => {
            let trailing_tokens: u64 = messages[index + 1..].iter().map(estimate_tokens).sum();
            ContextUsageEstimate {
                tokens: usage_tokens + trailing_tokens,
                usage_tokens,
                trailing_tokens,
                last_usage_index: Some(index),
            }
        }
    }
}

fn latest_projected_usage<'a>(
    entries: &[ProjectedEntry<'a>],
) -> Option<(ContextUsageEstimate, Option<&'a JsonValue>)> {
    let mut msg_idx: usize = entries.iter().map(|entry| entry.messages.len()).sum();
    let mut trailing_tokens = 0u64;

    for entry in entries.iter().rev() {
        for message in entry.messages.iter().rev() {
            msg_idx -= 1;
            let Some(usage) = assistant_usage(message) else {
                trailing_tokens += estimate_tokens(message);
                continue;
            };

            let usage_tokens = calculate_context_tokens(usage);
            let estimate = ContextUsageEstimate {
                tokens: usage_tokens + trailing_tokens,
                usage_tokens,
                trailing_tokens,
                last_usage_index: Some(msg_idx),
            };
            let entry_id = entry
                .source
                .get("id")
                .filter(|id| jsrt::value::truthy(Some(id)));
            return Some((estimate, entry_id));
        }
    }
    None
}

fn estimate_projected_entries_tokens(
    entries: &[ProjectedEntry<'_>],
    branch_entries: &[JsonValue],
) -> ContextUsageEstimate {
    if let Some((estimate, usage_entry_id)) = latest_projected_usage(entries) {
        let usage_pos = usage_entry_id
            .and_then(|id| branch_entries.iter().position(|entry| entry.get("id") == Some(id)));
        let invalidating = branch_entries
            .iter()
            .rposition(|entry| matches!(entry_type(entry), Some("context_edit" | "compaction")));
        if usage_pos.is_some_and(|pos| invalidating.is_none_or(|inv| pos > inv)) {
            return estimate;
        }
    }

    let system_msgs: Vec<JsonValue> = entries
        .iter()
        .flat_map(|entry| entry.messages.iter())
        .filter(|msg| role(msg) == Some("system"))
        .cloned()
        .collect();
    let system_tokens = current_system_message(&system_msgs).map_or(0, |msg| estimate_tokens(&msg));
    let other_tokens: u64 = entries
        .iter()
        .flat_map(|entry| entry.messages.iter())
        .filter(|msg| role(msg) != Some("system"))
        .map(estimate_tokens)
        .sum();
    let tokens = system_tokens + other_tokens;

    ContextUsageEstimate {
        tokens,
        usage_tokens: 0,
        trailing_tokens: tokens,
        last_usage_index: None,
    }
}

/// `estimateProjectedContextTokens`: like [`estimate_context_tokens`], but usage recorded before
/// the latest context edit or compaction on the branch is stale, so then every projected message
/// is estimated instead.
pub fn estimate_projected_context_tokens(
    projection: &SessionProjection<'_>,
    branch_entries: &[JsonValue],
) -> ContextUsageEstimate {
    estimate_projected_entries_tokens(&projection.entries, branch_entries)
}

/// `shouldCompact`: whether the context leaves less than `reserve_tokens` of the window.
pub fn should_compact(
    context_tokens: u64,
    context_window: u64,
    settings: &CompactionSettings,
) -> bool {
    settings.enabled
        && i128::from(context_tokens)
            > i128::from(context_window) - i128::from(settings.reserve_tokens)
}

fn is_cut_point_message(message: &JsonValue) -> bool {
    matches!(
        role(message),
        Some(
            "user"
                | "assistant"
                | "bashExecution"
                | "custom"
                | "branchSummary"
                | "compactionSummary"
        )
    )
}

fn is_turn_start_message(message: &JsonValue) -> bool {
    matches!(
        role(message),
        Some("user" | "bashExecution" | "custom" | "branchSummary" | "compactionSummary")
    )
}

fn is_turn_start_entry(entry: &JsonValue) -> bool {
    entry_type(entry) != Some("compaction")
        && session_file::entry_messages(entry)
            .iter()
            .any(is_turn_start_message)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CutPoint {
    /// Index of the first entry to keep.
    pub first_kept_entry_index: usize,
    /// The entry that starts the turn being split, when the cut is mid-turn.
    pub turn_start_index: Option<usize>,
    pub is_split_turn: bool,
}

/// `findTurnStartIndex`: the nearest entry at or before `entry_index` (not before `start_index`)
/// that starts a turn.
pub fn find_turn_start_index(
    entries: &[JsonValue],
    entry_index: usize,
    start_index: usize,
) -> Option<usize> {
    (start_index..=entry_index)
        .rev()
        .find(|&idx| is_turn_start_entry(&entries[idx]))
}

/// Walks back from `end` summing `tokens(idx)`; once `keep` is reached, cuts at the nearest cut
/// point at or after it.
fn budget_cut(
    cut_points: &[usize],
    start: usize,
    end: usize,
    keep: u64,
    tokens: impl Fn(usize) -> u64,
) -> (usize, bool) {
    let mut accumulated = 0;
    for idx in (start..end).rev() {
        let message_tokens = tokens(idx);
        if message_tokens == 0 {
            continue;
        }
        accumulated += message_tokens;
        if accumulated >= keep {
            let cut = cut_points
                .iter()
                .copied()
                .find(|&point| point >= idx)
                .unwrap_or(cut_points[cut_points.len() - 1]);
            return (cut, true);
        }
    }
    (cut_points[0], false)
}

/// `findCutPoint`: the first entry to keep so that roughly `keep_recent_tokens` of recent context
/// survive. Cuts only at user-like or assistant messages, never at tool results.
pub fn find_cut_point(
    entries: &[JsonValue],
    start_index: usize,
    end_index: usize,
    keep_recent_tokens: u64,
) -> CutPoint {
    let cut_points: Vec<usize> = (start_index..end_index)
        .filter(|&idx| {
            entry_type(&entries[idx]) != Some("compaction")
                && session_file::entry_messages(&entries[idx])
                    .iter()
                    .any(is_cut_point_message)
        })
        .collect();
    if cut_points.is_empty() {
        return CutPoint {
            first_kept_entry_index: start_index,
            turn_start_index: None,
            is_split_turn: false,
        };
    }

    let (mut cut, _) = budget_cut(
        &cut_points,
        start_index,
        end_index,
        keep_recent_tokens,
        |idx| {
            session_file::entry_messages(&entries[idx])
                .iter()
                .map(estimate_tokens)
                .sum()
        },
    );
    while cut > start_index {
        let previous = &entries[cut - 1];
        if entry_type(previous) == Some("compaction")
            || !session_file::entry_messages(previous).is_empty()
        {
            break;
        }
        cut -= 1;
    }

    let starts_turn = is_turn_start_entry(&entries[cut]);
    let turn_start_index = if starts_turn {
        None
    } else {
        find_turn_start_index(entries, cut, start_index)
    };
    CutPoint {
        first_kept_entry_index: cut,
        turn_start_index,
        is_split_turn: !starts_turn && turn_start_index.is_some(),
    }
}

fn source_type<'a>(entry: &ProjectedEntry<'a>) -> Option<&'a str> {
    entry_type(entry.source)
}

fn is_projected_turn_start(entry: &ProjectedEntry<'_>) -> bool {
    source_type(entry) != Some("compaction") && entry.messages.iter().any(is_turn_start_message)
}

fn is_visible_projected(entry: &ProjectedEntry<'_>) -> bool {
    source_type(entry) != Some("context_edit")
        && !session_file::entry_messages(entry.source).is_empty()
}

fn is_omitted_projected(entry: &ProjectedEntry<'_>) -> bool {
    is_visible_projected(entry) && entry.messages.is_empty()
}

fn is_recovery_suffix(suffix: &[ProjectedEntry<'_>]) -> bool {
    let omitted_ids: HashSet<String> = suffix
        .iter()
        .filter(|entry| is_omitted_projected(entry))
        .map(|entry| id_key(entry.source.get("id")))
        .collect();
    let external_replacement = suffix.iter().any(|entry| {
        source_type(entry) == Some("context_edit")
            && entry.source.get("replacement") != Some(&JsonValue::Null)
            && !omitted_ids.contains(&id_key(entry.source.get("targetId")))
    });
    let has_omitted_assistant = suffix.iter().any(|entry| {
        source_type(entry) == Some("message")
            && entry.source.get("message").and_then(role) == Some("assistant")
            && is_omitted_projected(entry)
    });
    !external_replacement
        && has_omitted_assistant
        && suffix.iter().all(|entry| {
            source_type(entry) != Some("compaction")
                && (!is_visible_projected(entry) || is_omitted_projected(entry))
        })
}

fn rewind_empty_projected(entries: &[ProjectedEntry<'_>], start: usize, mut cut: usize) -> usize {
    while cut > start {
        let previous = &entries[cut - 1];
        if source_type(previous) == Some("compaction") || !previous.messages.is_empty() {
            break;
        }
        cut -= 1;
    }
    cut
}

/// `findProjectedCutPoint`: [`find_cut_point`] over context-edited entries.
fn find_projected_cut_point(
    entries: &[ProjectedEntry<'_>],
    start: usize,
    end: usize,
    keep: u64,
) -> CutPoint {
    let cut_points: Vec<usize> = (start..end)
        .filter(|&idx| {
            source_type(&entries[idx]) != Some("compaction")
                && entries[idx].messages.iter().any(is_cut_point_message)
        })
        .collect();
    if cut_points.is_empty() {
        return CutPoint {
            first_kept_entry_index: start,
            turn_start_index: None,
            is_split_turn: false,
        };
    }

    let (mut cut, exceeded) = budget_cut(&cut_points, start, end, keep, |idx| {
        entries[idx].messages.iter().map(estimate_tokens).sum()
    });
    let suffix = entries.get(cut + 1..end).unwrap_or_default();
    if exceeded && is_recovery_suffix(suffix) {
        cut += 1;
    }
    cut = rewind_empty_projected(entries, start, cut);

    let starts_turn = is_projected_turn_start(&entries[cut]);
    let turn_start_index = if starts_turn {
        None
    } else {
        (start..=cut)
            .rev()
            .find(|&idx| is_projected_turn_start(&entries[idx]))
    };
    CutPoint {
        first_kept_entry_index: cut,
        turn_start_index,
        is_split_turn: !starts_turn && turn_start_index.is_some(),
    }
}

/// JavaScript `Set`/`Map` key for an id: `undefined` is distinct from every string.
fn id_key(value: Option<&JsonValue>) -> String {
    value.map_or_else(|| "undefined".to_string(), jsrt::json::stringify)
}

/// `CompactionPreparation`: what [`compact`] summarizes and keeps.
#[derive(Clone, Debug, PartialEq)]
pub struct CompactionPreparation {
    pub first_kept_entry_id: String,
    /// Messages summarized and dropped.
    pub messages_to_summarize: Vec<JsonValue>,
    /// The start of a split turn, summarized separately.
    pub turn_prefix_messages: Vec<JsonValue>,
    pub is_split_turn: bool,
    pub tokens_before: u64,
    /// The previous compaction's summary, for an iterative update.
    pub previous_summary: Option<String>,
    pub file_ops: FileOperations,
    pub settings: CompactionSettings,
}

/// Moves messages an entry contributes to a summary: none for compactions, and never system messages.
fn take_summary_messages(entries: &mut [ProjectedEntry<'_>]) -> Vec<JsonValue> {
    let mut out = Vec::new();
    for entry in entries {
        if source_type(entry) == Some("compaction") {
            continue;
        }
        out.extend(
            std::mem::take(&mut entry.messages)
                .into_iter()
                .filter(|msg| role(msg) != Some("system")),
        );
    }
    out
}

/// Adds the read/modified lists a pi-generated (not extension) summary entry recorded in `details`.
pub(crate) fn add_recorded_files(entry: &JsonValue, ops: &mut FileOperations) {
    if jsrt::value::truthy(entry.get("fromHook")) {
        return;
    }
    let Some(details) = entry
        .get("details")
        .filter(|details| jsrt::value::truthy(Some(details)))
    else {
        return;
    };
    let files = |key: &str| {
        details
            .get(key)
            .and_then(JsonValue::as_array)
            .map_or(&[][..], Vec::as_slice)
            .iter()
            .filter_map(JsonValue::as_str)
            .map(str::to_string)
    };
    ops.read.extend(files("readFiles"));
    ops.edited.extend(files("modifiedFiles"));
}

fn split_compaction_messages(
    entries: &mut [ProjectedEntry<'_>],
    boundary_start: usize,
    cut: &CutPoint,
) -> (Vec<JsonValue>, Vec<JsonValue>) {
    let history_end = match cut.turn_start_index {
        Some(turn_start) if cut.is_split_turn => turn_start,
        _ => cut.first_kept_entry_index,
    };
    let messages_to_summarize = entries
        .get_mut(boundary_start..history_end)
        .map_or_else(Vec::new, take_summary_messages);
    let turn_prefix_messages = match cut.turn_start_index {
        Some(turn_start) if cut.is_split_turn => {
            take_summary_messages(&mut entries[turn_start..cut.first_kept_entry_index])
        }
        _ => Vec::new(),
    };
    (messages_to_summarize, turn_prefix_messages)
}

fn collect_compaction_file_ops(
    prev_compaction_source: Option<&JsonValue>,
    messages_to_summarize: &[JsonValue],
    turn_prefix_messages: &[JsonValue],
) -> FileOperations {
    let mut file_ops = FileOperations::default();
    if let Some(source) = prev_compaction_source {
        add_recorded_files(source, &mut file_ops);
    }
    for message in messages_to_summarize.iter().chain(turn_prefix_messages) {
        extract_file_ops_from_message(message, &mut file_ops);
    }
    file_ops
}

/// `prepareCompaction`: picks the cut on the session path and collects what to summarize. `None`
/// when the path ends in a compaction or nothing would be summarized.
pub fn prepare_compaction(
    path_entries: &[JsonValue],
    settings: CompactionSettings,
) -> Option<CompactionPreparation> {
    if path_entries
        .last()
        .is_some_and(|entry| entry_type(entry) == Some("compaction"))
    {
        return None;
    }

    let mut entries = build_projected_entries(path_entries, Leaf::Last);
    let prev_compaction = entries
        .iter()
        .position(|entry| source_type(entry) == Some("compaction") && !entry.messages.is_empty());
    let prev_compaction_source = prev_compaction.map(|idx| entries[idx].source);
    let previous_summary = prev_compaction_source
        .and_then(|src| str_of(src, "summary"))
        .map(str::to_string);
    let boundary_start = prev_compaction.map_or(0, |idx| idx + 1);
    let tokens_before = estimate_projected_entries_tokens(&entries, path_entries).tokens;
    let cut = find_projected_cut_point(
        &entries,
        boundary_start,
        entries.len(),
        settings.keep_recent_tokens,
    );
    let first_kept_entry_id = entries
        .get(cut.first_kept_entry_index)
        .and_then(|entry| str_of(entry.source, "id"))
        .filter(|id| !id.is_empty())?
        .to_string();

    let (messages_to_summarize, turn_prefix_messages) =
        split_compaction_messages(&mut entries, boundary_start, &cut);
    if messages_to_summarize.is_empty() && turn_prefix_messages.is_empty() {
        return None;
    }

    let file_ops = collect_compaction_file_ops(
        prev_compaction_source,
        &messages_to_summarize,
        &turn_prefix_messages,
    );
    Some(CompactionPreparation {
        first_kept_entry_id,
        messages_to_summarize,
        turn_prefix_messages,
        is_split_turn: cut.is_split_turn,
        tokens_before,
        previous_summary,
        file_ops,
        settings,
    })
}

const SUMMARIZATION_PROMPT: &str = concat!(
    "The messages above are a conversation to summarize. Create a structured context ",
    "checkpoint summary that another LLM will use to continue the work.\n\n",
    "Use this EXACT format:\n\n",
    "## Goal\n",
    "[What is the user trying to accomplish? Can be multiple items if the session covers ",
    "different tasks.]\n\n",
    "## Constraints & Preferences\n",
    "- [Any constraints, preferences, or requirements mentioned by user]\n",
    "- [Or \"(none)\" if none were mentioned]\n\n",
    "## Progress\n",
    "### Done\n",
    "- [x] [Completed tasks/changes]\n\n",
    "### In Progress\n",
    "- [ ] [Current work]\n\n",
    "### Blocked\n",
    "- [Issues preventing progress, if any]\n\n",
    "## Key Decisions\n",
    "- **[Decision]**: [Brief rationale]\n\n",
    "## Next Steps\n",
    "1. [Ordered list of what should happen next]\n\n",
    "## Critical Context\n",
    "- [Any data, examples, or references needed to continue]\n",
    "- [Or \"(none)\" if not applicable]\n\n",
    "Keep each section concise. Preserve exact file paths, function names, and error messages.",
);

const UPDATE_SUMMARIZATION_PROMPT: &str = concat!(
    "The messages above are NEW conversation messages to incorporate into the existing summary ",
    "provided in <previous-summary> tags.\n\n",
    "Update the existing structured summary with new information. RULES:\n",
    "- PRESERVE all existing information from the previous summary\n",
    "- ADD new progress, decisions, and context from the new messages\n",
    "- UPDATE the Progress section: move items from \"In Progress\" to \"Done\" when completed\n",
    "- UPDATE \"Next Steps\" based on what was accomplished\n",
    "- PRESERVE exact file paths, function names, and error messages\n",
    "- If something is no longer relevant, you may remove it\n\n",
    "Use this EXACT format:\n\n",
    "## Goal\n",
    "[Preserve existing goals, add new ones if the task expanded]\n\n",
    "## Constraints & Preferences\n",
    "- [Preserve existing, add new ones discovered]\n\n",
    "## Progress\n",
    "### Done\n",
    "- [x] [Include previously done items AND newly completed items]\n\n",
    "### In Progress\n",
    "- [ ] [Current work - update based on progress]\n\n",
    "### Blocked\n",
    "- [Current blockers - remove if resolved]\n\n",
    "## Key Decisions\n",
    "- **[Decision]**: [Brief rationale] (preserve all previous, add new)\n\n",
    "## Next Steps\n",
    "1. [Update based on current state]\n\n",
    "## Critical Context\n",
    "- [Preserve important context, add new if needed]\n\n",
    "Keep each section concise. Preserve exact file paths, function names, and error messages.",
);

const TURN_PREFIX_SUMMARIZATION_PROMPT: &str = concat!(
    "The messages above are earlier context from an ongoing conversation. Later messages are ",
    "stored separately and do not need to be reconstructed.\n\n",
    "Create a concise checkpoint of the user's request and the progress shown above. This ",
    "checkpoint will be placed before the later messages so the conversation can continue with ",
    "the necessary context.\n\n",
    "## Original Request\n",
    "[What did the user ask for?]\n\n",
    "## Progress So Far\n",
    "- [Key decisions and work completed in these messages]\n\n",
    "## Context Needed to Continue\n",
    "- [Information from these messages needed to understand the later work]\n\n",
    "Only summarize information explicitly present above. Do not infer or recreate later ",
    "messages.",
);

/// One summarization call. The caller adds its credentials, headers and abort signal, always sends
/// it with `cacheRetention: "none"` (one-off summaries must not write the cache), and mints a
/// fresh routing session id when `session_id` is `None`.
#[derive(Clone, Debug, PartialEq)]
pub struct SummaryRequest {
    pub context: TranscriptContext,
    pub max_tokens: u64,
    /// The thinking level, for reasoning models when one other than `off` was requested.
    pub reasoning: Option<String>,
    pub session_id: Option<String>,
}

/// The summarization transcript: the summarizer system prompt and one user message holding `prompt`.
pub(crate) fn summary_context(prompt: String, now_ms: i64) -> TranscriptContext {
    normalize_context(&Context {
        system_prompt: Some(SUMMARIZATION_SYSTEM_PROMPT.to_string()),
        messages: vec![Message::User(UserMessage {
            content: UserMessageContent::Blocks(vec![UserContent::Text(TextContent {
                text: prompt,
                text_signature: None,
            })]),
            timestamp: now_ms,
        })],
        tools: None,
    })
}

/// `min(floor(fraction * reserve), model.maxTokens || Infinity)`.
fn summary_max_tokens(fraction: f64, reserve_tokens: u64, model: &Model) -> u64 {
    let budget = (fraction * reserve_tokens as f64).floor() as u64;
    if model.max_tokens > 0 {
        budget.min(model.max_tokens)
    } else {
        budget
    }
}

/// `getSummarizationFailure`: why a response must not become a checkpoint (an error, or a length
/// stop that left the summary incomplete).
pub(crate) fn summarization_failure(response: &AssistantMessage, label: &str) -> Option<String> {
    match response.stop_reason {
        StopReason::Error => Some(format!(
            "{label} failed: {}",
            response
                .error_message
                .as_deref()
                .filter(|msg| !msg.is_empty())
                .unwrap_or("Unknown error")
        )),
        StopReason::Length => Some(format!(
            "{label} failed: generation hit the token cap and the summary is incomplete"
        )),
        _ => None,
    }
}

pub(crate) fn has_tool_call(response: &AssistantMessage) -> bool {
    response
        .content
        .iter()
        .any(|block| matches!(block, AssistantContent::ToolCall(_)))
}

/// `contentText` of a response: its text blocks joined by newlines.
pub(crate) fn response_text(response: &AssistantMessage) -> String {
    response
        .content
        .iter()
        .filter_map(|block| match block {
            AssistantContent::Text(text) => Some(text.text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Settings of one compaction run (`compact`'s model, focus, thinking level and routing session).
#[derive(Clone, Copy, Debug)]
pub struct CompactOptions<'a> {
    pub model: &'a Model,
    /// Extra focus appended to the summary prompt.
    pub custom_instructions: Option<&'a str>,
    pub thinking_level: Option<&'a str>,
    /// Routing session id forwarded to the provider (without enabling prompt caching).
    pub session_id: Option<&'a str>,
    /// `Date.now()` for the request's user message.
    pub now_ms: i64,
}

impl CompactOptions<'_> {
    fn request(&self, prompt: String, max_tokens: u64) -> SummaryRequest {
        let reasoning = self
            .thinking_level
            .filter(|level| self.model.reasoning && !level.is_empty() && *level != "off")
            .map(str::to_string);
        SummaryRequest {
            context: summary_context(prompt, self.now_ms),
            max_tokens,
            reasoning,
            session_id: self.session_id.map(str::to_string),
        }
    }
}

/// `generateSummaryWithUsage`: the history summary request (an update when `previous_summary` is set).
pub fn history_summary_request(
    messages: &[JsonValue],
    reserve_tokens: u64,
    previous_summary: Option<&str>,
    options: &CompactOptions<'_>,
) -> SummaryRequest {
    let previous = previous_summary.filter(|text| !text.is_empty());
    let mut instructions = if previous.is_some() {
        UPDATE_SUMMARIZATION_PROMPT
    } else {
        SUMMARIZATION_PROMPT
    }
    .to_string();
    if let Some(focus) = options.custom_instructions.filter(|text| !text.is_empty()) {
        instructions = format!("{instructions}\n\nAdditional focus: {focus}");
    }

    let conversation = serialize_conversation(&convert_for_summary(messages));
    let mut prompt = format!("<conversation>\n{conversation}\n</conversation>\n\n");
    if let Some(previous) = previous {
        prompt.push_str(&format!("<previous-summary>\n{previous}\n</previous-summary>\n\n"));
    }
    prompt.push_str(&instructions);
    options.request(prompt, summary_max_tokens(0.8, reserve_tokens, options.model))
}

/// `generateTurnPrefixSummary`'s request: a checkpoint of the start of a split turn, with half
/// the budget.
pub fn turn_prefix_request(
    messages: &[JsonValue],
    reserve_tokens: u64,
    options: &CompactOptions<'_>,
) -> SummaryRequest {
    let conversation = serialize_conversation(&convert_for_summary(messages));
    let prompt = format!(
        "# Conversation\n{conversation}\n\n# Instructions\n{TURN_PREFIX_SUMMARIZATION_PROMPT}"
    );
    turn_prefix_request_of(prompt, reserve_tokens, options)
}

/// A turn prefix summary request asking `prompt`: the summary request's shape (system prompt,
/// reasoning, session) with half the reserve as its budget.
pub fn turn_prefix_request_of(
    prompt: String,
    reserve_tokens: u64,
    options: &CompactOptions<'_>,
) -> SummaryRequest {
    options.request(prompt, summary_max_tokens(0.5, reserve_tokens, options.model))
}

/// The history summary a split turn uses when nothing before the turn was summarized.
pub const NO_PRIOR_HISTORY: &str = "No prior history.";

/// The summary of a split turn: the history's summary, then the turn prefix's.
pub fn split_turn_summary(history: &str, prefix: &str) -> String {
    format!("{history}\n\n---\n\n**Turn Context (split turn):**\n\n{prefix}")
}

/// `CompactionResult`; `details` holds the file lists.
#[derive(Clone, Debug, PartialEq)]
pub struct CompactionResult {
    pub summary: String,
    pub first_kept_entry_id: String,
    pub tokens_before: u64,
    pub usage: Usage,
    pub read_files: Vec<String>,
    pub modified_files: Vec<String>,
}

impl CompactionResult {
    /// The compaction entry it makes (Pi's `CompactionEntry` fields, written by Ultron itself:
    /// `fromHook` false), keeping `retained_tail` after the summary and recording the summary's
    /// `usage`.
    pub fn entry(&self, retained_tail: Vec<JsonValue>, usage: JsonValue) -> JsonMap {
        let mut details = JsonMap::new();
        details.insert("readFiles".into(), self.read_files.to_json());
        details.insert("modifiedFiles".into(), self.modified_files.to_json());

        let mut entry = JsonMap::new();
        entry.insert("type".into(), "compaction".into());
        entry.insert("summary".into(), self.summary.clone().into());
        entry.insert("retainedTail".into(), JsonValue::Array(retained_tail));
        entry.insert("tokensBefore".into(), self.tokens_before.into());
        entry.insert("details".into(), JsonValue::Object(details));
        entry.insert("usage".into(), usage);
        entry.insert("fromHook".into(), false.into());
        entry
    }
}

fn combine_usage(first: &Usage, second: &Usage) -> Usage {
    let add_opt = |lhs: Option<u64>, rhs: Option<u64>| {
        (lhs.is_some() || rhs.is_some()).then(|| lhs.unwrap_or(0) + rhs.unwrap_or(0))
    };
    Usage {
        input: first.input + second.input,
        output: first.output + second.output,
        cache_read: first.cache_read + second.cache_read,
        cache_write: first.cache_write + second.cache_write,
        cache_write_1h: add_opt(first.cache_write_1h, second.cache_write_1h),
        reasoning: add_opt(first.reasoning, second.reasoning),
        total_tokens: first.total_tokens + second.total_tokens,
        cost: Cost {
            input: first.cost.input + second.cost.input,
            output: first.cost.output + second.cost.output,
            cache_read: first.cost.cache_read + second.cost.cache_read,
            cache_write: first.cost.cache_write + second.cost.cache_write,
            total: first.cost.total + second.cost.total,
        },
    }
}

/// Why a request gave no summary: the error text is upstream's thrown message, and `too_long` says
/// the model refused the request as longer than its window (Rust-only).
struct SummaryFailure {
    message: String,
    too_long: bool,
}

/// Sends one request and checks the response.
async fn summarize<F, Fut>(
    request: SummaryRequest,
    label: &str,
    call: &mut F,
) -> Result<(String, Usage), SummaryFailure>
where
    F: FnMut(SummaryRequest) -> Fut,
    Fut: std::future::Future<Output = AssistantMessage>, {
    let response = call(request).await;
    if let Some(message) = summarization_failure(&response, label) {
        return Err(SummaryFailure {
            message,
            too_long: ai_types::overflow::is_context_overflow(&response),
        });
    }
    if has_tool_call(&response) {
        return Err(SummaryFailure {
            message: format!("{label} attempted to call a tool"),
            too_long: false,
        });
    }
    Ok((response_text(&response), response.usage))
}

/// Where to cut two or more `messages` in half by estimated size, with a message on each side.
fn halfway(messages: &[JsonValue]) -> usize {
    let total: u64 = messages.iter().map(estimate_tokens).sum();
    let mut seen = 0;
    let half = messages.iter().position(|message| {
        seen += estimate_tokens(message);
        seen * 2 >= total
    });
    half.map_or(1, |index| index + 1).clamp(1, messages.len() - 1)
}

fn split_halves(messages: &[JsonValue]) -> (&[JsonValue], &[JsonValue]) {
    messages.split_at(halfway(messages))
}

/// Summarizes `parts` in order, each updating the summary of what came before it (first
/// `previous`). Rust-only: a part the model refuses as too long is cut in half and each half is
/// tried in its place. The summary goes to the lane's current model, which after a model switch
/// may count a history as more tokens than its window holds, and no estimate made here predicts a
/// provider's count. One message that is too long alone fails with the provider's error.
async fn summarize_parts<F, Fut>(
    parts: Vec<&[JsonValue]>,
    mut previous: Option<String>,
    label: &str,
    reserve_tokens: u64,
    options: &CompactOptions<'_>,
    call: &mut F,
) -> Result<(String, Usage), String>
where
    F: FnMut(SummaryRequest) -> Fut,
    Fut: std::future::Future<Output = AssistantMessage>, {
    let mut pending: Vec<&[JsonValue]> = parts.into_iter().rev().collect();
    let mut usage: Option<Usage> = None;

    while let Some(part) = pending.pop() {
        let request = history_summary_request(part, reserve_tokens, previous.as_deref(), options);
        match summarize(request, label, call).await {
            Ok((text, used)) => {
                usage = Some(usage.map_or(used.clone(), |sum| combine_usage(&sum, &used)));
                previous = Some(text);
            }
            Err(failure) if failure.too_long && part.len() > 1 => {
                let (first, rest) = split_halves(part);
                pending.extend([rest, first]);
            }
            Err(failure) => return Err(failure.message),
        }
    }

    Ok((previous.unwrap_or_default(), usage.unwrap_or_default()))
}

async fn summarize_split_turn<F, Fut>(
    prefix: &[JsonValue],
    previous: Option<String>,
    reserve: u64,
    options: &CompactOptions<'_>,
    call: &mut F,
) -> Result<(String, Usage), String>
where
    F: FnMut(SummaryRequest) -> Fut,
    Fut: std::future::Future<Output = AssistantMessage>, {
    const LABEL: &str = "Turn prefix summarization";
    let request = turn_prefix_request(prefix, reserve, options);
    let outcome = summarize(request, LABEL, call).await;
    let err = match outcome {
        Ok((prefix_text, used)) => {
            let history = previous.unwrap_or_else(|| NO_PRIOR_HISTORY.to_string());
            return Ok((split_turn_summary(&history, &prefix_text), used));
        }
        Err(err) => err,
    };

    if err.too_long && prefix.len() > 1 {
        let (first, rest) = split_halves(prefix);
        return summarize_parts(vec![first, rest], previous, LABEL, reserve, options, call).await;
    }
    Err(err.message)
}

/// `compact`: summarizes a prepared compaction through `call` (history, then the split turn's
/// prefix when cutting mid-turn) and appends the file lists.
pub async fn compact<F, Fut>(
    preparation: &CompactionPreparation,
    options: &CompactOptions<'_>,
    mut call: F,
) -> Result<CompactionResult, String>
where
    F: FnMut(SummaryRequest) -> Fut,
    Fut: std::future::Future<Output = AssistantMessage>, {
    let reserve = preparation.settings.reserve_tokens;
    let split = preparation.is_split_turn && !preparation.turn_prefix_messages.is_empty();
    let mut previous = preparation.previous_summary.clone();
    let mut usage = None;

    if !split || !preparation.messages_to_summarize.is_empty() {
        let history = vec![&preparation.messages_to_summarize[..]];
        let (text, used) =
            summarize_parts(history, previous, "Summarization", reserve, options, &mut call)
                .await?;
        (previous, usage) = (Some(text), Some(used));
    }

    let (mut summary, usage) = if split {
        let (text, used) = summarize_split_turn(
            &preparation.turn_prefix_messages,
            previous,
            reserve,
            options,
            &mut call,
        )
        .await?;
        let total = usage
            .as_ref()
            .map_or(used.clone(), |sum| combine_usage(sum, &used));
        (text, total)
    } else {
        (previous.unwrap_or_default(), usage.unwrap_or_default())
    };

    let (read_files, modified_files) = compute_file_lists(&preparation.file_ops);
    summary.push_str(&format_file_operations(&read_files, &modified_files));
    Ok(CompactionResult {
        summary,
        first_kept_entry_id: preparation.first_kept_entry_id.clone(),
        tokens_before: preparation.tokens_before,
        usage,
        read_files,
        modified_files,
    })
}
