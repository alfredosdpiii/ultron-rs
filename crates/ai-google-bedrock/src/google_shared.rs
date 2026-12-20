//! `api/google-shared.ts`: message, tool, tool-choice, thinking and stop-reason conversion
//! shared by the Google Generative AI and Vertex providers. Values are built in the key order
//! the `@google/genai` SDK serializes them, so request bodies equal the recorded wire JSON.

use ai_types::transcript::{collapse_system_messages, transform_messages};
use ai_types::types::{
    AssistantContent, AssistantMessage, AssistantMessageEvent, Mapped, Message, Model, StopReason,
    TextContent, ThinkingContent, Tool, ToolCall, ToolResultMessage, TranscriptContext,
    UserContent, UserMessage, UserMessageContent,
};
use ai_types::clamp_thinking_level;
use ultron_json::{JsonMap, JsonValue};

use crate::constrained;
use crate::provider::{Run, json_object};

/// Emit the closing event for an open text or thinking block.
pub(crate) fn close_content_block<S>(run: &mut Run<'_, '_, S>, index: Option<usize>) {
    let Some(index) = index else {
        return;
    };
    match run.output.content[index].clone() {
        AssistantContent::Text(block) => run.emit(|partial| AssistantMessageEvent::TextEnd {
            content_index: index,
            content: block.text,
            partial,
        }),
        AssistantContent::Thinking(block) => {
            run.emit(|partial| AssistantMessageEvent::ThinkingEnd {
                content_index: index,
                content: block.thinking,
                partial,
            })
        }
        AssistantContent::ToolCall(_) => {}
    }
}

fn open_content_block<S>(run: &mut Run<'_, '_, S>, thinking: bool) -> usize {
    let index = run.output.content.len();
    if thinking {
        run.output
            .content
            .push(AssistantContent::Thinking(ThinkingContent {
                thinking: String::new(),
                thinking_signature: None,
                redacted: None,
            }));
        run.emit(|partial| AssistantMessageEvent::ThinkingStart {
            content_index: index,
            partial,
        });
    } else {
        run.output.content.push(AssistantContent::Text(TextContent {
            text: String::new(),
            text_signature: None,
        }));
        run.emit(|partial| AssistantMessageEvent::TextStart {
            content_index: index,
            partial,
        });
    }
    index
}

/// Append a text or thinking delta, opening/closing content blocks when switching kinds.
pub(crate) fn push_content_delta<S>(
    run: &mut Run<'_, '_, S>,
    current: fn(&mut S) -> &mut Option<usize>,
    text: &str,
    thinking: bool,
    signature: Option<&str>,
) {
    let open = (*current(&mut run.state))
        .map(|index| matches!(run.output.content[index], AssistantContent::Thinking(_)));
    if open != Some(thinking) {
        let prev = current(&mut run.state).take();
        close_content_block(run, prev);
        let index = open_content_block(run, thinking);
        *current(&mut run.state) = Some(index);
    }

    let index = run.output.content.len() - 1;
    let delta = text.to_string();
    let incoming_sig = signature.filter(|sig| !sig.is_empty()).map(str::to_string);

    match &mut run.output.content[index] {
        AssistantContent::Thinking(block) => {
            block.thinking.push_str(text);
            if let Some(sig) = incoming_sig {
                block.thinking_signature = Some(sig);
            }
            run.emit(|partial| AssistantMessageEvent::ThinkingDelta {
                content_index: index,
                delta,
                partial,
            });
        }
        AssistantContent::Text(block) => {
            block.text.push_str(text);
            if let Some(sig) = incoming_sig {
                block.text_signature = Some(sig);
            }
            run.emit(|partial| AssistantMessageEvent::TextDelta {
                content_index: index,
                delta,
                partial,
            });
        }
        AssistantContent::ToolCall(_) => {}
    }
}

/// Resolve a pi level (or the model's mapping of it) to `minimal | low | medium | high`.
pub fn resolve_google_thinking_level(model: &Model, level: &str) -> Result<&'static str, String> {
    let resolved = model.mapped_or(level).to_lowercase();
    match resolved.as_str() {
        "minimal" => Ok("minimal"),
        "low" => Ok("low"),
        "medium" => Ok("medium"),
        "high" => Ok("high"),
        _ => {
            let mapped = match model.thinking_level(level) {
                Mapped::Missing => "undefined".to_string(),
                Mapped::Unsupported => "null".to_string(),
                Mapped::Value(value) => value.to_string(),
            };
            Err(format!(
                "Unsupported Google thinking level mapping for {}/{}: {level} -> {mapped}",
                model.provider, model.id
            ))
        }
    }
}

/// Whether the model takes Gemini's discrete `thinkingLevel` instead of a token `thinkingBudget`.
pub fn uses_google_thinking_level(model_id: &str) -> bool {
    let lower_id = model_id.to_lowercase();
    let gemini3 = lower_id.find("gemini-3").is_some_and(|start| {
        let rest = &lower_id[start + "gemini-3".len()..];
        let rest = match rest.strip_prefix('.') {
            Some(minor) if minor.starts_with(|ch: char| ch.is_ascii_digit()) => {
                minor.trim_start_matches(|ch: char| ch.is_ascii_digit())
            }
            _ => rest,
        };
        rest.starts_with("-pro") || rest.starts_with("-flash")
    });

    gemini3
        || lower_id == "gemini-flash-latest"
        || lower_id == "gemini-flash-lite-latest"
        || lower_id.contains("gemma-4")
        || lower_id.contains("gemma4")
}

pub fn to_google_thinking_level(level: &str) -> &'static str {
    match level {
        "minimal" => "MINIMAL",
        "low" => "LOW",
        "medium" => "MEDIUM",
        _ => "HIGH",
    }
}

/// `thinkingConfig` for a reasoning model with thinking turned off.
pub fn disabled_google_thinking_config(model: &Model) -> Result<JsonValue, String> {
    if !uses_google_thinking_level(&model.id) {
        return Ok(json_object([("thinkingBudget", JsonValue::from(0))]));
    }
    let fallback = clamp_thinking_level(model, "off");
    if fallback == "off" {
        return Ok(json_object([("thinkingBudget", JsonValue::from(0))]));
    }
    let level = resolve_google_thinking_level(model, fallback)?;
    Ok(json_object([(
        "thinkingLevel",
        JsonValue::from(to_google_thinking_level(level)),
    )]))
}

/// Google requires base64 (`TYPE_BYTES`) signatures.
fn is_valid_thought_signature(signature: Option<&str>) -> bool {
    let Some(sig) = signature.filter(|raw| !raw.is_empty()) else {
        return false;
    };
    if !sig.len().is_multiple_of(4) {
        return false;
    }
    let body = sig.trim_end_matches('=');
    sig.len() - body.len() <= 2
        && !body.is_empty()
        && body
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'+' || byte == b'/')
}

fn resolve_thought_signature(same_model: bool, signature: Option<&str>) -> Option<String> {
    (same_model && is_valid_thought_signature(signature))
        .then(|| signature.unwrap_or_default().to_string())
}

fn gemini_major_version(model_id: &str) -> Option<u64> {
    let lower_id = model_id.to_lowercase();
    let rest = lower_id.strip_prefix("gemini-")?;
    let rest = rest.strip_prefix("live-").unwrap_or(rest);
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    digits.parse().ok()
}

/// Models behind Google APIs that need explicit ids on function calls and responses.
pub fn requires_tool_call_id(model_id: &str) -> bool {
    model_id.starts_with("claude-")
        || model_id.starts_with("gpt-oss-")
        || gemini_major_version(model_id).is_some_and(|version| version >= 3)
}

fn supports_multimodal_function_response(model_id: &str) -> bool {
    gemini_major_version(model_id).is_none_or(|version| version >= 3)
}

/// Gemini 3+ enforces required function parameters in validated tool-calling modes.
pub fn supports_google_strict_tool_sampling(model_id: &str) -> bool {
    gemini_major_version(model_id).is_some_and(|version| version >= 3)
}

fn inline_data(data: &str, mime_type: &str) -> JsonValue {
    json_object([(
        "inlineData",
        json_object([
            ("mimeType", JsonValue::from(mime_type)),
            ("data", JsonValue::from(data)),
        ]),
    )])
}

/// A text part with optional `thought` and `thoughtSignature`, keys in upstream's order.
fn text_part(text: &str, thought: bool, signature: Option<String>) -> JsonValue {
    let mut part = JsonMap::new();
    if thought {
        part.insert("thought".into(), JsonValue::Bool(true));
    }
    part.insert("text".into(), JsonValue::from(text));
    if let Some(sig) = signature {
        part.insert("thoughtSignature".into(), JsonValue::String(sig));
    }
    JsonValue::Object(part)
}

fn reorder(object: &JsonMap, keys: &[&str]) -> JsonMap {
    keys.iter()
        .filter_map(|key| {
            object
                .get(key)
                .map(|value| ((*key).to_string(), value.clone()))
        })
        .collect()
}

const PART_KEYS: [&str; 6] = [
    "functionCall",
    "functionResponse",
    "inlineData",
    "text",
    "thought",
    "thoughtSignature",
];

fn part_to_wire(part: &JsonValue, vertex: bool) -> JsonValue {
    let Some(object) = part.as_object() else {
        return part.clone();
    };
    let mut wire = reorder(object, &PART_KEYS);
    if !vertex {
        if let Some(JsonValue::Object(call)) = wire.get_mut("functionCall") {
            *call = reorder(call, &["args", "id", "name"]);
        }
        if let Some(JsonValue::Object(blob)) = wire.get_mut("inlineData") {
            *blob = reorder(blob, &["data", "mimeType"]);
        }
    }
    JsonValue::Object(wire)
}

/// The SDK's `contentToMldev` / `contentToVertex` over upstream-shaped `contents`: part keys
/// in SDK order; the Gemini API transform also reorders `functionCall` (`args`, `id`, `name`)
/// and `inlineData` (`data`, `mimeType`), which the Vertex transform passes through.
pub fn contents_to_wire(contents: &[JsonValue], vertex: bool) -> Vec<JsonValue> {
    contents
        .iter()
        .map(|content| {
            let parts: Vec<JsonValue> = content
                .get("parts")
                .and_then(JsonValue::as_array)
                .into_iter()
                .flatten()
                .map(|part| part_to_wire(part, vertex))
                .collect();
            let role = content.get("role").cloned().unwrap_or(JsonValue::Null);
            json_object([("parts", JsonValue::Array(parts)), ("role", role)])
        })
        .collect()
}

fn normalize_google_tool_id(id: &str, needs_id: bool) -> String {
    if !needs_id {
        return id.to_string();
    }
    id.chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
                ch
            } else {
                '_'
            }
        })
        .take(64)
        .collect()
}

fn convert_user_message(user: &UserMessage) -> Option<JsonValue> {
    let parts: Vec<JsonValue> = match &user.content {
        UserMessageContent::Text(text) => vec![text_part(text, false, None)],
        UserMessageContent::Blocks(blocks) => blocks
            .iter()
            .map(|block| match block {
                UserContent::Text(text) => text_part(&text.text, false, None),
                UserContent::Image(image) => inline_data(&image.data, &image.mime_type),
            })
            .collect(),
    };
    (!parts.is_empty()).then(|| {
        json_object([
            ("parts", JsonValue::Array(parts)),
            ("role", JsonValue::from("user")),
        ])
    })
}

fn convert_tool_call_block(call: &ToolCall, same: bool, needs_id: bool) -> JsonValue {
    let sig = resolve_thought_signature(same, call.thought_signature.as_deref());
    let mut function_call = JsonMap::new();
    let args = if call.arguments.is_null() {
        JsonValue::Object(JsonMap::new())
    } else {
        call.arguments.clone()
    };

    function_call.insert("name".into(), JsonValue::String(call.name.clone()));
    function_call.insert("args".into(), args);
    if needs_id {
        function_call.insert("id".into(), JsonValue::String(call.id.clone()));
    }

    let mut part = JsonMap::new();
    part.insert("functionCall".into(), JsonValue::Object(function_call));
    if let Some(sig) = sig {
        part.insert("thoughtSignature".into(), JsonValue::String(sig));
    }
    JsonValue::Object(part)
}

fn convert_assistant_block(
    block: &AssistantContent,
    same: bool,
    needs_id: bool,
) -> Option<JsonValue> {
    match block {
        AssistantContent::Text(text) => {
            let sig = resolve_thought_signature(same, text.text_signature.as_deref());
            (!(text.text.trim().is_empty() && sig.is_none()))
                .then(|| text_part(&text.text, false, sig))
        }
        AssistantContent::Thinking(thinking) if same => {
            let sig = resolve_thought_signature(same, thinking.thinking_signature.as_deref());
            (!(thinking.thinking.trim().is_empty() && sig.is_none()))
                .then(|| text_part(&thinking.thinking, true, sig))
        }
        AssistantContent::Thinking(thinking) => (!thinking.thinking.trim().is_empty())
            .then(|| text_part(&thinking.thinking, false, None)),
        AssistantContent::ToolCall(call) => Some(convert_tool_call_block(call, same, needs_id)),
    }
}

fn convert_assistant_message(
    assistant: &AssistantMessage,
    model: &Model,
    needs_id: bool,
) -> Option<JsonValue> {
    let same = assistant.provider == model.provider && assistant.model == model.id;
    let parts: Vec<JsonValue> = assistant
        .content
        .iter()
        .filter_map(|block| convert_assistant_block(block, same, needs_id))
        .collect();
    (!parts.is_empty()).then(|| {
        json_object([
            ("parts", JsonValue::Array(parts)),
            ("role", JsonValue::from("model")),
        ])
    })
}

fn collect_tool_result_images(result: &ToolResultMessage, model: &Model) -> Vec<JsonValue> {
    if !model.supports_images() {
        return Vec::new();
    }
    result
        .content
        .iter()
        .filter_map(|block| match block {
            UserContent::Image(image) => Some(inline_data(&image.data, &image.mime_type)),
            UserContent::Text(_) => None,
        })
        .collect()
}

fn merge_function_response(contents: &mut Vec<JsonValue>, part: JsonValue) {
    let merge = contents.last_mut().filter(|last| {
        last.get("role").and_then(JsonValue::as_str) == Some("user")
            && last
                .get("parts")
                .and_then(JsonValue::as_array)
                .is_some_and(|parts| {
                    parts
                        .iter()
                        .any(|item| item.get("functionResponse").is_some())
                })
    });
    match merge {
        Some(last) => {
            if let Some(parts) = last.get_mut("parts").and_then(JsonValue::as_array_mut) {
                parts.push(part);
            }
        }
        None => contents.push(json_object([
            ("parts", JsonValue::Array(vec![part])),
            ("role", JsonValue::from("user")),
        ])),
    }
}

fn push_tool_result(
    contents: &mut Vec<JsonValue>,
    result: &ToolResultMessage,
    model: &Model,
    needs_id: bool,
) {
    let text = result.joined_text();
    let images = collect_tool_result_images(result, model);
    let multimodal = supports_multimodal_function_response(&model.id);
    let value = if !text.is_empty() {
        text
    } else if !images.is_empty() {
        "(see attached image)".to_string()
    } else {
        String::new()
    };

    let mut response = JsonMap::new();
    response.insert("name".into(), JsonValue::String(result.tool_name.clone()));
    let key = if result.is_error { "error" } else { "output" };
    response.insert(
        "response".into(),
        json_object([(key, JsonValue::String(value))]),
    );
    if !images.is_empty() && multimodal {
        response.insert("parts".into(), JsonValue::Array(images.clone()));
    }
    if needs_id {
        response.insert(
            "id".into(),
            JsonValue::String(result.tool_call_id.clone()),
        );
    }

    merge_function_response(
        contents,
        json_object([("functionResponse", JsonValue::Object(response))]),
    );

    if !images.is_empty() && !multimodal {
        let mut parts = vec![text_part("Tool result image:", false, None)];
        parts.extend(images);
        contents.push(json_object([
            ("parts", JsonValue::Array(parts)),
            ("role", JsonValue::from("user")),
        ]));
    }
}

/// Convert the transcript to Gemini `contents` (the leading system prompt travels separately),
/// shaped as upstream builds them; `contents_to_wire` gives the serialized form.
pub fn convert_messages(model: &Model, context: &TranscriptContext, now: i64) -> Vec<JsonValue> {
    let collapsed = collapse_system_messages(context).messages;
    let conversation = match collapsed.first() {
        Some(Message::System(_)) => &collapsed[1..],
        _ => &collapsed[..],
    };
    let needs_id = requires_tool_call_id(&model.id);
    let normalize = |id: &str, _: &AssistantMessage| normalize_google_tool_id(id, needs_id);
    let transformed = transform_messages(conversation, model, Some(&normalize), now);

    let mut contents: Vec<JsonValue> = Vec::new();
    for message in &transformed {
        let entry = match message {
            Message::User(user) => convert_user_message(user),
            Message::Assistant(assistant) => convert_assistant_message(assistant, model, needs_id),
            Message::ToolResult(result) => {
                push_tool_result(&mut contents, result, model, needs_id);
                None
            }
            Message::System(_) => None,
        };
        if let Some(entry) = entry {
            contents.push(entry);
        }
    }
    contents
}

const JSON_SCHEMA_META_DECLARATIONS: [&str; 8] = [
    "$schema",
    "$id",
    "$anchor",
    "$dynamicAnchor",
    "$vocabulary",
    "$comment",
    "$defs",
    "definitions",
];

/// Strip JSON Schema meta declarations for the OpenAPI `parameters` field.
fn sanitize_for_open_api(schema: &JsonValue) -> JsonValue {
    match schema {
        JsonValue::Object(object) => JsonValue::Object(
            object
                .iter()
                .filter(|(key, _)| !JSON_SCHEMA_META_DECLARATIONS.contains(&key.as_str()))
                .map(|(key, value)| (key.clone(), sanitize_for_open_api(value)))
                .collect(),
        ),
        other => other.clone(),
    }
}

/// Gemini `tools` (one `functionDeclarations` entry), `None` when there are no tools.
pub fn convert_tools(
    tools: &[Tool],
    use_parameters: bool,
    supports_strict_mode: bool,
) -> Result<Option<JsonValue>, String> {
    if tools.is_empty() {
        return Ok(None);
    }

    let mut declarations = Vec::new();
    for tool in tools {
        let strict = constrained::resolve_json_schema_strict_sampling(
            tool,
            supports_strict_mode,
        )?;
        let parameters = constrained::json_schema_tool_parameters(tool, strict)?;
        let mut declaration = JsonMap::new();
        declaration.insert("name".into(), JsonValue::String(tool.name.clone()));
        declaration.insert(
            "description".into(),
            JsonValue::String(tool.description.clone()),
        );
        if use_parameters {
            declaration.insert("parameters".into(), sanitize_for_open_api(&parameters));
        } else {
            declaration.insert("parametersJsonSchema".into(), parameters);
        }
        declarations.push(JsonValue::Object(declaration));
    }

    Ok(Some(JsonValue::Array(vec![json_object([(
        "functionDeclarations",
        JsonValue::Array(declarations),
    )])])))
}

fn map_tool_choice(choice: &str) -> &'static str {
    match choice {
        "none" => "NONE",
        "any" => "ANY",
        _ => "AUTO",
    }
}

/// `functionCallingConfig.mode`: explicit none/any win, then `VALIDATED` when any tool samples
/// strictly.
pub fn resolve_google_function_calling_mode(
    tools: &[Tool],
    tool_choice: Option<&str>,
    supports_strict_mode: bool,
) -> Result<Option<&'static str>, String> {
    let mut strict = false;
    for tool in tools {
        let tool_strict = constrained::resolve_json_schema_strict_sampling(
            tool,
            supports_strict_mode,
        )?;
        strict |= tool_strict == Some(true);
    }
    if let Some(choice @ ("none" | "any")) = tool_choice {
        return Ok(Some(map_tool_choice(choice)));
    }
    if strict {
        return Ok(Some("VALIDATED"));
    }
    Ok(tool_choice.map(map_tool_choice))
}

/// `mapStopReason` over the SDK's `FinishReason` values; unknown values throw.
pub fn map_stop_reason(reason: &str) -> Result<StopReason, String> {
    match reason {
        "STOP" => Ok(StopReason::Stop),
        "MAX_TOKENS" => Ok(StopReason::Length),
        "BLOCKLIST"
        | "PROHIBITED_CONTENT"
        | "SPII"
        | "SAFETY"
        | "IMAGE_SAFETY"
        | "IMAGE_PROHIBITED_CONTENT"
        | "IMAGE_RECITATION"
        | "IMAGE_OTHER"
        | "RECITATION"
        | "FINISH_REASON_UNSPECIFIED"
        | "OTHER"
        | "LANGUAGE"
        | "MALFORMED_FUNCTION_CALL"
        | "UNEXPECTED_TOOL_CALL"
        | "TOO_MANY_TOOL_CALLS"
        | "NO_IMAGE" => Ok(StopReason::Error),
        other => Err(format!("Unhandled stop reason: {other}")),
    }
}
