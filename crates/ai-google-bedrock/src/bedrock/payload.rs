//! Request payload construction, message/tool conversion, and model capability queries for
//! Amazon Bedrock.

use super::BedrockOptions;
use super::target::configured_region;
use crate::constrained::json_schema_tool_parameters;
use crate::constrained::resolve_json_schema_strict_sampling;
use crate::provider::json_object;
use ai_types::env::{ProviderEnv, provider_env_value};
use ai_types::options::{StreamOptions, thinking_budget_for_level};
use ai_types::transcript::{
    current_tools, initial_system_message, system_message_text, transform_messages,
};
use ai_types::types::{
    AssistantContent, AssistantMessage, CacheRetention, Mapped, Message, Model, ThinkingContent,
    Tool, TranscriptContext, UserContent, UserMessage, UserMessageContent,
};
use ultron_encoding::base64::{atob, encode};
use ultron_json::{JsonEncode, JsonMap, JsonValue};

const EMPTY_TEXT_PLACEHOLDER: &str = "<empty>";

/// The JSON body in `ConverseStreamRequest` member order.
pub(super) const REQUEST_MEMBERS: &[&str] = &[
    "messages",
    "system",
    "inferenceConfig",
    "toolConfig",
    "guardrailConfig",
    "additionalModelRequestFields",
    "promptVariables",
    "additionalModelResponseFieldPaths",
    "requestMetadata",
    "performanceConfig",
    "serviceTier",
    "outputConfig",
];

fn normalize_candidate(value: &str) -> [String; 2] {
    let lower = value.to_lowercase();
    let mut dashed = String::new();
    let mut in_run = false;
    for ch in lower.chars() {
        if ch.is_whitespace() || matches!(ch, '_' | '.' | ':') {
            if !in_run {
                dashed.push('-');
            }
            in_run = true;
            continue;
        }
        dashed.push(ch);
        in_run = false;
    }
    [lower, dashed]
}

fn match_candidates(model: &Model) -> Vec<String> {
    let mut values = vec![model.id.as_str()];
    if !model.name.is_empty() {
        values.push(&model.name);
    }
    values.into_iter().flat_map(normalize_candidate).collect()
}

fn any_candidate(model: &Model, needles: &[&str]) -> bool {
    match_candidates(model)
        .iter()
        .any(|candidate| needles.iter().any(|needle| candidate.contains(needle)))
}

pub fn supports_adaptive_thinking(model: &Model) -> bool {
    any_candidate(
        model,
        &[
            "opus-4-6",
            "opus-4-7",
            "opus-4-8",
            "opus-5",
            "sonnet-4-6",
            "sonnet-5",
            "haiku-5",
            "fable-5",
        ],
    )
}

fn supports_native_xhigh_effort(model: &Model) -> bool {
    any_candidate(
        model,
        &[
            "opus-4-7",
            "opus-4-8",
            "opus-5",
            "sonnet-5",
            "haiku-5",
            "fable-5",
        ],
    )
}

pub fn is_anthropic_claude_model(model: &Model) -> bool {
    let id = model.id.to_lowercase();
    let name = model.name.to_lowercase();
    id.contains("anthropic.claude")
        || id.contains("anthropic/claude")
        || name.contains("anthropic.claude")
        || name.contains("anthropic/claude")
        || name.contains("claude")
}

pub fn supports_prompt_caching(model: &Model, env: Option<&ProviderEnv>) -> bool {
    let candidates = match_candidates(model);
    if !candidates.iter().any(|candidate| candidate.contains("claude")) {
        return provider_env_value("AWS_BEDROCK_FORCE_CACHE", env).as_deref() == Some("1");
    }
    candidates.iter().any(|candidate| {
        candidate.contains("fable-5")
            || candidate.contains("opus-5")
            || candidate.contains("sonnet-5")
            || candidate.contains("haiku-5")
            || candidate.contains("-4-")
            || candidate.contains("claude-3-7-sonnet")
            || candidate.contains("claude-3-5-haiku")
    })
}

fn effort_for(model: &Model, level: &str) -> String {
    if level == "xhigh" && supports_native_xhigh_effort(model) {
        return "xhigh".into();
    }
    if let Mapped::Value(mapped) = model.thinking_level(level) {
        return mapped.to_string();
    }
    match level {
        "minimal" | "low" => "low",
        "medium" => "medium",
        _ => "high",
    }
    .into()
}

fn cache_point(retention: CacheRetention) -> JsonValue {
    if retention == CacheRetention::Long {
        json_object([(
            "cachePoint",
            json_object([
                ("type", JsonValue::from("default")),
                ("ttl", JsonValue::from("1h")),
            ]),
        )])
    } else {
        json_object([(
            "cachePoint",
            json_object([("type", JsonValue::from("default"))]),
        )])
    }
}

fn normalize_tool_call_id(id: &str, _source: &AssistantMessage) -> String {
    let sanitized: String = id
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
                ch
            } else {
                '_'
            }
        })
        .collect();
    let units: Vec<u16> = sanitized.encode_utf16().collect();
    if units.len() > 64 {
        String::from_utf16_lossy(&units[..64])
    } else {
        sanitized
    }
}

fn non_blank_text(text: &str) -> Option<JsonValue> {
    (!text.trim().is_empty()).then(|| json_object([("text", JsonValue::from(text))]))
}

fn required_text(text: &str) -> JsonValue {
    match non_blank_text(text) {
        Some(value) => value,
        None => json_object([("text", JsonValue::from(EMPTY_TEXT_PLACEHOLDER))]),
    }
}

/// `atob` failure (`DOMException: The string to be decoded is not correctly encoded.`).
fn base64_bytes(data: &str) -> Result<Vec<u8>, String> {
    atob(data).ok_or_else(|| "The string to be decoded is not correctly encoded.".to_string())
}

fn image_block(mime_type: &str, data: &str) -> Result<JsonValue, String> {
    let format = match mime_type {
        "image/jpeg" | "image/jpg" => "jpeg",
        "image/png" => "png",
        "image/gif" => "gif",
        "image/webp" => "webp",
        other => return Err(format!("Unknown image type: {other}")),
    };
    let encoded = encode(&base64_bytes(data)?);
    Ok(json_object([
        ("format", JsonValue::from(format)),
        ("source", json_object([("bytes", JsonValue::from(encoded))])),
    ]))
}

fn sanitize_document(value: &JsonValue) -> JsonValue {
    match value {
        JsonValue::Array(items) => {
            JsonValue::Array(items.iter().map(sanitize_document).collect())
        }
        JsonValue::Object(map) => JsonValue::Object(
            map.iter()
                .filter(|(key, _)| !key.is_empty())
                .map(|(key, entry)| (key.clone(), sanitize_document(entry)))
                .collect(),
        ),
        other => other.clone(),
    }
}

fn tool_result_content(content: &[UserContent]) -> Result<Vec<JsonValue>, String> {
    let mut result = Vec::new();
    for block in content {
        match block {
            UserContent::Image(image) => {
                result.push(json_object([(
                    "image",
                    image_block(&image.mime_type, &image.data)?,
                )]));
            }
            UserContent::Text(text) => result.extend(non_blank_text(&text.text)),
        }
    }
    if result.is_empty() {
        result.push(json_object([(
            "text",
            JsonValue::from(EMPTY_TEXT_PLACEHOLDER),
        )]));
    }
    Ok(result)
}

fn convert_user_blocks(blocks: &[UserContent]) -> Result<Vec<JsonValue>, String> {
    let mut content = Vec::new();
    for block in blocks {
        match block {
            UserContent::Text(text) => content.extend(non_blank_text(&text.text)),
            UserContent::Image(image) => {
                content.push(json_object([(
                    "image",
                    image_block(&image.mime_type, &image.data)?,
                )]));
            }
        }
    }
    if content.is_empty() {
        content.push(json_object([(
            "text",
            JsonValue::from(EMPTY_TEXT_PLACEHOLDER),
        )]));
    }
    Ok(content)
}

fn convert_user_message(message: &UserMessage) -> Result<JsonValue, String> {
    let content = match &message.content {
        UserMessageContent::Text(text) => vec![required_text(text)],
        UserMessageContent::Blocks(blocks) => convert_user_blocks(blocks)?,
    };
    Ok(json_object([
        ("role", JsonValue::from("user")),
        ("content", JsonValue::Array(content)),
    ]))
}

fn convert_redacted_thinking(thinking: &ThinkingContent) -> Option<JsonValue> {
    let bytes = thinking
        .thinking_signature
        .as_deref()
        .filter(|sig| !sig.is_empty())
        .and_then(atob)
        .filter(|raw| !raw.is_empty())?;
    Some(json_object([(
        "reasoningContent",
        json_object([("redactedContent", JsonValue::from(encode(&bytes)))]),
    )]))
}

fn convert_thinking_block(thinking: &ThinkingContent, claude: bool) -> Option<JsonValue> {
    if thinking.redacted == Some(true) {
        return convert_redacted_thinking(thinking);
    }
    if thinking.thinking.trim().is_empty() {
        return None;
    }
    if !claude {
        return Some(json_object([(
            "reasoningContent",
            json_object([(
                "reasoningText",
                json_object([("text", JsonValue::from(thinking.thinking.as_str()))]),
            )]),
        )]));
    }
    match thinking
        .thinking_signature
        .as_deref()
        .filter(|sig| !sig.trim().is_empty())
    {
        None => Some(json_object([(
            "text",
            JsonValue::from(thinking.thinking.as_str()),
        )])),
        Some(signature) => Some(json_object([(
            "reasoningContent",
            json_object([(
                "reasoningText",
                json_object([
                    ("text", JsonValue::from(thinking.thinking.as_str())),
                    ("signature", JsonValue::from(signature)),
                ]),
            )]),
        )])),
    }
}

fn convert_assistant_block(block: &AssistantContent, claude: bool) -> Option<JsonValue> {
    match block {
        AssistantContent::Text(text) => non_blank_text(&text.text),
        AssistantContent::ToolCall(call) => Some(json_object([(
            "toolUse",
            json_object([
                ("toolUseId", JsonValue::from(call.id.as_str())),
                ("name", JsonValue::from(call.name.as_str())),
                ("input", sanitize_document(&call.arguments)),
            ]),
        )])),
        AssistantContent::Thinking(thinking) => convert_thinking_block(thinking, claude),
    }
}

fn convert_assistant_message(message: &AssistantMessage, claude: bool) -> Option<JsonValue> {
    let blocks: Vec<JsonValue> = message
        .content
        .iter()
        .filter_map(|block| convert_assistant_block(block, claude))
        .collect();
    if blocks.is_empty() {
        return None;
    }
    Some(json_object([
        ("role", JsonValue::from("assistant")),
        ("content", JsonValue::Array(blocks)),
    ]))
}

fn collect_tool_results(
    transformed: &[Message],
    start: usize,
) -> Result<(JsonValue, usize), String> {
    let mut index = start;
    let mut results = Vec::new();
    while let Some(Message::ToolResult(next)) = transformed.get(index) {
        let status = if next.is_error { "error" } else { "success" };
        results.push(json_object([(
            "toolResult",
            json_object([
                ("toolUseId", JsonValue::from(next.tool_call_id.as_str())),
                ("content", JsonValue::Array(tool_result_content(&next.content)?)),
                ("status", JsonValue::from(status)),
            ]),
        )]));
        index += 1;
    }
    Ok((
        json_object([
            ("role", JsonValue::from("user")),
            ("content", JsonValue::Array(results)),
        ]),
        index,
    ))
}

fn append_trailing_cache_point(
    result: &mut [JsonValue],
    model: &Model,
    retention: CacheRetention,
    env: Option<&ProviderEnv>,
) {
    if retention == CacheRetention::None || !supports_prompt_caching(model, env) {
        return;
    }
    let Some(last) = result.last_mut() else {
        return;
    };
    if last.get("role").and_then(JsonValue::as_str) != Some("user") {
        return;
    }
    if let Some(content) = last.get_mut("content").and_then(JsonValue::as_array_mut) {
        content.push(cache_point(retention));
    }
}

fn convert_messages(
    context: &TranscriptContext,
    model: &Model,
    retention: CacheRetention,
    options: &StreamOptions,
) -> Result<Vec<JsonValue>, String> {
    let messages: &[Message] = match context.messages.first() {
        Some(Message::System(_)) => &context.messages[1..],
        _ => &context.messages,
    };
    let transformed = transform_messages(
        messages,
        model,
        Some(&normalize_tool_call_id),
        jsrt::date::now_ms(),
    );
    let claude = is_anthropic_claude_model(model);
    let mut result: Vec<JsonValue> = Vec::new();
    let mut index = 0;
    while index < transformed.len() {
        match &transformed[index] {
            Message::User(message) => result.push(convert_user_message(message)?),
            Message::Assistant(message) => {
                result.extend(convert_assistant_message(message, claude));
            }
            Message::ToolResult(_) => {
                let (converted, next_index) = collect_tool_results(&transformed, index)?;
                result.push(converted);
                index = next_index;
                continue;
            }
            Message::System(_) => {}
        }
        index += 1;
    }
    append_trailing_cache_point(&mut result, model, retention, options.env.as_ref());
    Ok(result)
}

fn system_prompt(
    context: &TranscriptContext,
    model: &Model,
    retention: CacheRetention,
    options: &StreamOptions,
) -> Option<JsonValue> {
    let text = initial_system_message(&context.messages).map(system_message_text)?;
    if text.is_empty() {
        return None;
    }
    let mut blocks = vec![json_object([("text", JsonValue::from(text))])];
    if retention != CacheRetention::None && supports_prompt_caching(model, options.env.as_ref()) {
        blocks.push(cache_point(retention));
    }
    Some(JsonValue::Array(blocks))
}

fn build_tool_spec(tool: &Tool, strict_mode: bool) -> Result<JsonValue, String> {
    let strict = resolve_json_schema_strict_sampling(tool, strict_mode)?;
    let mut spec = JsonMap::new();
    spec.insert("name".into(), JsonValue::from(tool.name.as_str()));
    spec.insert(
        "inputSchema".into(),
        json_object([("json", json_schema_tool_parameters(tool, strict)?)]),
    );
    spec.insert(
        "description".into(),
        JsonValue::from(tool.description.as_str()),
    );
    if strict == Some(true) {
        spec.insert("strict".into(), JsonValue::from(true));
    }
    Ok(json_object([("toolSpec", JsonValue::Object(spec))]))
}

fn convert_tool_choice(choice: Option<&JsonValue>) -> Option<JsonValue> {
    let choice = choice?;
    if let Some(kind) = choice.as_str() {
        return match kind {
            "auto" => Some(json_object([("auto", JsonValue::Object(JsonMap::new()))])),
            "any" => Some(json_object([("any", JsonValue::Object(JsonMap::new()))])),
            _ => None,
        };
    }
    if let Some(obj) = choice.as_object()
        && obj.get("type").and_then(JsonValue::as_str) == Some("tool")
    {
        let name = obj.get("name").cloned().unwrap_or(JsonValue::Null);
        return Some(json_object([("tool", json_object([("name", name)]))]));
    }
    None
}

fn tool_config(
    tools: &[Tool],
    choice: Option<&JsonValue>,
    supports_strict_mode: bool,
) -> Result<Option<JsonValue>, String> {
    if tools.is_empty() || choice.and_then(JsonValue::as_str) == Some("none") {
        return Ok(None);
    }
    let mut specs = Vec::new();
    for tool in tools {
        specs.push(build_tool_spec(tool, supports_strict_mode)?);
    }
    let mut config = JsonMap::new();
    config.insert("tools".into(), JsonValue::Array(specs));
    if let Some(choice) = convert_tool_choice(choice) {
        config.insert("toolChoice".into(), choice);
    }
    Ok(Some(JsonValue::Object(config)))
}

fn is_govcloud(model: &Model, options: &BedrockOptions) -> bool {
    if configured_region(options).is_some_and(|reg| reg.to_lowercase().starts_with("us-gov-")) {
        return true;
    }
    let id = model.id.to_lowercase();
    id.starts_with("us-gov.") || id.starts_with("arn:aws-us-gov:")
}

fn adaptive_thinking_fields(model: &Model, level: &str, display: Option<&str>) -> JsonMap {
    let mut thinking = JsonMap::new();
    thinking.insert("type".into(), JsonValue::from("adaptive"));
    if let Some(display) = display {
        thinking.insert("display".into(), JsonValue::from(display));
    }
    let mut result = JsonMap::new();
    result.insert("thinking".into(), JsonValue::Object(thinking));
    result.insert(
        "output_config".into(),
        json_object([("effort", JsonValue::from(effort_for(model, level)))]),
    );
    result
}

fn budget_thinking_fields(
    options: &BedrockOptions,
    level: &str,
    display: Option<&str>,
) -> JsonMap {
    let budget = thinking_budget_for_level(level, options.thinking_budgets.as_ref());
    let mut thinking = JsonMap::new();
    thinking.insert("type".into(), JsonValue::from("enabled"));
    thinking.insert("budget_tokens".into(), JsonValue::from(budget));
    if let Some(display) = display {
        thinking.insert("display".into(), JsonValue::from(display));
    }
    let mut result = JsonMap::new();
    result.insert("thinking".into(), JsonValue::Object(thinking));
    if options.interleaved_thinking.unwrap_or(true) {
        result.insert(
            "anthropic_beta".into(),
            JsonValue::Array(vec![JsonValue::from("interleaved-thinking-2025-05-14")]),
        );
    }
    result
}

fn additional_fields(model: &Model, options: &BedrockOptions) -> Option<JsonValue> {
    let level = options.reasoning.as_deref()?;
    if !model.reasoning || !is_anthropic_claude_model(model) {
        return None;
    }
    let display = if is_govcloud(model, options) {
        None
    } else {
        Some(options.thinking_display.as_deref().unwrap_or("summarized"))
    };
    let result = if supports_adaptive_thinking(model) {
        adaptive_thinking_fields(model, level, display)
    } else {
        budget_thinking_fields(options, level, display)
    };
    Some(JsonValue::Object(result))
}

/// The `ConverseStreamCommand` input; the hook sees it with `modelId` first.
pub(super) fn command_input(
    model: &Model,
    context: &TranscriptContext,
    options: &BedrockOptions,
) -> Result<JsonMap, String> {
    let base = &options.base;
    let retention = base.cache_retention();
    let max_tokens = base
        .max_tokens
        .or(is_anthropic_claude_model(model).then_some(model.max_tokens));
    let mut inference = JsonMap::new();
    if let Some(max_tokens) = max_tokens {
        inference.insert("maxTokens".into(), JsonValue::from(max_tokens));
    }
    if let Some(temperature) = base.temperature {
        inference.insert("temperature".into(), JsonValue::from(temperature));
    }
    let mut input = JsonMap::new();
    input.insert("modelId".into(), JsonValue::from(model.id.as_str()));
    input.insert(
        "messages".into(),
        JsonValue::Array(convert_messages(context, model, retention, base)?),
    );
    if let Some(system) = system_prompt(context, model, retention, base) {
        input.insert("system".into(), system);
    }
    input.insert("inferenceConfig".into(), JsonValue::Object(inference));
    if let Some(config) = tool_config(
        &current_tools(&context.messages),
        options.tool_choice.as_ref(),
        model.compat_bool("supportsStrictMode").unwrap_or(false),
    )? {
        input.insert("toolConfig".into(), config);
    }
    if let Some(fields) = additional_fields(model, options) {
        input.insert("additionalModelRequestFields".into(), fields);
    }
    if let Some(metadata) = &options.request_metadata {
        input.insert("requestMetadata".into(), metadata.to_json());
    }
    Ok(input)
}
