//! Ultron's canonical transcript as Claude Code stream-json frames, and the generation fields
//! Claude Code receives through `CLAUDE_CODE_EXTRA_BODY`.

use super::ClaudeError;
use super::catalog::{
    accepts_thinking_disable,
    supports_adaptive_thinking,
};
use crate::json_ext::{json_obj, set_field};
use ai_types::transcript::render_system_message_update;
use ai_types::types::{
    AssistantContent, AssistantMessage, Message, Tool, ToolResultMessage, UserContent,
    UserMessage, UserMessageContent,
};
use std::collections::BTreeSet;
use ultron_json::{JsonMap, JsonValue, stringify_exact};

/// Claude Code's MCP namespace for the inert inventory server named `ultron`.
pub const PREFIX: &str = "mcp__ultron__";
/// The model's one tool. Nothing else is ever advertised.
pub const TOOL: &str = "rlm";
/// `providerMetadata` key and carrier type of an assistant message this provider produced.
pub const CARRIER_KEY: &str = "claude-subscription";
pub const CARRIER: &str = "claude-subscription.native_assistant";
pub const CARRIER_VERSION: u64 = 1;

/// Reasoning as the native request expresses it: enabled or disabled, and an effort level.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Reasoning {
    pub enabled: Option<bool>,
    pub effort: Option<String>,
}

/// The generation fields of one request.
#[derive(Clone, Debug, Default)]
pub struct BodyParams<'a> {
    pub model: &'a str,
    pub tools: &'a [Tool],
    pub max_tokens: Option<u64>,
    pub reasoning: Option<Reasoning>,
    pub json_schema: Option<JsonValue>,
    pub stop_sequences: Option<Vec<String>>,
}

/// The encoded extra body, the inert MCP manifest and the advertised host tool names.
#[derive(Clone, Debug, PartialEq)]
pub struct Body {
    pub encoded: String,
    pub manifest: Vec<JsonValue>,
    pub names: BTreeSet<String>,
}

impl Body {
    pub fn value(&self) -> JsonValue {
        ultron_json::parse(&self.encoded).unwrap_or(JsonValue::Null)
    }
}

const EFFORTS: &[&str] = &["none", "low", "medium", "high", "xhigh", "max"];

/// Maps a requested reasoning level to the native effort (`minimal` -> `low`, `ultra` -> `max`).
pub fn clamp_effort(effort: Option<&str>) -> Result<Option<String>, ClaudeError> {
    let Some(effort) = effort else {
        return Ok(None);
    };
    let mapped = match effort {
        "minimal" => "low",
        "ultra" => "max",
        other => other,
    };
    if EFFORTS.contains(&mapped) {
        Ok(Some(mapped.to_string()))
    } else {
        Err(ClaudeError::Invalid(
            "Unsupported native reasoning effort".into(),
        ))
    }
}

fn strip_null_from_type(out: &mut JsonMap) {
    let Some(JsonValue::Array(types)) = out.get("type") else {
        return;
    };
    let kept: Vec<JsonValue> = types
        .iter()
        .filter(|entry| entry.as_str() != Some("null"))
        .cloned()
        .collect();
    if kept.len() < types.len() {
        let replaced = if kept.len() == 1 {
            kept[0].clone()
        } else {
            JsonValue::Array(kept)
        };
        out.insert("type".into(), replaced);
    }
}

fn strip_null_from_union(out: &mut JsonMap, key: &str) {
    let Some(JsonValue::Array(branches)) = out.get(key) else {
        return;
    };
    let is_null_branch = |branch: &JsonValue| {
        branch.get("type").and_then(JsonValue::as_str) == Some("null")
            && branch.as_object().is_some_and(|map| map.len() == 1)
    };
    let mut kept = Vec::new();
    for branch in branches {
        if !is_null_branch(branch) {
            kept.push(branch.clone());
        }
    }
    if kept.len() == branches.len() || kept.is_empty() {
        return;
    }
    if kept.len() == 1 {
        out.remove(key);
        if let JsonValue::Object(single) = &kept[0] {
            for (field, value) in single {
                out.insert(field.clone(), value.clone());
            }
        }
    } else {
        out.insert(key.into(), JsonValue::Array(kept));
    }
}

fn strip_nullable_unions(schema: &JsonValue) -> JsonValue {
    match schema {
        JsonValue::Array(items) => {
            JsonValue::Array(items.iter().map(strip_nullable_unions).collect())
        }
        JsonValue::Object(map) => {
            let mut out = JsonMap::with_capacity(map.len());
            for (key, value) in map {
                out.insert(key.clone(), strip_nullable_unions(value));
            }
            strip_null_from_type(&mut out);
            strip_null_from_union(&mut out, "anyOf");
            strip_null_from_union(&mut out, "oneOf");
            JsonValue::Object(out)
        }
        other => other.clone(),
    }
}

/// Normalizes a tool input schema for Anthropic's validator: strips nullable unions, removes
/// top-level `oneOf`/`allOf`/`anyOf`, and ensures object schemas carry `properties`.
pub fn normalize_input_schema(schema: &JsonValue) -> JsonValue {
    let mut normalized = strip_nullable_unions(schema);
    if let JsonValue::Object(map) = &mut normalized {
        let banned = ["oneOf", "allOf", "anyOf"];
        if banned.iter().any(|key| map.contains_key(key)) {
            for key in banned {
                map.remove(key);
            }
            if !map.contains_key("type") {
                map.insert("type".into(), JsonValue::from("object"));
            }
        }
        let is_object_type = map.get("type").and_then(JsonValue::as_str) == Some("object");
        if is_object_type && !map.get("properties").is_some_and(JsonValue::is_object) {
            map.insert("properties".into(), JsonValue::Object(JsonMap::new()));
        }
    }
    normalized
}

fn apply_reasoning(
    body: &mut JsonMap,
    model: &str,
    reasoning: &Reasoning,
) -> Result<(), ClaudeError> {
    let effort = clamp_effort(reasoning.effort.as_deref())?;
    if reasoning.enabled == Some(false) || effort.as_deref() == Some("none") {
        if accepts_thinking_disable(model) {
            body.insert(
                "thinking".into(),
                json_obj([("type", JsonValue::from("disabled"))]),
            );
            body.insert(
                "context_management".into(),
                json_obj([("edits", JsonValue::Array(Vec::new()))]),
            );
        } else {
            body.insert(
                "output_config".into(),
                json_obj([("effort", JsonValue::from("low"))]),
            );
        }
        return Ok(());
    }
    if reasoning.enabled == Some(true) && supports_adaptive_thinking(model) {
        body.insert(
            "thinking".into(),
            json_obj([
                ("type", JsonValue::from("adaptive")),
                ("display", JsonValue::from("summarized")),
            ]),
        );
    }
    if let Some(effort) = effort {
        body.insert(
            "output_config".into(),
            json_obj([("effort", JsonValue::from(effort))]),
        );
    }
    Ok(())
}

fn apply_generation_options(
    body: &mut JsonMap,
    params: &BodyParams<'_>,
) -> Result<(), ClaudeError> {
    if let Some(schema) = &params.json_schema {
        if !schema.is_object() {
            return Err(ClaudeError::Invalid(
                "response_format requires a JSON Schema object".into(),
            ));
        }
        if !body.contains_key("output_config") {
            body.insert("output_config".into(), JsonValue::Object(JsonMap::new()));
        }
        if let Some(config) = body.get_mut("output_config") {
            set_field(
                config,
                "format",
                json_obj([
                    ("type", JsonValue::from("json_schema")),
                    ("schema", schema.clone()),
                ]),
            );
        }
    }
    if let Some(max_tokens) = params.max_tokens {
        if max_tokens < 1 {
            return Err(ClaudeError::Invalid(
                "max_tokens must be a positive integer".into(),
            ));
        }
        body.insert("max_tokens".into(), JsonValue::from(max_tokens));
    }
    if let Some(stop) = &params.stop_sequences {
        if stop.iter().any(String::is_empty) {
            return Err(ClaudeError::Invalid(
                "stop_sequences must be a list of nonempty strings".into(),
            ));
        }
        let values = stop.iter().map(|item| JsonValue::from(item.as_str())).collect();
        body.insert("stop_sequences".into(), JsonValue::Array(values));
    }
    Ok(())
}

struct ToolEntries {
    manifest: Vec<JsonValue>,
    offered: Vec<JsonValue>,
    names: BTreeSet<String>,
}

fn build_tool_entries(tools: &[Tool]) -> Result<ToolEntries, ClaudeError> {
    let mut manifest = Vec::new();
    let mut offered = Vec::new();
    let mut names = BTreeSet::new();

    for tool in tools {
        if tool.name != TOOL {
            return Err(ClaudeError::Invalid(format!(
                "claude-subscription advertises exactly one tool, `{TOOL}`; refusing to advertise `{}`",
                tool.name
            )));
        }
        if !names.insert(tool.name.clone()) {
            return Err(ClaudeError::Invalid("Tool names must be unique".into()));
        }
        if !tool.parameters.is_object() {
            return Err(ClaudeError::Invalid(
                "Tool schema must be an object and description a string".into(),
            ));
        }

        let schema = normalize_input_schema(&tool.parameters);
        manifest.push(json_obj([
            ("name", JsonValue::from(tool.name.as_str())),
            ("description", JsonValue::from(tool.description.as_str())),
            ("inputSchema", schema.clone()),
        ]));
        offered.push(json_obj([
            ("name", JsonValue::from(format!("{PREFIX}{}", tool.name))),
            ("description", JsonValue::from(tool.description.as_str())),
            ("input_schema", schema),
        ]));
    }

    Ok(ToolEntries {
        manifest,
        offered,
        names,
    })
}

/// Builds the extra body JSON and inert MCP manifest. Only `rlm` may be advertised.
pub fn request_body(params: &BodyParams<'_>) -> Result<Body, ClaudeError> {
    let mut body = JsonMap::new();
    if let Some(reasoning) = &params.reasoning {
        apply_reasoning(&mut body, params.model, reasoning)?;
    }
    apply_generation_options(&mut body, params)?;

    let ToolEntries {
        manifest,
        offered,
        names,
    } = build_tool_entries(params.tools)?;
    body.insert("tools".into(), JsonValue::Array(offered));

    let encoded = stringify_exact(&JsonValue::Object(body));
    Ok(Body {
        encoded,
        manifest,
        names,
    })
}

/// Visible projection of an assistant message checked against its carrier: trimmed text and tool
/// calls.
pub fn projection(message: &AssistantMessage) -> JsonValue {
    let text: String = message
        .content
        .iter()
        .filter_map(|block| match block {
            AssistantContent::Text(part) => Some(part.text.as_str()),
            _ => None,
        })
        .collect();
    let calls: Vec<JsonValue> = message
        .content
        .iter()
        .filter_map(|block| match block {
            AssistantContent::ToolCall(call) => Some(json_obj([
                ("id", JsonValue::from(call.id.as_str())),
                ("name", JsonValue::from(call.name.as_str())),
                ("input", call.arguments.clone()),
            ])),
            _ => None,
        })
        .collect();

    json_obj([
        ("content", JsonValue::from(text.trim())),
        ("tool_calls", JsonValue::Array(calls)),
    ])
}

/// Builds the versioned carrier stored in `provider_metadata`.
pub fn carrier(messages: Vec<JsonValue>, proj: JsonValue) -> JsonValue {
    json_obj([
        ("type", JsonValue::from(CARRIER)),
        ("version", JsonValue::from(CARRIER_VERSION)),
        ("messages", JsonValue::Array(messages)),
        ("projection", proj),
    ])
}

fn image_user_block(image: &ai_types::types::ImageContent) -> JsonValue {
    let source = json_obj([
        ("type", JsonValue::from("base64")),
        ("media_type", JsonValue::from(image.mime_type.as_str())),
        ("data", JsonValue::from(image.data.as_str())),
    ]);
    json_obj([("type", JsonValue::from("image")), ("source", source)])
}

fn user_blocks(content: &[UserContent]) -> Vec<JsonValue> {
    content
        .iter()
        .filter_map(|block| match block {
            UserContent::Text(part) if part.text.is_empty() => None,
            UserContent::Text(part) => Some(json_obj([
                ("type", JsonValue::from("text")),
                ("text", JsonValue::from(part.text.as_str())),
            ])),
            UserContent::Image(image) => Some(image_user_block(image)),
        })
        .collect()
}

fn carried(message: &AssistantMessage) -> Result<Option<Vec<JsonValue>>, ClaudeError> {
    let Some(carrier_val) = message
        .provider_metadata
        .as_ref()
        .and_then(|meta| meta.get(CARRIER_KEY))
    else {
        return Ok(None);
    };
    let valid_type = carrier_val.get("type").and_then(JsonValue::as_str) == Some(CARRIER);
    let valid_version =
        carrier_val.get("version").and_then(JsonValue::as_u64) == Some(CARRIER_VERSION);
    if !valid_type || !valid_version {
        return Err(ClaudeError::Invalid(
            "Unsupported native assistant carrier version".into(),
        ));
    }

    let mut expected = carrier_val
        .get("projection")
        .cloned()
        .unwrap_or(JsonValue::Null);
    if let Some(text) = expected.get("content").and_then(JsonValue::as_str).map(str::to_string) {
        set_field(&mut expected, "content", JsonValue::from(text.trim()));
    }
    if projection(message) != expected {
        return Ok(None);
    }
    Ok(carrier_val
        .get("messages")
        .and_then(JsonValue::as_array)
        .cloned())
}

fn push_frame(frames: &mut Vec<JsonValue>, role: &str, blocks: Vec<JsonValue>) {
    if blocks.is_empty() {
        return;
    }
    if role == "user"
        && let Some(last) = frames.last_mut()
        && last.get("type").and_then(JsonValue::as_str) == Some("user")
        && let Some(content) = last
            .get_mut("message")
            .and_then(|msg| msg.get_mut("content"))
            .and_then(JsonValue::as_array_mut)
    {
        content.extend(blocks);
        return;
    }
    frames.push(json_obj([
        ("type", JsonValue::from(role)),
        (
            "message",
            json_obj([
                ("role", JsonValue::from(role)),
                ("content", JsonValue::Array(blocks)),
            ]),
        ),
    ]));
}

fn tool_use_block(call: &ai_types::types::ToolCall, names: &BTreeSet<String>) -> JsonValue {
    let name = if names.contains(&call.name) {
        format!("{PREFIX}{}", call.name)
    } else {
        call.name.clone()
    };
    let input = if call.arguments.is_object() {
        call.arguments.clone()
    } else {
        JsonValue::Object(JsonMap::new())
    };
    json_obj([
        ("type", JsonValue::from("tool_use")),
        ("id", JsonValue::from(call.id.as_str())),
        ("name", JsonValue::from(name)),
        ("input", input),
    ])
}

fn assistant_blocks(assistant: &AssistantMessage, names: &BTreeSet<String>) -> Vec<JsonValue> {
    let mut blocks = Vec::new();
    for block in &assistant.content {
        match block {
            AssistantContent::Text(part) if !part.text.trim().is_empty() => {
                blocks.push(json_obj([
                    ("type", JsonValue::from("text")),
                    ("text", JsonValue::from(part.text.as_str())),
                ]));
            }
            AssistantContent::ToolCall(call) => {
                blocks.push(tool_use_block(call, names));
            }
            _ => {}
        }
    }
    blocks
}

fn push_assistant_frame(
    frames: &mut Vec<JsonValue>,
    assistant: &AssistantMessage,
    names: &BTreeSet<String>,
) -> Result<(), ClaudeError> {
    if let Some(native) = carried(assistant)? {
        for mut message in native {
            if let Some(obj) = message.as_object_mut() {
                obj.remove("usage");
            }
            frames.push(json_obj([
                ("type", JsonValue::from("assistant")),
                ("message", message),
            ]));
        }
        return Ok(());
    }
    push_frame(frames, "assistant", assistant_blocks(assistant, names));
    Ok(())
}

fn push_tool_result_frame(frames: &mut Vec<JsonValue>, result: &ToolResultMessage) {
    let mut block = json_obj([
        ("type", JsonValue::from("tool_result")),
        ("tool_use_id", JsonValue::from(result.tool_call_id.as_str())),
    ]);
    match &result.content[..] {
        [] => {}
        [UserContent::Text(part)] => {
            set_field(&mut block, "content", JsonValue::from(part.text.as_str()));
        }
        content => {
            set_field(&mut block, "content", JsonValue::Array(user_blocks(content)));
        }
    }
    if result.is_error {
        set_field(&mut block, "is_error", JsonValue::Bool(true));
    }
    push_frame(frames, "user", vec![block]);
}

fn push_user_frame(frames: &mut Vec<JsonValue>, user: &UserMessage) {
    let blocks = match &user.content {
        UserMessageContent::Text(text) if text.is_empty() => Vec::new(),
        UserMessageContent::Text(text) => vec![json_obj([
            ("type", JsonValue::from("text")),
            ("text", JsonValue::from(text.as_str())),
        ])],
        UserMessageContent::Blocks(blocks) => user_blocks(blocks),
    };
    push_frame(frames, "user", blocks);
}

fn push_system_update(frames: &mut Vec<JsonValue>, system: &ai_types::types::SystemMessage) {
    let text = render_system_message_update(system);
    if text.is_empty() {
        return;
    }
    let block = json_obj([
        ("type", JsonValue::from("text")),
        ("text", JsonValue::from(text)),
    ]);
    push_frame(frames, "user", vec![block]);
}

fn push_message_frame(
    frames: &mut Vec<JsonValue>,
    message: &Message,
    names: &BTreeSet<String>,
) -> Result<(), ClaudeError> {
    match message {
        Message::System(system) if !frames.is_empty() => push_system_update(frames, system),
        Message::System(_) => {}
        Message::User(user) => push_user_frame(frames, user),
        Message::Assistant(assistant) => push_assistant_frame(frames, assistant, names)?,
        Message::ToolResult(result) => push_tool_result_frame(frames, result),
    }
    Ok(())
}

/// Converts transformed post-system messages into stream-json frames.
pub fn prepare_history(
    messages: &[Message],
    names: &BTreeSet<String>,
) -> Result<Vec<JsonValue>, ClaudeError> {
    let mut frames: Vec<JsonValue> = Vec::new();
    for message in messages {
        push_message_frame(&mut frames, message, names)?;
    }

    let ends_in_user = frames.last().is_some_and(|frame| {
        frame.get("type").and_then(JsonValue::as_str) == Some("user")
            && frame
                .get("message")
                .and_then(|msg| msg.get("content"))
                .and_then(JsonValue::as_array)
                .is_some_and(|content| !content.is_empty())
    });
    if !ends_in_user {
        return Err(ClaudeError::Invalid(
            concat!(
                "History must end in a nonempty user/tool-result message; ",
                "assistant prefill is unsupported",
            )
            .into(),
        ));
    }
    Ok(frames)
}

/// Deterministic UUIDv4 session id derived from the system prompt and first frame.
pub fn conversation_session_id(system: &str, frames: &[JsonValue]) -> String {
    let first = frames
        .first()
        .and_then(|frame| frame.get("message"))
        .cloned()
        .unwrap_or(JsonValue::Null);
    let seed = stringify_exact(&JsonValue::Array(vec![JsonValue::from(system), first]));
    let digest = ultron_hash::sha256(seed.as_bytes());
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    ultron_hash::format_uuid(&bytes)
}
