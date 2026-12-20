//! `api/mistral-conversations.ts`: the native Mistral Chat Completions provider (direct
//! `fetch`, no SDK): payload and wire-key remapping, tool call id normalization to Mistral's
//! 9-character ids, the SSE reader, and stream handling.

use std::cell::RefCell;
use std::collections::HashMap;
use std::time::Duration;

use ai_types::http::{
    AbortSignal, HeaderBuilder, HeaderMap, HttpRequest, HttpResponse, Transport, cancelled,
    is_aborted, truncate_error_text,
};
use ai_types::json::short_hash;
use ai_types::options::{SimpleStreamOptions, StreamOptions, build_base_options, pi_user_agent};
use ai_types::sse::frame_boundary;
use ai_types::transcript::{self, current_tools, resolve_transcript, transform_messages};
use ai_types::types::{
    AssistantContent, AssistantMessage, AssistantMessageEvent, CacheRetention, EventSink, Mapped,
    Message, Model, OrderedMap, StopReason, SystemMessage, Tool, ToolCall, ToolResultMessage,
    TranscriptContext, UserContent, UserMessage, UserMessageContent,
};
use ai_types::{calculate_cost, clamp_thinking_level};
use jsrt::json_parse::{parse_json, parse_streaming_json};
use ultron_json::{
    JsonDecode, JsonDecodeError, JsonMap, JsonValue, expect_object, optional_field,
    stringify_exact,
};

use crate::constrained;
use crate::google_shared::{close_content_block, push_content_delta};
use crate::provider::{
    OPERATION_TIMED_OUT, ProviderError, Run, Select2Outcome, json_object, next_chunk, select_two,
};

const MISTRAL_TOOL_CALL_ID_LENGTH: usize = 9;
const MAX_MISTRAL_ERROR_BODY_CHARS: usize = 4000;

#[derive(Clone, Default)]
pub struct MistralOptions {
    pub base: StreamOptions,
    /// `"auto" | "none" | "any" | "required"` or `{type: "function", function: {name}}`.
    pub tool_choice: Option<JsonValue>,
    /// `"reasoning"`.
    pub prompt_mode: Option<String>,
    /// `"none" | "high"`.
    pub reasoning_effort: Option<String>,
}

impl JsonDecode for MistralOptions {
    fn from_json(value: &JsonValue) -> Result<Self, JsonDecodeError> {
        let object = expect_object(value)?;
        Ok(MistralOptions {
            base: StreamOptions::from_json(value)?,
            tool_choice: optional_field(object, "toolChoice")?,
            prompt_mode: optional_field(object, "promptMode")?,
            reasoning_effort: optional_field(object, "reasoningEffort")?,
        })
    }
}

/// `deriveMistralToolCallId`: 9 alphanumerics, kept when the id already is, else hashed.
pub fn derive_mistral_tool_call_id(id: &str, attempt: u32) -> String {
    let normalized: String = id.chars().filter(char::is_ascii_alphanumeric).collect();
    if attempt == 0 && normalized.len() == MISTRAL_TOOL_CALL_ID_LENGTH {
        return normalized;
    }
    let seed_base = if normalized.is_empty() { id } else { &normalized };
    let seed = if attempt == 0 {
        seed_base.to_string()
    } else {
        format!("{seed_base}:{attempt}")
    };
    short_hash(&seed)
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .take(MISTRAL_TOOL_CALL_ID_LENGTH)
        .collect()
}

/// `createMistralToolCallIdNormalizer`: stable ids, re-derived on collision.
#[derive(Default)]
struct IdNormalizer {
    ids: HashMap<String, String>,
    owners: HashMap<String, String>,
}

impl IdNormalizer {
    fn normalize(&mut self, id: &str) -> String {
        if let Some(existing) = self.ids.get(id) {
            return existing.clone();
        }
        let mut attempt = 0;
        loop {
            let candidate = derive_mistral_tool_call_id(id, attempt);
            if self.owners.get(&candidate).is_none_or(|owner| owner == id) {
                self.ids.insert(id.to_string(), candidate.clone());
                self.owners.insert(candidate.clone(), id.to_string());
                return candidate;
            }
            attempt += 1;
        }
    }
}

fn uses_prompt_caching(options: &StreamOptions) -> Option<&str> {
    if options.cache_retention == Some(CacheRetention::None) {
        return None;
    }
    options.session_id.as_deref().filter(|id| !id.is_empty())
}

fn image_url(mime_type: &str, data: &str) -> JsonValue {
    json_object([
        ("type", JsonValue::from("image_url")),
        ("imageUrl", JsonValue::from(format!("data:{mime_type};base64,{data}"))),
    ])
}

fn tool_result_text(
    text: &str,
    has_images: bool,
    supports_images: bool,
    is_error: bool,
) -> String {
    let trimmed = text.trim();
    let prefix = if is_error { "[tool error] " } else { "" };
    if !trimmed.is_empty() {
        let suffix = if has_images && !supports_images {
            "\n[tool image omitted: model does not support images]"
        } else {
            ""
        };
        return format!("{prefix}{trimmed}{suffix}");
    }
    if has_images {
        let body = if supports_images {
            "(see attached image)"
        } else {
            "(image omitted: model does not support images)"
        };
        return format!("{prefix}{body}");
    }
    format!("{prefix}(no tool output)")
}

fn convert_system_message(system: &SystemMessage, is_initial: bool) -> Option<JsonValue> {
    let text = if is_initial {
        transcript::system_message_text(system)
    } else {
        transcript::render_system_message_update(system)
    };
    (!text.is_empty()).then(|| {
        json_object([
            ("role", JsonValue::from("system")),
            ("content", JsonValue::String(text)),
        ])
    })
}

fn convert_user_block(block: &UserContent, supports_images: bool) -> Option<JsonValue> {
    match block {
        UserContent::Text(text) => Some(json_object([
            ("type", JsonValue::from("text")),
            ("text", JsonValue::String(text.text.clone())),
        ])),
        UserContent::Image(image) if supports_images => {
            Some(image_url(&image.mime_type, &image.data))
        }
        UserContent::Image(_) => None,
    }
}

fn convert_user_blocks(blocks: &[UserContent], supports_images: bool) -> Option<JsonValue> {
    let had_images = blocks
        .iter()
        .any(|block| matches!(block, UserContent::Image(_)));
    let content: Vec<JsonValue> = blocks
        .iter()
        .filter_map(|block| convert_user_block(block, supports_images))
        .collect();
    if !content.is_empty() {
        return Some(json_object([
            ("role", JsonValue::from("user")),
            ("content", JsonValue::Array(content)),
        ]));
    }
    if had_images && !supports_images {
        return Some(json_object([
            ("role", JsonValue::from("user")),
            (
                "content",
                JsonValue::from("(image omitted: model does not support images)"),
            ),
        ]));
    }
    None
}

fn convert_user_message(user: &UserMessage, supports_images: bool) -> Option<JsonValue> {
    match &user.content {
        UserMessageContent::Text(text) => Some(json_object([
            ("role", JsonValue::from("user")),
            ("content", JsonValue::String(text.clone())),
        ])),
        UserMessageContent::Blocks(blocks) => convert_user_blocks(blocks, supports_images),
    }
}

fn push_assistant_block(
    block: &AssistantContent,
    content: &mut Vec<JsonValue>,
    tool_calls: &mut Vec<JsonValue>,
) {
    match block {
        AssistantContent::Text(text) if !text.text.trim().is_empty() => {
            content.push(json_object([
                ("type", JsonValue::from("text")),
                ("text", JsonValue::String(text.text.clone())),
            ]));
        }
        AssistantContent::Thinking(thinking) if !thinking.thinking.trim().is_empty() => {
            let inner = json_object([
                ("type", JsonValue::from("text")),
                ("text", JsonValue::String(thinking.thinking.clone())),
            ]);
            content.push(json_object([
                ("type", JsonValue::from("thinking")),
                ("thinking", JsonValue::Array(vec![inner])),
            ]));
        }
        AssistantContent::ToolCall(call) => {
            let arguments = if jsrt::value::truthy(Some(&call.arguments)) {
                call.arguments.clone()
            } else {
                JsonValue::Object(JsonMap::new())
            };
            let function = json_object([
                ("name", JsonValue::String(call.name.clone())),
                ("arguments", JsonValue::String(jsrt::json::stringify(&arguments))),
            ]);
            tool_calls.push(json_object([
                ("id", JsonValue::String(call.id.clone())),
                ("type", JsonValue::from("function")),
                ("function", function),
                ("index", JsonValue::from(0)),
            ]));
        }
        _ => {}
    }
}

fn convert_assistant_message(assistant: &AssistantMessage) -> Option<JsonValue> {
    let mut content = Vec::new();
    let mut tool_calls = Vec::new();
    for block in &assistant.content {
        push_assistant_block(block, &mut content, &mut tool_calls);
    }
    if content.is_empty() && tool_calls.is_empty() {
        return None;
    }

    let mut wire = JsonMap::new();
    wire.insert("role".into(), JsonValue::from("assistant"));
    wire.insert("prefix".into(), JsonValue::Bool(false));
    if !content.is_empty() {
        wire.insert("content".into(), JsonValue::Array(content));
    }
    if !tool_calls.is_empty() {
        wire.insert("toolCalls".into(), JsonValue::Array(tool_calls));
    }
    Some(JsonValue::Object(wire))
}

fn convert_tool_result_message(tool: &ToolResultMessage, supports_images: bool) -> JsonValue {
    let text = tool.joined_text();
    let has_images = tool.has_images();
    let mut content = vec![json_object([
        ("type", JsonValue::from("text")),
        (
            "text",
            JsonValue::String(tool_result_text(
                &text,
                has_images,
                supports_images,
                tool.is_error,
            )),
        ),
    ])];
    if supports_images {
        content.extend(tool.content.iter().filter_map(|block| match block {
            UserContent::Image(image) => Some(image_url(&image.mime_type, &image.data)),
            UserContent::Text(_) => None,
        }));
    }
    json_object([
        ("role", JsonValue::from("tool")),
        ("toolCallId", JsonValue::String(tool.tool_call_id.clone())),
        ("name", JsonValue::String(tool.tool_name.clone())),
        ("content", JsonValue::Array(content)),
    ])
}

/// `toChatMessages`, in the payload's camelCase shape (`toolCalls`, `toolCallId`, `imageUrl`).
fn to_chat_messages(messages: &[Message], supports_images: bool) -> Vec<JsonValue> {
    let mut result = Vec::new();
    for (index, message) in messages.iter().enumerate() {
        let converted = match message {
            Message::System(system) => convert_system_message(system, index == 0),
            Message::User(user) => convert_user_message(user, supports_images),
            Message::Assistant(assistant) => convert_assistant_message(assistant),
            Message::ToolResult(tool) => Some(convert_tool_result_message(tool, supports_images)),
        };
        if let Some(entry) = converted {
            result.push(entry);
        }
    }
    result
}

fn to_function_tools(tools: &[Tool]) -> Result<Vec<JsonValue>, String> {
    tools
        .iter()
        .map(|tool| {
            let strict = constrained::resolve_json_schema_strict_sampling(tool, true)?;
            let parameters = constrained::json_schema_tool_parameters(tool, strict)?;
            let function = json_object([
                ("name", JsonValue::String(tool.name.clone())),
                ("description", JsonValue::String(tool.description.clone())),
                ("parameters", parameters),
                ("strict", JsonValue::Bool(strict.unwrap_or(false))),
            ]);
            Ok(json_object([
                ("type", JsonValue::from("function")),
                ("function", function),
            ]))
        })
        .collect()
}

/// `mapToolChoice`: a known string passes through, anything else names a function.
fn map_tool_choice(choice: &JsonValue) -> Option<JsonValue> {
    if !jsrt::value::truthy(Some(choice)) {
        return None;
    }
    if let Some(known @ ("auto" | "none" | "any" | "required")) = choice.as_str() {
        return Some(JsonValue::from(known));
    }
    let name = choice
        .get("function")
        .and_then(|func| func.get("name"))
        .cloned()
        .unwrap_or(JsonValue::Null);
    let mut function = JsonMap::new();
    if !name.is_null() {
        function.insert("name".into(), name);
    }
    Some(json_object([
        ("type", JsonValue::from("function")),
        ("function", JsonValue::Object(function)),
    ]))
}

/// `buildChatPayload` (camelCase payload; `onPayload` sees this shape).
pub fn build_payload(
    model: &Model,
    context: &TranscriptContext,
    messages: &[Message],
    options: &MistralOptions,
) -> Result<JsonValue, String> {
    let mut payload = JsonMap::new();
    payload.insert("model".into(), JsonValue::String(model.id.clone()));
    payload.insert("stream".into(), JsonValue::Bool(true));
    payload.insert(
        "messages".into(),
        JsonValue::Array(to_chat_messages(messages, model.supports_images())),
    );

    let tools = current_tools(&context.messages);
    if !tools.is_empty() {
        payload.insert("tools".into(), JsonValue::Array(to_function_tools(&tools)?));
    }
    if let Some(temperature) = options.base.temperature {
        payload.insert("temperature".into(), JsonValue::from(temperature));
    }
    if let Some(max_tokens) = options.base.max_tokens {
        payload.insert("maxTokens".into(), JsonValue::from(max_tokens));
    }
    if let Some(choice) = options.tool_choice.as_ref().and_then(map_tool_choice) {
        payload.insert("toolChoice".into(), choice);
    }
    if let Some(mode) = options.prompt_mode.as_ref().filter(|mode| !mode.is_empty()) {
        payload.insert("promptMode".into(), JsonValue::String(mode.clone()));
    }
    if let Some(effort) = options
        .reasoning_effort
        .as_ref()
        .filter(|effort| !effort.is_empty())
    {
        payload.insert("reasoningEffort".into(), JsonValue::String(effort.clone()));
    }
    if let Some(session) = uses_prompt_caching(&options.base) {
        payload.insert("promptCacheKey".into(), JsonValue::from(session));
    }
    Ok(JsonValue::Object(payload))
}

/// `remapMistralProperty`: the value moves to `target` (appended unless already present),
/// `source` is deleted.
fn remap(record: &mut JsonMap, source: &str, target: &str) {
    if let Some(value) = record.remove(source) {
        record.insert(target.into(), value);
    }
}

const TOP_LEVEL_WIRE_REMAPS: [(&str, &str); 12] = [
    ("topP", "top_p"),
    ("maxTokens", "max_tokens"),
    ("randomSeed", "random_seed"),
    ("responseFormat", "response_format"),
    ("toolChoice", "tool_choice"),
    ("presencePenalty", "presence_penalty"),
    ("frequencyPenalty", "frequency_penalty"),
    ("parallelToolCalls", "parallel_tool_calls"),
    ("reasoningEffort", "reasoning_effort"),
    ("promptMode", "prompt_mode"),
    ("promptCacheKey", "prompt_cache_key"),
    ("safePrompt", "safe_prompt"),
];

const CONTENT_CHUNK_WIRE_REMAPS: [(&str, &str); 6] = [
    ("imageUrl", "image_url"),
    ("documentUrl", "document_url"),
    ("documentName", "document_name"),
    ("fileId", "file_id"),
    ("referenceIds", "reference_ids"),
    ("inputAudio", "input_audio"),
];

fn remap_message_wire(message: &JsonValue) -> JsonValue {
    let mut mapped = message.as_object().cloned().unwrap_or_default();
    remap(&mut mapped, "toolCalls", "tool_calls");
    remap(&mut mapped, "toolCallId", "tool_call_id");
    if let Some(JsonValue::Array(content)) = mapped.get_mut("content") {
        for chunk in content.iter_mut().filter_map(JsonValue::as_object_mut) {
            for (source, target) in CONTENT_CHUNK_WIRE_REMAPS {
                remap(chunk, source, target);
            }
        }
    }
    JsonValue::Object(mapped)
}

/// `toMistralWirePayload`: camelCase SDK names to the snake_case wire names.
pub fn to_wire_payload(payload: &JsonValue) -> JsonValue {
    let mut wire = payload.as_object().cloned().unwrap_or_default();
    for (source, target) in TOP_LEVEL_WIRE_REMAPS {
        remap(&mut wire, source, target);
    }

    if let Some(JsonValue::Array(messages)) = payload.get("messages") {
        let converted = messages.iter().map(remap_message_wire).collect();
        wire.insert("messages".into(), JsonValue::Array(converted));
    }

    if let Some(JsonValue::Object(format)) = wire.get_mut("response_format") {
        remap(format, "jsonSchema", "json_schema");
        if let Some(JsonValue::Object(schema)) = format.get_mut("json_schema") {
            remap(schema, "schemaDefinition", "schema");
        }
    }
    JsonValue::Object(wire)
}

/// `new URL("v1/chat/completions", base + "/")`: the base path keeps one trailing slash;
/// query and fragment drop.
fn chat_url(base_url: &str) -> String {
    let base = base_url.split(['?', '#']).next().unwrap_or_default();
    let (origin, path) = match base.find("://").map(|pos| pos + 3) {
        Some(start) => match base[start..].find('/') {
            Some(slash) => base.split_at(start + slash),
            None => (base, ""),
        },
        None => (base, ""),
    };
    format!("{origin}{}/v1/chat/completions", path.trim_end_matches('/'))
}

/// A failed request or stream: the `MistralHttpError` fields, or a plain error message.
struct MistralError {
    message: String,
    status: Option<u16>,
    body: Option<String>,
}

impl ProviderError for MistralError {
    fn plain(message: String) -> Self {
        MistralError::plain(message)
    }
}

impl MistralError {
    fn plain(message: impl Into<String>) -> Self {
        MistralError {
            message: message.into(),
            status: None,
            body: None,
        }
    }

    /// `formatMistralError`.
    fn format(&self) -> String {
        let body = self
            .body
            .as_deref()
            .map(str::trim)
            .filter(|text| !text.is_empty());
        match (self.status, body) {
            (Some(status), Some(body)) => format!(
                "Mistral API error ({status}): {}",
                truncate_error_text(body, MAX_MISTRAL_ERROR_BODY_CHARS)
            ),
            (Some(status), None) => format!("Mistral API error ({status}): {}", self.message),
            _ => self.message.clone(),
        }
    }
}

/// The request's limit without `timeoutMs`.
const DEFAULT_TIMEOUT_MS: u64 = 60_000;

/// Stream one Mistral response; failures end with an `error` event.
pub async fn stream(
    model: &Model,
    context: &TranscriptContext,
    options: &MistralOptions,
    transport: &dyn Transport,
    sink: &mut EventSink<'_>,
) -> AssistantMessage {
    let context = resolve_transcript(
        context,
        model
            .compat_bool("supportsMidConvoSystemMessages")
            .unwrap_or(false),
    );
    let state = MistralStream {
        current: None,
        tools: OrderedMap::new(),
    };
    let mut run = Run::new(
        AssistantMessage::pending(model, jsrt::date::now_ms()),
        sink,
        state,
    );
    let result = drive(&mut run, model, &context, options, transport).await;
    run.end(result.map_err(|error| error.format()), options.base.signal())
}

fn build_request_headers(model: &Model, base: &StreamOptions, api_key: &str) -> HeaderMap {
    let mut headers = HeaderBuilder::default();
    headers.set("User-Agent", pi_user_agent());
    headers.set("accept", "text/event-stream");
    headers.set("authorization", format!("Bearer {api_key}"));
    headers.set("content-type", "application/json");
    headers.extend_set(model.headers.iter().flatten());
    headers.extend(base.headers.iter().flatten());

    let explicit_affinity = model
        .headers
        .iter()
        .flatten()
        .any(|(key, _)| key.eq_ignore_ascii_case("x-affinity"))
        || base
            .headers
            .iter()
            .flatten()
            .any(|(key, _)| key.eq_ignore_ascii_case("x-affinity"));
    if let Some(session) = uses_prompt_caching(base).filter(|_| !explicit_affinity) {
        headers.set("x-affinity", session);
    }
    headers.build()
}

async fn send_and_stream(
    run: &mut Run<'_, '_, MistralStream>,
    model: &Model,
    request: HttpRequest,
    signal: Option<&AbortSignal>,
    transport: &dyn Transport,
) -> Result<(), MistralError> {
    let sent = match select_two(transport.send(request), cancelled(signal)).await {
        Select2Outcome::First(sent) => sent,
        Select2Outcome::Second(()) => return Err(MistralError::aborted()),
    };
    let mut response = sent.map_err(|_| MistralError::plain("fetch failed"))?;
    if !(200..300).contains(&response.status) {
        let mut bytes = Vec::new();
        while let Ok(Some(chunk)) = response.body.next_chunk().await {
            bytes.extend_from_slice(&chunk);
        }
        return Err(MistralError {
            message: format!("Request failed with status {}", response.status),
            status: Some(response.status),
            body: Some(String::from_utf8_lossy(&bytes).into_owned()),
        });
    }
    run.start();
    read_mistral_events(&mut response, signal.cloned(), |event| {
        run.handle(event, model)
    })
    .await
}

async fn drive(
    run: &mut Run<'_, '_, MistralStream>,
    model: &Model,
    context: &TranscriptContext,
    options: &MistralOptions,
    transport: &dyn Transport,
) -> Result<(), MistralError> {
    let base = &options.base;
    let signal = base.signal();
    let api_key = base
        .api_key
        .clone()
        .filter(|key| !key.is_empty())
        .ok_or_else(|| {
            MistralError::plain(format!("No API key for provider: {}", model.provider))
        })?;

    let messages = {
        let normalizer = RefCell::new(IdNormalizer::default());
        let normalize = |id: &str, _: &AssistantMessage| normalizer.borrow_mut().normalize(id);
        transform_messages(&context.messages, model, Some(&normalize), run.output.timestamp)
    };
    let mut payload =
        build_payload(model, context, &messages, options).map_err(MistralError::plain)?;
    if let Some(next) = base.on_payload.as_ref().and_then(|hook| hook(&payload, model)) {
        payload = next;
    }

    let request = HttpRequest {
        method: "POST".into(),
        url: chat_url(&model.base_url),
        headers: build_request_headers(model, base, &api_key),
        body: stringify_exact(&to_wire_payload(&payload)),
    };
    let limit = Duration::from_millis(base.timeout_ms.unwrap_or(DEFAULT_TIMEOUT_MS));
    match ultron_async::timeout(
        limit,
        send_and_stream(run, model, request, signal, transport),
    )
    .await
    {
        Ok(result) => result?,
        Err(_) => return Err(MistralError::plain(OPERATION_TIMED_OUT)),
    }

    run.finish();
    run.stopped(signal, "Mistral stream ended without a finish reason")
        .map_err(MistralError::plain)
}

/// `findMistralEventBoundary`: the earliest blank-line separator in any newline convention.
const EVENT_SEPARATORS: [&str; 8] = [
    "\r\n\r\n", "\r\n\r", "\r\n\n", "\r\r\n", "\n\r\n", "\r\r", "\n\r", "\n\n",
];

enum Parsed {
    Event(JsonValue),
    Done,
    Skip,
}

/// `parseMistralEvent`: the joined `data:` lines; `[DONE]` ends the stream; anything else
/// must have `choices`.
fn parse_event(raw: &str) -> Result<Parsed, MistralError> {
    let data = raw
        .replace("\r\n", "\n")
        .replace('\r', "\n")
        .split('\n')
        .filter_map(|line| line.strip_prefix("data:").map(str::trim_start))
        .collect::<Vec<_>>()
        .join("\n");
    let data = data.trim();
    if data.is_empty() {
        return Ok(Parsed::Skip);
    }
    if data == "[DONE]" {
        return Ok(Parsed::Done);
    }
    let parsed = parse_json(data).map_err(|err| MistralError::plain(err.to_string()))?;
    if !parsed.get("choices").is_some_and(JsonValue::is_array) {
        return Err(MistralError::plain("Invalid Mistral streaming event"));
    }
    Ok(Parsed::Event(parsed))
}

fn flush_utf8(bytes: &mut Vec<u8>, buffer: &mut String, done: bool) {
    let valid = match std::str::from_utf8(bytes) {
        Ok(text) => text.len(),
        Err(error) if !done && error.error_len().is_none() => error.valid_up_to(),
        Err(_) => bytes.len(),
    };
    buffer.push_str(&String::from_utf8_lossy(&bytes[..valid]));
    bytes.drain(..valid);
}

fn drain_mistral_frames(
    buffer: &mut String,
    handle: &mut impl FnMut(&JsonValue),
) -> Result<bool, MistralError> {
    while let Some((offset, sep_len)) = frame_boundary(buffer.as_bytes(), &EVENT_SEPARATORS) {
        let raw = buffer[..offset].to_string();
        buffer.drain(..offset + sep_len);
        match parse_event(&raw)? {
            Parsed::Done => return Ok(true),
            Parsed::Event(event) => handle(&event),
            Parsed::Skip => {}
        }
    }
    Ok(false)
}

/// `readMistralEvents`: events of one read are all handled before the next abort check.
async fn read_mistral_events(
    response: &mut HttpResponse,
    signal: Option<AbortSignal>,
    mut handle: impl FnMut(&JsonValue),
) -> Result<(), MistralError> {
    let signal = signal.as_ref();
    let mut bytes: Vec<u8> = Vec::new();
    let mut buffer = String::new();
    loop {
        let chunk = next_chunk::<MistralError>(response.body.as_mut(), signal).await?;
        if is_aborted(signal) {
            return Err(MistralError::aborted());
        }
        let done = chunk.is_none();
        bytes.extend(chunk.into_iter().flatten());
        flush_utf8(&mut bytes, &mut buffer, done);
        if drain_mistral_frames(&mut buffer, &mut handle)? {
            return Ok(());
        }
        if done {
            break;
        }
    }
    if !buffer.trim().is_empty()
        && let Parsed::Event(event) = parse_event(&buffer)?
    {
        handle(&event);
    }
    Ok(())
}

fn cached_prompt_tokens(usage: &JsonValue, prompt_tokens: u64) -> u64 {
    let nested = |outer: &str, inner: &str| {
        usage
            .get(outer)
            .and_then(|obj| obj.get(inner))
            .filter(|val| !val.is_null())
    };
    let raw = nested("promptTokensDetails", "cachedTokens")
        .or_else(|| nested("prompt_tokens_details", "cached_tokens"))
        .or_else(|| nested("promptTokenDetails", "cachedTokens"))
        .or_else(|| nested("prompt_token_details", "cached_tokens"))
        .or_else(|| usage.get("numCachedTokens").filter(|val| !val.is_null()))
        .or_else(|| usage.get("num_cached_tokens").filter(|val| !val.is_null()));
    let cached = raw.and_then(JsonValue::as_f64).unwrap_or(0.0).max(0.0) as u64;
    prompt_tokens.min(cached)
}

fn map_stop_reason(reason: &str) -> (StopReason, Option<String>) {
    match reason {
        "stop" => (StopReason::Stop, None),
        "length" | "model_length" => (StopReason::Length, None),
        "tool_calls" => (StopReason::ToolUse, None),
        other => (
            StopReason::Error,
            Some(format!("Provider stopped with: {other}")),
        ),
    }
}

fn extract_thinking_text(item: &JsonValue) -> String {
    item.get("thinking")
        .and_then(JsonValue::as_array)
        .into_iter()
        .flatten()
        .filter_map(|part| part.get("text").and_then(JsonValue::as_str))
        .collect()
}

struct MistralStream {
    current: Option<usize>,
    /// Tool blocks by stream key (`index`, else id) with their accumulated argument text.
    tools: OrderedMap<String, (usize, String)>,
}

impl Run<'_, '_, MistralStream> {
    fn close_block(&mut self) {
        let index = self.state.current.take();
        close_content_block(self, index);
    }

    fn push_text(&mut self, delta: &str, thinking: bool) {
        push_content_delta(self, |state| &mut state.current, delta, thinking, None);
    }

    fn apply_usage(&mut self, chunk: &JsonValue, model: &Model) {
        let Some(usage) = chunk
            .get("usage")
            .filter(|val| jsrt::value::truthy(Some(val)))
        else {
            return;
        };
        let count = |key: &str| usage.get(key).and_then(JsonValue::as_u64).unwrap_or(0);
        let prompt = count("prompt_tokens");
        let cached = cached_prompt_tokens(usage, prompt);

        let out = &mut self.output.usage;
        out.input = prompt - cached;
        out.output = count("completion_tokens");
        out.cache_read = cached;
        out.cache_write = 0;
        out.total_tokens = match count("total_tokens") {
            0 => out.input + out.output + out.cache_read,
            total => total,
        };
        calculate_cost(model, &mut self.output.usage);
    }

    fn apply_finish_reason(&mut self, choice: &JsonValue) {
        let Some(reason) = choice
            .get("finish_reason")
            .and_then(JsonValue::as_str)
            .filter(|raw| !raw.is_empty())
        else {
            return;
        };
        self.output.raw_stop_reason = Some(reason.to_string());
        let (stop, error) = map_stop_reason(reason);
        self.output.stop_reason = stop;
        if error.is_some() {
            self.output.error_message = error;
        }
    }

    fn apply_delta_item(&mut self, item: &JsonValue) {
        if let JsonValue::String(text) = item {
            self.push_text(text, false);
            return;
        }
        let kind = item.get("type").and_then(JsonValue::as_str);
        if kind == Some("thinking") {
            let text = extract_thinking_text(item);
            if !text.is_empty() {
                self.push_text(&text, true);
            }
            return;
        }
        if kind == Some("text") {
            let text = item.get("text").and_then(JsonValue::as_str).unwrap_or_default();
            self.push_text(text, false);
        }
    }

    fn apply_delta_content(&mut self, delta: &JsonValue) {
        let items = match delta.get("content") {
            Some(JsonValue::String(text)) => vec![JsonValue::String(text.clone())],
            Some(JsonValue::Array(items)) => items.clone(),
            _ => Vec::new(),
        };
        for item in &items {
            self.apply_delta_item(item);
        }
    }

    fn ensure_tool_call_started(&mut self, call: &JsonValue, call_id: String, key: &str) {
        if self.state.tools.contains_key(&key.to_string()) {
            return;
        }
        let name = call
            .get("function")
            .and_then(|func| func.get("name"))
            .and_then(JsonValue::as_str)
            .unwrap_or_default();
        let index = self.output.content.len();
        self.output.content.push(AssistantContent::ToolCall(ToolCall {
            id: call_id,
            name: name.to_string(),
            arguments: JsonValue::Object(JsonMap::new()),
            thought_signature: None,
            namespace: None,
        }));
        self.state.tools.insert(key.to_string(), (index, String::new()));
        self.emit(|partial| AssistantMessageEvent::ToolCallStart {
            content_index: index,
            partial,
        });
    }

    fn apply_delta_tool_call(&mut self, call: &JsonValue) {
        self.close_block();
        let stream_index = call.get("index").and_then(JsonValue::as_i64);
        let call_id = match call.get("id").and_then(JsonValue::as_str) {
            Some(id) if !id.is_empty() && id != "null" => id.to_string(),
            _ => derive_mistral_tool_call_id(
                &format!("toolcall:{}", stream_index.unwrap_or(0)),
                0,
            ),
        };
        let key = match stream_index {
            Some(idx) => format!("index:{idx}"),
            None => format!("id:{call_id}"),
        };
        self.ensure_tool_call_started(call, call_id, &key);

        let args_delta = match call.get("function").and_then(|func| func.get("arguments")) {
            Some(JsonValue::String(text)) => text.clone(),
            Some(other) if jsrt::value::truthy(Some(other)) => jsrt::json::stringify(other),
            _ => "{}".to_string(),
        };
        let Some((index, partial_args)) = self.state.tools.get_mut(&key) else {
            return;
        };
        let index = *index;
        partial_args.push_str(&args_delta);
        let arguments = parse_streaming_json(partial_args);
        if let AssistantContent::ToolCall(block) = &mut self.output.content[index] {
            block.arguments = arguments;
        }
        self.emit(|partial| AssistantMessageEvent::ToolCallDelta {
            content_index: index,
            delta: args_delta,
            partial,
        });
    }

    fn handle(&mut self, chunk: &JsonValue, model: &Model) {
        if self.output.response_id.is_none()
            && let Some(id) = chunk
                .get("id")
                .and_then(JsonValue::as_str)
                .filter(|raw| !raw.is_empty())
        {
            self.output.response_id = Some(id.to_string());
        }
        self.apply_usage(chunk, model);
        let Some(choice) = chunk.get("choices").and_then(|list| list.get_index(0)) else {
            return;
        };
        self.apply_finish_reason(choice);
        let delta = choice.get("delta").cloned().unwrap_or(JsonValue::Null);
        self.apply_delta_content(&delta);
        for call in delta
            .get("tool_calls")
            .and_then(JsonValue::as_array)
            .into_iter()
            .flatten()
        {
            self.apply_delta_tool_call(call);
        }
    }

    fn finish(&mut self) {
        self.close_block();
        let tools: Vec<(usize, String)> = self.state.tools.values().cloned().collect();
        for (index, partial_args) in tools {
            let AssistantContent::ToolCall(block) = &mut self.output.content[index] else {
                continue;
            };
            block.arguments = parse_streaming_json(&partial_args);
            let tool_call = block.clone();
            self.emit(|partial| AssistantMessageEvent::ToolCallEnd {
                content_index: index,
                tool_call,
                partial,
            });
        }
    }
}

fn uses_reasoning_effort(model: &Model) -> bool {
    model.id == "mistral-small-2603"
        || model.id == "mistral-small-latest"
        || model.id.starts_with("mistral-medium-")
        || model.id == "zai-glm-5-2"
}

/// `streamSimple`: `promptMode: "reasoning"` or a `reasoningEffort`, depending on the model
/// family.
pub async fn stream_simple(
    model: &Model,
    context: &TranscriptContext,
    options: &SimpleStreamOptions,
    transport: &dyn Transport,
    sink: &mut EventSink<'_>,
) -> Result<AssistantMessage, String> {
    if options.base.api_key.as_deref().is_none_or(str::is_empty) {
        return Err(format!("No API key for provider: {}", model.provider));
    }
    let reasoning = options
        .reasoning
        .as_deref()
        .filter(|level| !level.is_empty())
        .map(|level| clamp_thinking_level(model, level))
        .filter(|level| *level != "off");
    let effort_model = uses_reasoning_effort(model);
    let mistral = MistralOptions {
        base: build_base_options(model, context, options),
        tool_choice: options.tool_choice.clone().map(JsonValue::String),
        prompt_mode: reasoning
            .filter(|_| !effort_model)
            .map(|_| "reasoning".to_string()),
        reasoning_effort: reasoning.filter(|_| effort_model).map(|level| {
            match model.thinking_level(level) {
                Mapped::Value(value) => value.to_string(),
                _ => "high".to_string(),
            }
        }),
    };
    Ok(stream(model, context, &mistral, transport, sink).await)
}
