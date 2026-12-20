//! Message conversion and Claude Code tool-name mapping for Anthropic Messages requests.

use ai_types::transcript::render_system_message_update;
use ai_types::types::{
    AssistantContent, AssistantMessage, Message, SystemMessage, ThinkingContent, Tool, ToolCall,
    UserContent, UserMessage, UserMessageContent,
};
use ultron_json::{JsonMap, JsonValue};

const CLAUDE_CODE_TOOLS: &[&str] = &[
    "Read",
    "Write",
    "Edit",
    "Bash",
    "Grep",
    "Glob",
    "AskUserQuestion",
    "EnterPlanMode",
    "ExitPlanMode",
    "KillShell",
    "NotebookEdit",
    "Skill",
    "Task",
    "TaskOutput",
    "TodoWrite",
    "WebFetch",
    "WebSearch",
];
const EFFORTS: &[&str] = &["low", "medium", "high", "xhigh", "max"];

pub(super) fn to_claude_code_name(name: &str) -> String {
    CLAUDE_CODE_TOOLS
        .iter()
        .find(|tool| tool.eq_ignore_ascii_case(name))
        .map_or_else(|| name.to_string(), std::string::ToString::to_string)
}

pub(super) fn from_claude_code_name(name: &str, tools: &[Tool]) -> String {
    let lower = name.to_lowercase();
    tools
        .iter()
        .find(|tool| tool.name.to_lowercase() == lower)
        .map_or_else(|| name.to_string(), |tool| tool.name.clone())
}

fn text_block(text: &str) -> JsonValue {
    let mut map = JsonMap::new();
    map.insert("type".into(), JsonValue::from("text"));
    map.insert("text".into(), JsonValue::from(text));
    JsonValue::Object(map)
}

fn image_block(data: &str, mime_type: &str) -> JsonValue {
    let mut source = JsonMap::new();
    source.insert("type".into(), JsonValue::from("base64"));
    source.insert("media_type".into(), JsonValue::from(mime_type));
    source.insert("data".into(), JsonValue::from(data));

    let mut map = JsonMap::new();
    map.insert("type".into(), JsonValue::from("image"));
    map.insert("source".into(), JsonValue::Object(source));
    JsonValue::Object(map)
}

fn role_message(role: &str, content: JsonValue) -> JsonValue {
    let mut map = JsonMap::new();
    map.insert("role".into(), JsonValue::from(role));
    map.insert("content".into(), content);
    JsonValue::Object(map)
}

/// Tool-result content: one string when there are no images, else blocks (with a placeholder
/// when text is absent).
fn convert_content_blocks(content: &[UserContent]) -> JsonValue {
    if !content
        .iter()
        .any(|item| matches!(item, UserContent::Image(_)))
    {
        let text: Vec<&str> = content
            .iter()
            .map(|item| match item {
                UserContent::Text(block) => block.text.as_str(),
                UserContent::Image(_) => "",
            })
            .collect();
        return JsonValue::String(text.join("\n"));
    }

    let mut blocks: Vec<JsonValue> = content
        .iter()
        .map(|item| match item {
            UserContent::Text(block) => text_block(&block.text),
            UserContent::Image(image) => image_block(&image.data, &image.mime_type),
        })
        .collect();
    if !content
        .iter()
        .any(|item| matches!(item, UserContent::Text(_)))
    {
        blocks.insert(0, text_block("(see attached image)"));
    }
    JsonValue::Array(blocks)
}

fn tool_reference(name: &str, oauth: bool) -> JsonValue {
    let mapped = if oauth {
        to_claude_code_name(name)
    } else {
        name.to_string()
    };
    let mut map = JsonMap::new();
    map.insert("type".into(), JsonValue::from("tool_reference"));
    map.insert("name".into(), JsonValue::String(mapped));
    JsonValue::Object(map)
}

fn tool_change_block(kind: &str, name: &str, oauth: bool) -> JsonValue {
    let mut map = JsonMap::new();
    map.insert("type".into(), JsonValue::from(kind));
    map.insert("tool".into(), tool_reference(name, oauth));
    JsonValue::Object(map)
}

fn convert_system_message(
    system: &SystemMessage,
    oauth: bool,
    native_tool_changes: bool,
) -> Option<JsonValue> {
    let text = render_system_message_update(system);
    let mut blocks = Vec::new();
    if !text.is_empty() {
        blocks.push(text_block(&text));
    }
    if native_tool_changes {
        for tool in system.tools_removed.iter().flatten() {
            blocks.push(tool_change_block("tool_removal", &tool.name, oauth));
        }
        for tool in system.tools_added.iter().flatten() {
            blocks.push(tool_change_block("tool_addition", &tool.name, oauth));
        }
    }
    (!blocks.is_empty()).then(|| role_message("system", JsonValue::Array(blocks)))
}

fn convert_user_message(user: &UserMessage) -> Option<JsonValue> {
    match &user.content {
        UserMessageContent::Text(text) => (!text.trim().is_empty())
            .then(|| role_message("user", JsonValue::String(text.clone()))),
        UserMessageContent::Blocks(blocks) => {
            let converted: Vec<JsonValue> = blocks
                .iter()
                .filter(|block| !matches!(block, UserContent::Text(item) if item.text.trim().is_empty()))
                .map(|block| match block {
                    UserContent::Text(item) => text_block(&item.text),
                    UserContent::Image(image) => image_block(&image.data, &image.mime_type),
                })
                .collect();
            (!converted.is_empty()).then(|| role_message("user", JsonValue::Array(converted)))
        }
    }
}

fn thinking_entry(thinking: &str, signature: &str) -> JsonValue {
    let mut map = JsonMap::new();
    map.insert("type".into(), JsonValue::from("thinking"));
    map.insert("thinking".into(), JsonValue::from(thinking));
    map.insert("signature".into(), JsonValue::from(signature));
    JsonValue::Object(map)
}

fn convert_thinking_block(
    thinking: &ThinkingContent,
    allow_empty_signature: bool,
) -> Option<JsonValue> {
    if thinking.redacted == Some(true) {
        let mut map = JsonMap::new();
        map.insert("type".into(), JsonValue::from("redacted_thinking"));
        map.insert(
            "data".into(),
            JsonValue::String(thinking.thinking_signature.clone().unwrap_or_default()),
        );
        return Some(JsonValue::Object(map));
    }

    let signature = thinking
        .thinking_signature
        .as_deref()
        .filter(|sig| !sig.trim().is_empty());
    if thinking.thinking.trim().is_empty() && signature.is_none() {
        return None;
    }

    Some(match signature {
        Some(sig) => thinking_entry(&thinking.thinking, sig),
        None if allow_empty_signature => thinking_entry(&thinking.thinking, ""),
        None => text_block(&thinking.thinking),
    })
}

fn convert_tool_use_block(call: &ToolCall, oauth: bool) -> JsonValue {
    let name = if oauth {
        to_claude_code_name(&call.name)
    } else {
        call.name.clone()
    };
    let input = if call.arguments.is_null() {
        JsonValue::Object(JsonMap::new())
    } else {
        call.arguments.clone()
    };
    let mut map = JsonMap::new();
    map.insert("type".into(), JsonValue::from("tool_use"));
    map.insert("id".into(), JsonValue::String(call.id.clone()));
    map.insert("name".into(), JsonValue::String(name));
    map.insert("input".into(), input);
    JsonValue::Object(map)
}

fn convert_assistant_block(
    block: &AssistantContent,
    oauth: bool,
    allow_empty_signature: bool,
) -> Option<JsonValue> {
    match block {
        AssistantContent::Text(text) => {
            (!text.text.trim().is_empty()).then(|| text_block(&text.text))
        }
        AssistantContent::Thinking(thinking) => {
            convert_thinking_block(thinking, allow_empty_signature)
        }
        AssistantContent::ToolCall(call) => Some(convert_tool_use_block(call, oauth)),
    }
}

fn convert_assistant_blocks(
    assistant: &AssistantMessage,
    oauth: bool,
    allow_empty_signature: bool,
) -> Vec<JsonValue> {
    assistant
        .content
        .iter()
        .filter_map(|block| convert_assistant_block(block, oauth, allow_empty_signature))
        .collect()
}

fn record_managed_effort(
    assistant: &AssistantMessage,
    managed_provider: Option<&str>,
    index: usize,
    levels: &mut Vec<(usize, String)>,
) {
    if let (Some(provider), Some(level)) = (
        managed_provider,
        assistant.provider_thinking_level.as_deref(),
    ) && assistant.api == "anthropic-messages"
        && assistant.provider == provider
        && EFFORTS.contains(&level)
    {
        levels.push((index, level.to_string()));
    }
}

fn collect_tool_results(messages: &[Message], start: usize) -> (JsonValue, usize) {
    let mut cursor = start;
    let mut results = Vec::new();
    while let Some(Message::ToolResult(result)) = messages.get(cursor) {
        let mut entry = JsonMap::new();
        entry.insert("type".into(), JsonValue::from("tool_result"));
        entry.insert("tool_use_id".into(), JsonValue::String(result.tool_call_id.clone()));
        entry.insert("content".into(), convert_content_blocks(&result.content));
        entry.insert("is_error".into(), JsonValue::Bool(result.is_error));
        results.push(JsonValue::Object(entry));
        cursor += 1;
    }
    (role_message("user", JsonValue::Array(results)), cursor)
}

fn apply_block_cache_control(last: &mut JsonValue, cache_control: &JsonValue) {
    match last.get_mut("content") {
        Some(JsonValue::Array(blocks)) => {
            let Some(block) = blocks.last_mut() else {
                return;
            };
            let kind = block.get("type").and_then(JsonValue::as_str).unwrap_or_default();
            if matches!(
                kind,
                "text" | "image" | "tool_result" | "tool_addition" | "tool_removal"
            ) && let Some(object) = block.as_object_mut()
            {
                object.insert("cache_control".into(), cache_control.clone());
            }
        }
        Some(content @ JsonValue::String(_)) => {
            let text = content.as_str().unwrap_or_default().to_string();
            let mut block = JsonMap::new();
            block.insert("type".into(), JsonValue::from("text"));
            block.insert("text".into(), JsonValue::String(text));
            block.insert("cache_control".into(), cache_control.clone());
            *content = JsonValue::Array(vec![JsonValue::Object(block)]);
        }
        _ => {}
    }
}

fn apply_last_message_cache_control(params: &mut [JsonValue], cache_control: Option<&JsonValue>) {
    let (Some(cache_control), Some(last)) = (cache_control, params.last_mut()) else {
        return;
    };
    let role = last
        .get("role")
        .and_then(JsonValue::as_str)
        .unwrap_or_default();
    if role == "user" || role == "system" {
        apply_block_cache_control(last, cache_control);
    }
}

struct MessageConfig<'a> {
    oauth: bool,
    allow_empty_signature: bool,
    managed_provider: Option<&'a str>,
    native_tool_changes: bool,
}

fn push_assistant_message(
    assistant: &AssistantMessage,
    config: &MessageConfig<'_>,
    params: &mut Vec<JsonValue>,
    levels: &mut Vec<(usize, String)>,
) {
    let blocks = convert_assistant_blocks(assistant, config.oauth, config.allow_empty_signature);
    if blocks.is_empty() {
        return;
    }
    let index = params.len();
    params.push(role_message("assistant", JsonValue::Array(blocks)));
    record_managed_effort(assistant, config.managed_provider, index, levels);
}

/// Converted messages and the effort recorded on each managed assistant message, by output
/// index.
pub(super) fn convert_messages(
    messages: &[Message],
    oauth: bool,
    cache_control: Option<&JsonValue>,
    allow_empty_signature: bool,
    managed_provider: Option<&str>,
    native_tool_changes: bool,
) -> (Vec<JsonValue>, Vec<(usize, String)>) {
    let config = MessageConfig {
        oauth,
        allow_empty_signature,
        managed_provider,
        native_tool_changes,
    };
    let mut params: Vec<JsonValue> = Vec::new();
    let mut levels = Vec::new();
    let mut pending_system: Vec<JsonValue> = Vec::new();
    let mut cursor = 0;

    while cursor < messages.len() {
        match &messages[cursor] {
            Message::System(system) => {
                let converted =
                    convert_system_message(system, config.oauth, config.native_tool_changes);
                pending_system.extend(converted);
            }
            Message::User(user) => {
                params.extend(convert_user_message(user));
            }
            Message::Assistant(assistant) => {
                params.append(&mut pending_system);
                push_assistant_message(assistant, &config, &mut params, &mut levels);
            }
            Message::ToolResult(_) => {
                let (message, next_cursor) = collect_tool_results(messages, cursor);
                params.push(message);
                cursor = next_cursor;
                continue;
            }
        }
        cursor += 1;
    }

    params.append(&mut pending_system);
    apply_last_message_cache_control(&mut params, cache_control);
    (params, levels)
}
