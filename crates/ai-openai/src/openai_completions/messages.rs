use ai_types::json::short_hash;
use ai_types::transcript;
use ai_types::types::{
    AssistantContent, AssistantMessage, Message, Model, OrderedMap, SystemMessage, ThinkingContent,
    Tool, ToolCall, ToolResultMessage, TranscriptContext, UserContent, UserMessage,
    UserMessageContent,
};
use ultron_json::{JsonMap, JsonValue, json_object};

use super::compat::Compat;
use super::reasoning;
use crate::constrained::{self, GrammarConstrainedSampling};

pub(super) fn has_tool_history(messages: &[Message]) -> bool {
    messages.iter().any(|message| match message {
        Message::ToolResult(_) => true,
        Message::Assistant(assistant) => assistant
            .content
            .iter()
            .any(|block| matches!(block, AssistantContent::ToolCall(_))),
        _ => false,
    })
}

fn sanitize_tool_id_segment(segment: &str) -> String {
    segment
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
                ch
            } else {
                '_'
            }
        })
        .collect()
}

fn normalize_tool_call_id(model: &Model, id: &str) -> String {
    if let Some(separator) = id.find('|') {
        let call_id = sanitize_tool_id_segment(&id[..separator]);
        let item_id = sanitize_tool_id_segment(&id[separator + 1..]);
        let combined = if item_id.is_empty() {
            call_id.clone()
        } else {
            format!("{call_id}_{item_id}")
        };
        if jsrt::utf16::len(&combined) <= 40 {
            return combined;
        }
        let hash: String = short_hash(id).chars().take(8).collect();
        let prefix = jsrt::utf16::head(&call_id, 1.max(40 - jsrt::utf16::len(&hash) - 1));
        return format!("{prefix}_{hash}");
    }
    if model.provider == "openai" && jsrt::utf16::len(id) > 40 {
        return jsrt::utf16::head(id, 40).to_string();
    }
    id.to_string()
}

fn image_url(data: &str, mime_type: &str) -> JsonValue {
    let inner = json_object! {
        "url" => format!("data:{mime_type};base64,{data}"),
    };
    json_object! {
        "type" => "image_url",
        "image_url" => inner,
    }
}

fn build_custom_tool_json(tool: &Tool, grammar: &GrammarConstrainedSampling) -> JsonValue {
    let grammar_obj = json_object! {
        "syntax" => grammar.format,
        "definition" => grammar.definition.clone(),
    };
    let format_obj = json_object! {
        "type" => "grammar",
        "grammar" => grammar_obj,
    };

    let custom_obj = json_object! {
        "name" => tool.name.clone(),
        "description" => tool.description.clone(),
        "format" => format_obj,
    };
    json_object! {
        "type" => "custom",
        "custom" => custom_obj,
    }
}

fn convert_single_tool(tool: &Tool, compat: &Compat) -> Result<JsonValue, String> {
    if let Some(grammar) = constrained::resolve_grammar(tool, compat.grammar_tools)? {
        return Ok(build_custom_tool_json(tool, &grammar));
    }

    let strict = constrained::resolve_strict_schema(tool, compat.supports_strict_mode)?;
    let mut function = JsonMap::new();
    function.insert("name".into(), JsonValue::from(tool.name.clone()));
    function.insert(
        "description".into(),
        JsonValue::from(tool.description.clone()),
    );
    function.insert(
        "parameters".into(),
        constrained::json_schema_tool_parameters(tool, strict)?,
    );
    if compat.supports_strict_mode {
        function.insert("strict".into(), JsonValue::from(strict.unwrap_or(false)));
    }

    Ok(json_object! {
        "type" => "function",
        "function" => JsonValue::Object(function),
    })
}

pub(super) fn convert_tools(tools: &[Tool], compat: &Compat) -> Result<Vec<JsonValue>, String> {
    let mut out = Vec::with_capacity(tools.len());
    for tool in tools {
        out.push(convert_single_tool(tool, compat)?);
    }
    Ok(out)
}

fn assistant_bridge_message() -> JsonValue {
    json_object! {
        "role" => "assistant",
        "content" => "I have processed the tool results.",
    }
}

fn instruction_role(model: &Model, compat: &Compat) -> &'static str {
    if model.reasoning && compat.supports_developer_role {
        "developer"
    } else {
        "system"
    }
}

fn should_insert_bridge(compat: &Compat, last_role: Option<&str>, message: &Message) -> bool {
    compat.requires_assistant_after_tool_result
        && last_role == Some("toolResult")
        && matches!(message, Message::User(_))
}

fn push_system_message(
    params: &mut Vec<JsonValue>,
    system: &SystemMessage,
    is_initial: bool,
    anchors_additions: bool,
    role: &str,
    compat: &Compat,
) -> Result<(), String> {
    let added = if !is_initial && anchors_additions {
        system.tools_added.clone().unwrap_or_default()
    } else {
        Vec::new()
    };
    if !added.is_empty() {
        let converted = JsonValue::Array(convert_tools(&added, compat)?);
        params.push(json_object! {
            "role" => "system",
            "tools" => converted,
        });
    }
    let text = if is_initial {
        transcript::system_message_text(system)
    } else {
        transcript::render_system_message_update(system)
    };
    if !text.is_empty() {
        params.push(json_object! {
            "role" => role,
            "content" => text,
        });
    }
    Ok(())
}

fn convert_user_message(user: &UserMessage) -> Option<JsonValue> {
    match &user.content {
        UserMessageContent::Text(text) => Some(json_object! {
            "role" => "user",
            "content" => text.clone(),
        }),
        UserMessageContent::Blocks(blocks) => {
            let content: Vec<JsonValue> = blocks
                .iter()
                .filter(|block| !matches!(block, UserContent::Text(text) if text.text.is_empty()))
                .map(|block| match block {
                    UserContent::Text(text) => json_object! {
                        "type" => "text",
                        "text" => text.text.clone(),
                    },
                    UserContent::Image(image) => image_url(&image.data, &image.mime_type),
                })
                .collect();
            (!content.is_empty()).then(|| {
                json_object! {
                    "role" => "user",
                    "content" => JsonValue::Array(content),
                }
            })
        }
    }
}

struct AssistantParts<'a> {
    text_parts: Vec<&'a str>,
    assistant_text: String,
    thinking: Vec<&'a ThinkingContent>,
    calls: Vec<&'a ToolCall>,
}

fn collect_assistant_parts(assistant: &AssistantMessage) -> AssistantParts<'_> {
    let mut text_parts = Vec::new();
    let mut thinking = Vec::new();
    let mut calls = Vec::new();
    for block in &assistant.content {
        match block {
            AssistantContent::Text(text) if !text.text.trim().is_empty() => {
                text_parts.push(text.text.as_str());
            }
            AssistantContent::Text(_) => {}
            AssistantContent::Thinking(thought) => thinking.push(thought),
            AssistantContent::ToolCall(call) => calls.push(call),
        }
    }
    let assistant_text = text_parts.concat();
    AssistantParts {
        text_parts,
        assistant_text,
        thinking,
        calls,
    }
}

fn resolve_preserved_reasoning(
    thinking: &[&ThinkingContent],
    calls: &[&ToolCall],
) -> Option<Vec<JsonValue>> {
    let signed = thinking
        .iter()
        .find_map(|thought| reasoning::parse_reasoning_details(thought.thinking_signature.as_deref()));
    if signed.is_some() {
        return signed;
    }
    let legacy: Vec<JsonValue> = calls
        .iter()
        .filter_map(|call| reasoning::parse_legacy_encrypted_detail(call.thought_signature.as_deref()))
        .collect();
    (!legacy.is_empty()).then_some(legacy)
}

fn resolve_reasoning_field(model: &Model, thinking: &ThinkingContent) -> Option<String> {
    let mut signature = thinking.thinking_signature.clone();
    if model.provider == "opencode-go" && signature.as_deref() == Some("reasoning") {
        signature = Some("reasoning_content".into());
    }
    signature.filter(|field| reasoning::REASONING_FIELDS.contains(&field.as_str()))
}

fn insert_assistant_reasoning(
    out: &mut JsonMap,
    model: &Model,
    compat: &Compat,
    parts: &AssistantParts<'_>,
    has_preserved: bool,
) {
    let non_empty: Vec<&&ThinkingContent> = parts
        .thinking
        .iter()
        .filter(|thought| !thought.thinking.trim().is_empty())
        .collect();
    if non_empty.is_empty() {
        if !parts.assistant_text.is_empty() {
            out.insert("content".into(), JsonValue::from(parts.assistant_text.clone()));
        }
        return;
    }
    if compat.requires_thinking_as_text {
        let thinking_text = non_empty
            .iter()
            .map(|thought| thought.thinking.as_str())
            .collect::<Vec<_>>()
            .join("\n\n");
        let mut content_parts = vec![json_object! {
            "type" => "text",
            "text" => thinking_text,
        }];
        content_parts.extend(parts.text_parts.iter().map(|text| {
            json_object! {
                "type" => "text",
                "text" => *text,
            }
        }));
        out.insert("content".into(), JsonValue::Array(content_parts));
        return;
    }
    if !parts.assistant_text.is_empty() {
        out.insert("content".into(), JsonValue::from(parts.assistant_text.clone()));
    }
    if !has_preserved && let Some(field) = resolve_reasoning_field(model, non_empty[0]) {
        let joined = non_empty
            .iter()
            .map(|thought| thought.thinking.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        out.insert(field, JsonValue::from(joined));
    }
}

fn convert_assistant_tool_calls(
    calls: &[&ToolCall],
    grammar: &OrderedMap<String, String>,
) -> Result<Vec<JsonValue>, String> {
    let mut tool_calls = Vec::with_capacity(calls.len());
    for call in calls {
        let converted = match grammar.get(&call.name) {
            Some(property) => {
                let custom = json_object! {
                    "name" => call.name.clone(),
                    "input" => constrained::grammar_tool_input(&call.name, &call.arguments, property)?,
                };
                json_object! {
                    "id" => call.id.clone(),
                    "type" => "custom",
                    "custom" => custom,
                }
            }
            None => {
                let function = json_object! {
                    "name" => call.name.clone(),
                    "arguments" => jsrt::json::stringify(&call.arguments),
                };
                json_object! {
                    "id" => call.id.clone(),
                    "type" => "function",
                    "function" => function,
                }
            }
        };
        tool_calls.push(converted);
    }
    Ok(tool_calls)
}

fn assistant_has_content(out: &JsonMap) -> bool {
    match out.get("content") {
        Some(JsonValue::String(text)) => !text.is_empty(),
        Some(JsonValue::Array(items)) => !items.is_empty(),
        _ => false,
    }
}

fn convert_assistant_message(
    assistant: &AssistantMessage,
    model: &Model,
    compat: &Compat,
    grammar: &OrderedMap<String, String>,
) -> Result<Option<JsonValue>, String> {
    let mut out = JsonMap::new();
    out.insert("role".into(), JsonValue::from("assistant"));
    out.insert(
        "content".into(),
        if compat.requires_assistant_after_tool_result {
            JsonValue::from("")
        } else {
            JsonValue::Null
        },
    );
    let parts = collect_assistant_parts(assistant);
    let preserved = resolve_preserved_reasoning(&parts.thinking, &parts.calls);
    insert_assistant_reasoning(&mut out, model, compat, &parts, preserved.is_some());
    if !parts.calls.is_empty() {
        out.insert(
            "tool_calls".into(),
            JsonValue::Array(convert_assistant_tool_calls(&parts.calls, grammar)?),
        );
    }
    if let Some(details) = preserved {
        out.insert("reasoning_details".into(), JsonValue::Array(details));
    }
    if compat.reasoning_on_assistant
        && model.reasoning
        && !out.contains_key("reasoning_content")
    {
        out.insert("reasoning_content".into(), JsonValue::from(""));
    }
    if !assistant_has_content(&out) && !out.contains_key("tool_calls") {
        return Ok(None);
    }
    Ok(Some(JsonValue::Object(out)))
}

fn collect_tool_result_images(
    result: &ToolResultMessage,
    model: &Model,
    images: &mut Vec<JsonValue>,
) {
    if !model.supports_images() {
        return;
    }
    for block in &result.content {
        if let UserContent::Image(image) = block {
            images.push(image_url(&image.data, &image.mime_type));
        }
    }
}

fn convert_single_tool_result(
    result: &ToolResultMessage,
    model: &Model,
    compat: &Compat,
    images: &mut Vec<JsonValue>,
) -> JsonValue {
    let text = result.joined_text();
    let has_images = result.has_images();
    let content = if !text.is_empty() {
        text
    } else if has_images {
        "(see attached image)".into()
    } else {
        "(no tool output)".into()
    };
    let mut out = JsonMap::new();
    out.insert("role".into(), JsonValue::from("tool"));
    out.insert("content".into(), JsonValue::from(content));
    out.insert("tool_call_id".into(), JsonValue::from(result.tool_call_id.clone()));
    if compat.requires_tool_result_name && !result.tool_name.is_empty() {
        out.insert("name".into(), JsonValue::from(result.tool_name.clone()));
    }
    if has_images {
        collect_tool_result_images(result, model, images);
    }
    JsonValue::Object(out)
}

fn push_tool_result_run(
    params: &mut Vec<JsonValue>,
    transformed: &[Message],
    start: usize,
    model: &Model,
    compat: &Compat,
) -> (usize, &'static str) {
    let mut idx = start;
    let mut images = Vec::new();
    while let Some(Message::ToolResult(result)) = transformed.get(idx) {
        params.push(convert_single_tool_result(result, model, compat, &mut images));
        idx += 1;
    }
    if images.is_empty() {
        return (idx, "toolResult");
    }
    if compat.requires_assistant_after_tool_result {
        params.push(assistant_bridge_message());
    }
    let mut content = vec![json_object! {
        "type" => "text",
        "text" => "Attached image(s) from tool result:",
    }];
    content.extend(images);
    params.push(json_object! {
        "role" => "user",
        "content" => JsonValue::Array(content),
    });
    (idx, "user")
}

struct MessageEnv<'a> {
    model: &'a Model,
    compat: &'a Compat,
    grammar: &'a OrderedMap<String, String>,
    anchors_additions: bool,
    instruction_role: &'static str,
}

fn dispatch_non_tool_message(
    params: &mut Vec<JsonValue>,
    message: &Message,
    is_initial: bool,
    env: &MessageEnv<'_>,
) -> Result<Option<&'static str>, String> {
    match message {
        Message::System(system) => {
            push_system_message(
                params,
                system,
                is_initial,
                env.anchors_additions,
                env.instruction_role,
                env.compat,
            )?;
            Ok(Some("system"))
        }
        Message::User(user) => {
            let Some(converted) = convert_user_message(user) else {
                return Ok(None);
            };
            params.push(converted);
            Ok(Some("user"))
        }
        Message::Assistant(assistant) => {
            let Some(converted) =
                convert_assistant_message(assistant, env.model, env.compat, env.grammar)?
            else {
                return Ok(None);
            };
            params.push(converted);
            Ok(Some("assistant"))
        }
        Message::ToolResult(_) => Ok(None),
    }
}

/// `convertMessages`: the transcript as Chat Completions messages.
pub(super) fn convert_messages(
    model: &Model,
    context: &TranscriptContext,
    compat: &Compat,
    grammar: &OrderedMap<String, String>,
    now: i64,
) -> Result<Vec<JsonValue>, String> {
    let context = transcript::resolve_transcript(context, compat.mid_convo_system);
    let mut params: Vec<JsonValue> = Vec::new();
    let normalize = |id: &str, _: &AssistantMessage| normalize_tool_call_id(model, id);
    let transformed =
        transcript::transform_messages(&context.messages, model, Some(&normalize), now);
    let tools = transcript::resolve_transcript_tools(
        &context.messages,
        compat.mid_convo_system && compat.mid_convo_tools,
    );
    let env = MessageEnv {
        model,
        compat,
        grammar,
        anchors_additions: tools.anchors_additions,
        instruction_role: instruction_role(model, compat),
    };
    let mut last_role: Option<&str> = None;
    let mut idx = 0;
    while idx < transformed.len() {
        let message = &transformed[idx];
        if should_insert_bridge(compat, last_role, message) {
            params.push(assistant_bridge_message());
        }
        if matches!(message, Message::ToolResult(_)) {
            let (next_idx, role) =
                push_tool_result_run(&mut params, &transformed, idx, model, compat);
            last_role = Some(role);
            idx = next_idx;
            continue;
        }
        if let Some(role) = dispatch_non_tool_message(&mut params, message, idx == 0, &env)? {
            last_role = Some(role);
        }
        idx += 1;
    }
    Ok(params)
}
