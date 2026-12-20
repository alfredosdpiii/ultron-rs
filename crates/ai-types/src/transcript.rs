//! Transcript helpers (`utils/transcript.ts`, `utils/text.ts`), cross-provider message
//! transformation (`api/transform-messages.ts`) and the context token estimate
//! (`utils/estimate.ts`).

use crate::types::{
    AssistantContent, AssistantMessage, Context, Message, Model, OrderedMap, StopReason,
    SystemContent, SystemMessage, TextContent, ThinkingContent, Tool, ToolCall, ToolResultMessage,
    TranscriptContext, TypedText, Usage, UserContent, UserMessageContent,
};
use std::collections::{HashMap, HashSet};
use ultron_json::{impl_json_struct, to_json_string};

pub fn system_content_text(content: &SystemContent) -> String {
    match content {
        SystemContent::Text(text) => text.clone(),
        SystemContent::Blocks(blocks) => blocks
            .iter()
            .map(|TypedText::Text(block)| block.text.as_str())
            .collect::<Vec<_>>()
            .join("\n"),
    }
}

/// The leading prompt: content followed by its sections.
pub fn system_message_text(message: &SystemMessage) -> String {
    let mut parts = vec![system_content_text(&message.content)];
    for text in message
        .sections
        .iter()
        .flatten()
        .filter_map(|(_, value)| value.clone())
    {
        parts.push(text);
    }

    parts
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// A later system message rendered in place, section changes framed by name.
pub fn render_system_message_update(message: &SystemMessage) -> String {
    let mut parts = Vec::new();
    let text = system_content_text(&message.content);
    if !text.is_empty() {
        parts.push(text);
    }

    for (name, value) in message.sections.iter().flatten() {
        parts.push(match value {
            None => format!("Removed system prompt section \"{name}\"."),
            Some(body) => format!("Updated system prompt section \"{name}\":\n\n{body}"),
        });
    }

    parts.join("\n\n")
}

fn systems(messages: &[Message]) -> impl Iterator<Item = &SystemMessage> {
    messages.iter().filter_map(|msg| match msg {
        Message::System(system) => Some(system),
        _ => None,
    })
}

pub fn create_initial_system_message(
    system_prompt: Option<&str>,
    tools: Option<&[Tool]>,
) -> Option<SystemMessage> {
    let has_prompt = system_prompt.is_some_and(|prompt| !prompt.is_empty());
    let has_tools = tools.is_some_and(|list| !list.is_empty());
    if !has_prompt && !has_tools {
        return None;
    }

    Some(SystemMessage {
        content: SystemContent::Text(system_prompt.unwrap_or_default().to_string()),
        sections: None,
        tools_added: if has_tools {
            tools.map(<[Tool]>::to_vec)
        } else {
            None
        },
        tools_removed: None,
        timestamp: 0,
    })
}

pub fn normalize_context(context: &Context) -> TranscriptContext {
    let initial =
        create_initial_system_message(context.system_prompt.as_deref(), context.tools.as_deref());
    let mut messages: Vec<Message> = initial.into_iter().map(Message::System).collect();
    messages.extend(context.messages.iter().cloned());
    TranscriptContext { messages }
}

pub fn initial_system_message(messages: &[Message]) -> Option<&SystemMessage> {
    match messages.first() {
        Some(Message::System(system)) => Some(system),
        _ => None,
    }
}

pub fn current_tools(messages: &[Message]) -> Vec<Tool> {
    let mut tools: OrderedMap<String, Tool> = OrderedMap::new();
    for message in systems(messages) {
        for tool in message.tools_removed.iter().flatten() {
            tools.shift_remove(&tool.name);
        }
        for tool in message.tools_added.iter().flatten() {
            tools.insert(tool.name.clone(), tool.clone());
        }
    }
    tools.into_values().collect()
}

fn apply_section_updates(
    sections: &mut OrderedMap<String, String>,
    updates: Option<&OrderedMap<String, Option<String>>>,
) {
    for (name, value) in updates.into_iter().flatten() {
        match value {
            None => {
                sections.shift_remove(name);
            }
            Some(body) => {
                sections.insert(name.clone(), body.clone());
            }
        }
    }
}

pub fn current_system_message(messages: &[Message]) -> Option<SystemMessage> {
    let mut content = Vec::new();
    let mut sections: OrderedMap<String, String> = OrderedMap::new();
    let mut timestamp = None;

    for message in systems(messages) {
        timestamp.get_or_insert(message.timestamp);
        let text = system_content_text(&message.content);
        if !text.is_empty() {
            content.push(text);
        }
        apply_section_updates(&mut sections, message.sections.as_ref());
    }

    let tools = current_tools(messages);
    if timestamp.is_none() && tools.is_empty() {
        return None;
    }

    let section_map = (!sections.is_empty())
        .then(|| sections.into_iter().map(|(key, value)| (key, Some(value))).collect());
    Some(SystemMessage {
        content: SystemContent::Text(content.join("\n\n")),
        sections: section_map,
        tools_added: (!tools.is_empty()).then_some(tools),
        tools_removed: None,
        timestamp: timestamp.unwrap_or(0),
    })
}

pub fn collapse_system_messages(context: &TranscriptContext) -> TranscriptContext {
    let head = current_system_message(&context.messages);
    let mut messages: Vec<Message> = head.into_iter().map(Message::System).collect();
    messages.extend(
        context
            .messages
            .iter()
            .filter(|msg| !matches!(msg, Message::System(_)))
            .cloned(),
    );
    TranscriptContext { messages }
}

pub fn resolve_transcript(
    context: &TranscriptContext,
    supports_mid_convo_system_messages: bool,
) -> TranscriptContext {
    if supports_mid_convo_system_messages {
        context.clone()
    } else {
        collapse_system_messages(context)
    }
}

fn declaration(tool: &Tool) -> String {
    to_json_string(tool)
}

pub fn declared_tools(messages: &[Message]) -> Vec<Tool> {
    let mut definitions: OrderedMap<String, Tool> = OrderedMap::new();
    for message in systems(messages) {
        for tool in message.tools_added.iter().flatten() {
            definitions.insert(tool.name.clone(), tool.clone());
        }
    }
    definitions.into_values().collect()
}

pub fn has_tool_redefinitions(messages: &[Message]) -> bool {
    let mut declared: OrderedMap<&str, String> = OrderedMap::new();
    for message in systems(messages) {
        for tool in message.tools_added.iter().flatten() {
            let current = declaration(tool);
            if declared
                .get(&tool.name.as_str())
                .is_some_and(|previous| *previous != current)
            {
                return true;
            }
            declared.insert(&tool.name, current);
        }
    }
    false
}

pub fn has_non_additive_tool_changes(messages: &[Message]) -> bool {
    let mut declared = HashSet::new();
    for message in systems(messages) {
        if message
            .tools_removed
            .as_ref()
            .is_some_and(|removed| !removed.is_empty())
        {
            return true;
        }
        for tool in message.tools_added.iter().flatten() {
            if !declared.insert(tool.name.as_str()) {
                return true;
            }
        }
    }
    false
}

pub struct TranscriptTools {
    pub request_tools: Vec<Tool>,
    pub anchors_additions: bool,
}

pub fn resolve_transcript_tools(
    messages: &[Message],
    supports_tool_additions: bool,
) -> TranscriptTools {
    let additive_only = !has_non_additive_tool_changes(messages);
    let anchors_additions = supports_tool_additions && additive_only;
    let request_tools = if anchors_additions {
        initial_system_message(messages)
            .and_then(|msg| msg.tools_added.clone())
            .unwrap_or_default()
    } else {
        current_tools(messages)
    };
    TranscriptTools {
        request_tools,
        anchors_additions,
    }
}

const NON_VISION_USER_IMAGE_PLACEHOLDER: &str = "(image omitted: model does not support images)";
const NON_VISION_TOOL_IMAGE_PLACEHOLDER: &str =
    "(tool image omitted: model does not support images)";

fn placeholder_block(placeholder: &str) -> UserContent {
    UserContent::Text(TextContent {
        text: placeholder.into(),
        text_signature: None,
    })
}

fn replace_images(content: &[UserContent], placeholder: &str) -> Vec<UserContent> {
    let mut result = Vec::new();
    let mut previous_was_placeholder = false;

    for block in content {
        if let UserContent::Text(text) = block {
            previous_was_placeholder = text.text == placeholder;
            result.push(block.clone());
            continue;
        }
        if !previous_was_placeholder {
            result.push(placeholder_block(placeholder));
        }
        previous_was_placeholder = true;
    }

    result
}

/// Callback normalizing a foreign tool call id for the target model.
pub type NormalizeToolCallId<'a> = &'a dyn Fn(&str, &AssistantMessage) -> String;

fn transform_thinking_block(
    block: &AssistantContent,
    thinking: &ThinkingContent,
    same_model: bool,
) -> Option<AssistantContent> {
    if thinking.redacted == Some(true) {
        return same_model.then(|| block.clone());
    }
    if same_model
        && thinking
            .thinking_signature
            .as_ref()
            .is_some_and(|sig| !sig.is_empty())
    {
        return Some(block.clone());
    }
    if thinking.thinking.trim().is_empty() {
        return None;
    }
    if same_model {
        return Some(block.clone());
    }
    Some(AssistantContent::Text(TextContent {
        text: thinking.thinking.clone(),
        text_signature: None,
    }))
}

fn transform_tool_call_block(
    call: &ToolCall,
    assistant: &AssistantMessage,
    same_model: bool,
    normalize: Option<NormalizeToolCallId<'_>>,
    id_map: &mut HashMap<String, String>,
) -> AssistantContent {
    let mut call = call.clone();
    if !same_model {
        call.thought_signature = None;
        if let Some(normalize) = normalize {
            let normalized = normalize(&call.id, assistant);
            if normalized != call.id {
                id_map.insert(call.id.clone(), normalized.clone());
                call.id = normalized;
            }
        }
    }
    AssistantContent::ToolCall(call)
}

fn transform_assistant_block(
    block: &AssistantContent,
    assistant: &AssistantMessage,
    same_model: bool,
    normalize: Option<NormalizeToolCallId<'_>>,
    id_map: &mut HashMap<String, String>,
) -> Option<AssistantContent> {
    match block {
        AssistantContent::Thinking(thinking) => {
            transform_thinking_block(block, thinking, same_model)
        }
        AssistantContent::Text(text) if same_model => Some(AssistantContent::Text(text.clone())),
        AssistantContent::Text(text) => Some(AssistantContent::Text(TextContent {
            text: text.text.clone(),
            text_signature: None,
        })),
        AssistantContent::ToolCall(call) => Some(transform_tool_call_block(
            call, assistant, same_model, normalize, id_map,
        )),
    }
}

fn transform_assistant_message(
    assistant: &AssistantMessage,
    model: &Model,
    normalize: Option<NormalizeToolCallId<'_>>,
    id_map: &mut HashMap<String, String>,
) -> AssistantMessage {
    let same_model = assistant.provider == model.provider
        && assistant.api == model.api
        && assistant.model == model.id;
    let content: Vec<AssistantContent> = assistant
        .content
        .iter()
        .filter_map(|block| {
            transform_assistant_block(block, assistant, same_model, normalize, id_map)
        })
        .collect();

    let mut updated = assistant.clone();
    updated.content = content;
    updated
}

fn transform_message(
    message: &Message,
    model: &Model,
    supports_images: bool,
    normalize: Option<NormalizeToolCallId<'_>>,
    id_map: &mut HashMap<String, String>,
) -> Message {
    match message {
        Message::User(user) if !supports_images => match &user.content {
            UserMessageContent::Blocks(blocks) => {
                let mut updated = user.clone();
                updated.content = UserMessageContent::Blocks(replace_images(
                    blocks,
                    NON_VISION_USER_IMAGE_PLACEHOLDER,
                ));
                Message::User(updated)
            }
            UserMessageContent::Text(_) => message.clone(),
        },
        Message::ToolResult(result) => {
            let mut updated = result.clone();
            if !supports_images {
                updated.content =
                    replace_images(&result.content, NON_VISION_TOOL_IMAGE_PLACEHOLDER);
            }
            if let Some(mapped_id) = id_map.get(&result.tool_call_id) {
                updated.tool_call_id = mapped_id.clone();
            }
            Message::ToolResult(updated)
        }
        Message::Assistant(assistant) => Message::Assistant(transform_assistant_message(
            assistant, model, normalize, id_map,
        )),
        other => other.clone(),
    }
}

fn missing_tool_result(call: ToolCall, now: i64) -> Message {
    Message::ToolResult(ToolResultMessage {
        tool_call_id: call.id,
        tool_name: call.name,
        content: vec![UserContent::Text(TextContent {
            text: "No result provided".into(),
            text_signature: None,
        })],
        details: None,
        usage: None,
        is_error: true,
        timestamp: now,
    })
}

fn close_pending_tool_calls(
    result: &mut Vec<Message>,
    pending: &mut Vec<ToolCall>,
    answered: &mut HashSet<String>,
    held: &mut Vec<Message>,
    now: i64,
) {
    for call in pending.drain(..) {
        if !answered.contains(&call.id) {
            result.push(missing_tool_result(call, now));
        }
    }
    answered.clear();
    result.append(held);
}

fn extract_tool_calls(assistant: &AssistantMessage) -> Vec<ToolCall> {
    assistant
        .content
        .iter()
        .filter_map(|block| match block {
            AssistantContent::ToolCall(call) => Some(call.clone()),
            _ => None,
        })
        .collect()
}

fn push_assistant_turn(
    assistant: &AssistantMessage,
    message: Message,
    result: &mut Vec<Message>,
    pending: &mut Vec<ToolCall>,
    answered: &mut HashSet<String>,
) {
    if matches!(assistant.stop_reason, StopReason::Error | StopReason::Aborted) {
        return;
    }
    let calls = extract_tool_calls(assistant);
    if !calls.is_empty() {
        *pending = calls;
        answered.clear();
    }
    result.push(message);
}

fn finalize_tool_results(transformed: Vec<Message>, now: i64) -> Vec<Message> {
    let mut result = Vec::with_capacity(transformed.len());
    let mut pending: Vec<ToolCall> = Vec::new();
    let mut answered: HashSet<String> = HashSet::new();
    let mut held: Vec<Message> = Vec::new();

    for message in transformed {
        match &message {
            Message::Assistant(assistant) => {
                close_pending_tool_calls(&mut result, &mut pending, &mut answered, &mut held, now);
                let assistant_ref = assistant.clone();
                push_assistant_turn(&assistant_ref, message, &mut result, &mut pending, &mut answered);
            }
            Message::ToolResult(tool_result) => {
                answered.insert(tool_result.tool_call_id.clone());
                result.push(message);
            }
            Message::System(_) if !pending.is_empty() => held.push(message),
            Message::System(_) => result.push(message),
            Message::User(_) => {
                close_pending_tool_calls(&mut result, &mut pending, &mut answered, &mut held, now);
                result.push(message);
            }
        }
    }

    close_pending_tool_calls(&mut result, &mut pending, &mut answered, &mut held, now);
    result
}

/// Prepare a transcript for `model`: downgrade images for text-only models, convert foreign
/// thinking to text, drop errored turns, normalize tool call ids, and insert "No result provided"
/// results for orphaned tool calls.
pub fn transform_messages(
    messages: &[Message],
    model: &Model,
    normalize: Option<NormalizeToolCallId<'_>>,
    now: i64,
) -> Vec<Message> {
    let mut id_map: HashMap<String, String> = HashMap::new();
    let supports_images = model.supports_images();
    let transformed: Vec<Message> = messages
        .iter()
        .map(|message| transform_message(message, model, supports_images, normalize, &mut id_map))
        .collect();
    finalize_tool_results(transformed, now)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ContextUsageEstimate {
    pub tokens: u64,
    pub usage_tokens: u64,
    pub trailing_tokens: u64,
    pub last_usage_index: Option<usize>,
}

impl_json_struct!(ContextUsageEstimate {
    required tokens: "tokens",
    required usage_tokens: "usageTokens",
    required trailing_tokens: "trailingTokens",
    optional last_usage_index: "lastUsageIndex",
});

const CHARS_PER_TOKEN: usize = 4;
const ESTIMATED_IMAGE_CHARS: usize = 4800;

fn ceil_tokens(chars: usize) -> u64 {
    chars.div_ceil(CHARS_PER_TOKEN) as u64
}

fn user_content_chars(content: &[UserContent]) -> usize {
    content
        .iter()
        .map(|block| match block {
            UserContent::Text(text) => jsrt::utf16::len(&text.text),
            UserContent::Image(_) => ESTIMATED_IMAGE_CHARS,
        })
        .sum()
}

pub fn estimate_message_tokens(message: &Message) -> u64 {
    match message {
        Message::System(system) => {
            let tool_tokens = |json: Option<String>| {
                json.map_or(0, |encoded| ceil_tokens(jsrt::utf16::len(&encoded)))
            };
            let added = system
                .tools_added
                .as_ref()
                .filter(|tools| !tools.is_empty())
                .map(to_json_string);
            let removed = system
                .tools_removed
                .as_ref()
                .filter(|tools| !tools.is_empty())
                .map(to_json_string);

            ceil_tokens(jsrt::utf16::len(&system_message_text(system)))
                + tool_tokens(added)
                + tool_tokens(removed)
        }
        Message::User(user) => match &user.content {
            UserMessageContent::Text(text) => ceil_tokens(jsrt::utf16::len(text)),
            UserMessageContent::Blocks(blocks) => ceil_tokens(user_content_chars(blocks)),
        },
        Message::ToolResult(result) => ceil_tokens(user_content_chars(&result.content)),
        Message::Assistant(assistant) => {
            let chars: usize = assistant
                .content
                .iter()
                .map(|block| match block {
                    AssistantContent::Text(text) => jsrt::utf16::len(&text.text),
                    AssistantContent::Thinking(thinking) => jsrt::utf16::len(&thinking.thinking),
                    AssistantContent::ToolCall(call) => {
                        jsrt::utf16::len(&call.name)
                            + jsrt::utf16::len(&jsrt::json::stringify(&call.arguments))
                    }
                })
                .sum();
            ceil_tokens(chars)
        }
    }
}

fn context_tokens(usage: &Usage) -> u64 {
    if usage.total_tokens > 0 {
        usage.total_tokens
    } else {
        usage.input + usage.output + usage.cache_read + usage.cache_write
    }
}

pub fn estimate_context_tokens(messages: &[Message]) -> ContextUsageEstimate {
    let mut latest_prefix = i64::MIN;
    let mut usage_info = None;

    for (index, message) in messages.iter().enumerate() {
        if let Message::Assistant(assistant) = message
            && assistant.timestamp >= latest_prefix
            && !matches!(assistant.stop_reason, StopReason::Aborted | StopReason::Error)
            && context_tokens(&assistant.usage) > 0
        {
            usage_info = Some((context_tokens(&assistant.usage), index));
        }
        latest_prefix = latest_prefix.max(message.timestamp());
    }

    if let Some((usage_tokens, index)) = usage_info {
        let trailing: u64 = messages[index + 1..]
            .iter()
            .map(estimate_message_tokens)
            .sum();
        return ContextUsageEstimate {
            tokens: usage_tokens + trailing,
            usage_tokens,
            trailing_tokens: trailing,
            last_usage_index: Some(index),
        };
    }

    let tokens = messages.iter().map(estimate_message_tokens).sum();
    ContextUsageEstimate {
        tokens,
        usage_tokens: 0,
        trailing_tokens: tokens,
        last_usage_index: None,
    }
}
