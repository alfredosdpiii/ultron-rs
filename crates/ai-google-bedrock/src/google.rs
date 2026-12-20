//! `api/google-generative-ai.ts`: the Gemini API provider. Upstream drives the `@google/genai`
//! SDK; this port builds the SDK's request parameters, serializes them as the SDK does
//! (`models/{id}:streamGenerateContent?alt=sse`), and parses the SDK's SSE framing.

use std::sync::atomic::{AtomicU64, Ordering};

use ai_types::env::ProviderEnv;
use ai_types::http::{
    AbortSignal, Failure, HeaderBuilder, HeaderMap, HttpRequest, HttpResponse, RetryOptions,
    Transport, cancelled, format_provider_error, is_aborted,
};
use ai_types::options::{
    SimpleStreamOptions, StreamOptions, ThinkingBudgets, build_base_options, pi_user_agent,
};
use ai_types::sse::frame_boundary;
use ai_types::transcript;
use ai_types::types::{
    AssistantContent, AssistantMessage, AssistantMessageEvent, EventSink, Model, StopReason, Tool,
    ToolCall, TranscriptContext, Usage,
};
use ai_types::{calculate_cost, clamp_thinking_level};
use jsrt::json_parse::parse_json;
use ultron_json::{
    JsonDecode, JsonDecodeError, JsonMap, JsonValue, expect_object, optional_field, parse,
    require_field, stringify_exact,
};

use crate::google_shared::{
    self, close_content_block, contents_to_wire, convert_messages, convert_tools, map_stop_reason,
    push_content_delta,
};
use crate::provider::{
    ProviderError, REQUEST_ABORTED, REQUEST_WAS_ABORTED, Run, Select2Outcome, UNKNOWN_ERROR,
    json_object, next_chunk, retry, select_two,
};

#[derive(Clone, Debug, Default)]
pub struct GoogleThinking {
    pub enabled: bool,
    /// `-1` for dynamic, `0` to disable.
    pub budget_tokens: Option<i64>,
    /// `MINIMAL | LOW | MEDIUM | HIGH`.
    pub level: Option<String>,
}

impl JsonDecode for GoogleThinking {
    fn from_json(value: &JsonValue) -> Result<Self, JsonDecodeError> {
        let object = expect_object(value)?;
        Ok(GoogleThinking {
            enabled: require_field(object, "enabled")?,
            budget_tokens: optional_field(object, "budgetTokens")?,
            level: optional_field(object, "level")?,
        })
    }
}

#[derive(Clone, Default)]
pub struct GoogleOptions {
    pub base: StreamOptions,
    /// `"auto" | "none" | "any"`.
    pub tool_choice: Option<String>,
    pub thinking: Option<GoogleThinking>,
}

impl JsonDecode for GoogleOptions {
    fn from_json(value: &JsonValue) -> Result<Self, JsonDecodeError> {
        let object = expect_object(value)?;
        Ok(GoogleOptions {
            base: StreamOptions::from_json(value)?,
            tool_choice: optional_field(object, "toolChoice")?,
            thinking: optional_field(object, "thinking")?,
        })
    }
}

/// Upstream's module-level counters for generated tool call ids, one per provider module.
static GEMINI_TOOL_CALLS: AtomicU64 = AtomicU64::new(0);
static VERTEX_TOOL_CALLS: AtomicU64 = AtomicU64::new(0);

const DEFAULT_BASE_URL: &str = "https://generativelanguage.googleapis.com/v1beta";

fn insert_tool_config(
    config: &mut JsonMap,
    tools: &[Tool],
    tool_choice: Option<&str>,
    strict: bool,
) -> Result<(), String> {
    let mode = if tools.is_empty() {
        None
    } else {
        google_shared::resolve_google_function_calling_mode(tools, tool_choice, strict)?
    };
    if let Some(declarations) = convert_tools(tools, false, strict)? {
        config.insert("tools".into(), declarations);
    }
    if let Some(mode) = mode {
        config.insert(
            "toolConfig".into(),
            json_object([(
                "functionCallingConfig",
                json_object([("mode", JsonValue::from(mode))]),
            )]),
        );
    }
    Ok(())
}

fn insert_thinking_config(
    config: &mut JsonMap,
    model: &Model,
    thinking: Option<&GoogleThinking>,
) -> Result<(), String> {
    let Some(thinking) = thinking.filter(|_| model.reasoning) else {
        return Ok(());
    };
    if !thinking.enabled {
        config.insert(
            "thinkingConfig".into(),
            google_shared::disabled_google_thinking_config(model)?,
        );
        return Ok(());
    }

    let mut thinking_config = JsonMap::new();
    thinking_config.insert("includeThoughts".into(), JsonValue::Bool(true));
    if let Some(level) = &thinking.level {
        thinking_config.insert("thinkingLevel".into(), JsonValue::String(level.clone()));
    } else if let Some(budget) = thinking.budget_tokens {
        thinking_config.insert("thinkingBudget".into(), JsonValue::from(budget));
    }
    config.insert("thinkingConfig".into(), JsonValue::Object(thinking_config));
    Ok(())
}

/// The SDK's `GenerateContentParameters` (`{model, contents, config}`) for this request;
/// `onPayload` sees this shape.
pub fn build_params(
    model: &Model,
    context: &TranscriptContext,
    options: &GoogleOptions,
    now: i64,
) -> Result<JsonValue, String> {
    let contents = convert_messages(model, context, now);
    let tools = transcript::current_tools(&context.messages);
    let mut config = JsonMap::new();

    if let Some(temperature) = options.base.temperature {
        config.insert("temperature".into(), JsonValue::from(temperature));
    }
    if let Some(max_tokens) = options.base.max_tokens {
        config.insert("maxOutputTokens".into(), JsonValue::from(max_tokens));
    }

    let strict = google_shared::supports_google_strict_tool_sampling(&model.id);
    let system = transcript::initial_system_message(&context.messages)
        .map_or_else(String::new, transcript::system_message_text);
    if !system.is_empty() {
        config.insert("systemInstruction".into(), JsonValue::String(system));
    }

    insert_tool_config(&mut config, &tools, options.tool_choice.as_deref(), strict)?;
    insert_thinking_config(&mut config, model, options.thinking.as_ref())?;
    if is_aborted(options.base.signal()) {
        return Err(REQUEST_ABORTED.into());
    }

    Ok(json_object([
        ("model", JsonValue::String(model.id.clone())),
        ("contents", JsonValue::Array(contents)),
        ("config", JsonValue::Object(config)),
    ]))
}

const GENERATION_CONFIG_KEYS: [&str; 14] = [
    "temperature",
    "topP",
    "topK",
    "candidateCount",
    "maxOutputTokens",
    "stopSequences",
    "responseLogprobs",
    "logprobs",
    "presencePenalty",
    "frequencyPenalty",
    "seed",
    "responseMimeType",
    "responseJsonSchema",
    "thinkingConfig",
];

/// The SDK's `generateContentParametersToMldev` (or `...ToVertex`): request body fields in the
/// SDK's key order.
pub fn params_to_wire(params: &JsonValue, vertex: bool) -> JsonValue {
    let config = params
        .get("config")
        .and_then(JsonValue::as_object)
        .cloned()
        .unwrap_or_default();
    let mut body = JsonMap::new();

    if let Some(JsonValue::Array(contents)) = params.get("contents") {
        body.insert(
            "contents".into(),
            JsonValue::Array(contents_to_wire(contents, vertex)),
        );
    }

    if let Some(system) = config.get("systemInstruction") {
        let content = match system {
            JsonValue::String(text) => {
                let text_part = json_object([("text", JsonValue::String(text.clone()))]);
                json_object([
                    ("parts", JsonValue::Array(vec![text_part])),
                    ("role", JsonValue::from("user")),
                ])
            }
            other => other.clone(),
        };
        body.insert("systemInstruction".into(), content);
    }

    for key in ["safetySettings", "tools", "toolConfig", "cachedContent"] {
        if let Some(value) = config.get(key).filter(|val| !val.is_null()) {
            body.insert(key.into(), value.clone());
        }
    }

    let generation: JsonMap = GENERATION_CONFIG_KEYS
        .iter()
        .filter_map(|key| {
            config
                .get(key)
                .filter(|val| !val.is_null())
                .map(|val| ((*key).to_string(), val.clone()))
        })
        .collect();
    body.insert("generationConfig".into(), JsonValue::Object(generation));
    JsonValue::Object(body)
}

/// The SDK's `tModel`.
fn model_path(id: &str, vertex: bool) -> String {
    if !vertex {
        return if id.starts_with("models/") || id.starts_with("tunedModels/") {
            id.to_string()
        } else {
            format!("models/{id}")
        };
    }
    if id.starts_with("publishers/") || id.starts_with("projects/") || id.starts_with("models/") {
        id.to_string()
    } else if let Some((publisher, name)) = id.split_once('/') {
        format!(
            "publishers/{publisher}/models/{}",
            name.split('/').next().unwrap_or_default()
        )
    } else {
        format!("publishers/google/models/{id}")
    }
}

/// Where and how a Google request goes: the versioned base URL, the credential, the Vertex
/// resource path (`projects/<p>/locations/<l>`, when the SDK prepends it), and which SDK
/// transform applies.
pub(crate) struct Endpoint {
    pub base: String,
    pub auth: EndpointAuth,
    pub resource: Option<String>,
    pub vertex: bool,
}

/// An API key header, or Google application default credentials resolved when sent.
pub(crate) enum EndpointAuth {
    ApiKey(String),
    Google(Option<ProviderEnv>),
}

/// Stream one Gemini API response; failures end with an `error` event.
pub async fn stream(
    model: &Model,
    context: &TranscriptContext,
    options: &GoogleOptions,
    transport: &dyn Transport,
    sink: &mut EventSink<'_>,
) -> AssistantMessage {
    let endpoint = match options.base.api_key.as_ref().filter(|key| !key.is_empty()) {
        Some(key) => Ok(Endpoint {
            base: if model.base_url.is_empty() {
                DEFAULT_BASE_URL.into()
            } else {
                model.base_url.trim_end_matches('/').into()
            },
            auth: EndpointAuth::ApiKey(key.clone()),
            resource: None,
            vertex: false,
        }),
        None => Err(format!("No API key for provider: {}", model.provider)),
    };
    stream_endpoint(model, context, options, endpoint, "Google", transport, sink).await
}

/// The stream shared by the Gemini API and Vertex providers; `label` names the provider in the
/// no-finish error.
pub(crate) async fn stream_endpoint(
    model: &Model,
    context: &TranscriptContext,
    options: &GoogleOptions,
    endpoint: Result<Endpoint, String>,
    label: &str,
    transport: &dyn Transport,
    sink: &mut EventSink<'_>,
) -> AssistantMessage {
    let context = transcript::collapse_system_messages(context);
    let state = GoogleStream {
        current: None,
        tool_calls: if label == "Google Vertex" {
            &VERTEX_TOOL_CALLS
        } else {
            &GEMINI_TOOL_CALLS
        },
    };
    let mut run = Run::new(
        AssistantMessage::pending(model, jsrt::date::now_ms()),
        sink,
        state,
    );
    let result = drive(&mut run, model, &context, options, endpoint, label, transport).await;
    run.end(
        result.map_err(|failure| format_provider_error(&failure, None)),
        options.base.signal(),
    )
}

async fn build_headers(
    model: &Model,
    base: &StreamOptions,
    endpoint: &Endpoint,
    transport: &dyn Transport,
) -> Result<HeaderMap, Failure> {
    let mut builder = HeaderBuilder::default();
    builder.set("Content-Type", "application/json");
    if let EndpointAuth::ApiKey(key) = &endpoint.auth {
        builder.set("x-goog-api-key", key.clone());
    }
    builder.set("User-Agent", pi_user_agent());
    builder.extend_set(model.headers.iter().flatten());
    for (name, value) in base.headers.iter().flatten() {
        if let Some(value) = value {
            builder.set(name, value.clone());
        }
    }

    let mut headers = builder.build();
    if let EndpointAuth::Google(env) = &endpoint.auth {
        let auth = match select_two(
            crate::google_auth::request_headers(env.as_ref(), transport),
            cancelled(base.signal()),
        )
        .await
        {
            Select2Outcome::First(result) => result.map_err(Failure::plain)?,
            Select2Outcome::Second(()) => return Err(Failure::plain(REQUEST_ABORTED)),
        };
        headers
            .entry("authorization".into())
            .or_insert(auth.authorization);
        if let Some(project) = auth.user_project {
            headers.entry("x-goog-user-project".into()).or_insert(project);
        }
    }
    Ok(headers)
}

fn build_request(
    model: &Model,
    endpoint: &Endpoint,
    params: &JsonValue,
    headers: HeaderMap,
) -> HttpRequest {
    let id = params
        .get("model")
        .and_then(JsonValue::as_str)
        .unwrap_or(&model.id)
        .to_string();
    let resource = endpoint
        .resource
        .as_ref()
        .filter(|_| !id.starts_with("projects/"))
        .map_or_else(String::new, |prefix| format!("{prefix}/"));
    HttpRequest {
        method: "POST".into(),
        url: format!(
            "{}/{}{}:streamGenerateContent?alt=sse",
            endpoint.base,
            resource,
            model_path(&id, endpoint.vertex)
        ),
        headers,
        body: stringify_exact(&params_to_wire(params, endpoint.vertex)),
    }
}

fn check_stop_reason(
    run: &Run<'_, '_, GoogleStream>,
    signal: Option<&AbortSignal>,
    label: &str,
) -> Result<(), Failure> {
    if is_aborted(signal) {
        return Err(Failure::plain(REQUEST_WAS_ABORTED));
    }
    match run.output.stop_reason {
        StopReason::Pending => Err(Failure::plain(format!(
            "{label} stream ended without a finish reason"
        ))),
        StopReason::Aborted | StopReason::Error => {
            Err(Failure::plain(match &run.output.raw_stop_reason {
                Some(raw) => format!("Provider stopped with: {raw}"),
                None => UNKNOWN_ERROR.into(),
            }))
        }
        _ => Ok(()),
    }
}

async fn drive(
    run: &mut Run<'_, '_, GoogleStream>,
    model: &Model,
    context: &TranscriptContext,
    options: &GoogleOptions,
    endpoint: Result<Endpoint, String>,
    label: &str,
    transport: &dyn Transport,
) -> Result<(), Failure> {
    let base = &options.base;
    let signal = base.signal();
    let endpoint = endpoint.map_err(Failure::plain)?;
    let mut params =
        build_params(model, context, options, run.output.timestamp).map_err(Failure::plain)?;
    if let Some(next) = base.on_payload.as_ref().and_then(|hook| hook(&params, model)) {
        params = next;
    }

    let headers = build_headers(model, base, &endpoint, transport).await?;
    let request = build_request(model, &endpoint, &params, headers);
    let mut response = send_with_google_retry(transport, &request, base.retry(), signal).await?;
    run.start();
    read_google_stream(&mut response, signal, |chunk| run.handle(chunk, model)).await?;
    run.close_block();
    check_stop_reason(run, signal, label)
}

/// `throwErrorIfNotOK`: the SDK's `ApiError` carries the JSON body (or a synthesized one) as
/// its message, a status, and no headers.
async fn send_once(
    transport: &dyn Transport,
    request: &HttpRequest,
    signal: Option<&AbortSignal>,
) -> Result<HttpResponse, Failure> {
    let sent = match select_two(transport.send(request.clone()), cancelled(signal)).await {
        Select2Outcome::First(sent) => sent,
        Select2Outcome::Second(()) => return Err(Failure::aborted()),
    };
    let mut response = sent.map_err(|_| Failure::plain("fetch failed"))?;
    if (200..300).contains(&response.status) {
        return Ok(response);
    }

    let mut bytes = Vec::new();
    while let Ok(Some(chunk)) = response.body.next_chunk().await {
        bytes.extend_from_slice(&chunk);
    }
    let text = String::from_utf8_lossy(&bytes).into_owned();
    let is_json = response
        .headers
        .get("content-type")
        .is_some_and(|content_type| content_type.contains("application/json"));

    let status = response.status;
    let body = if is_json {
        parse_json(&text).map_err(|err| Failure::plain(err.to_string()))?
    } else {
        json_object([(
            "error",
            json_object([
                ("message", JsonValue::String(text)),
                ("code", JsonValue::from(u32::from(status))),
                ("status", JsonValue::from("")),
            ]),
        )])
    };

    Err(Failure {
        status: (400..600).contains(&status).then_some(status),
        api: (400..600).contains(&status),
        ..Failure::plain(jsrt::json::stringify(&body))
    })
}

/// `retryGoogleRequest`: the shared provider retry policy, but the SDK error has no headers,
/// so only the status decides and the delay is always the exponential backoff.
async fn send_with_google_retry(
    transport: &dyn Transport,
    request: &HttpRequest,
    retry_options: RetryOptions,
    signal: Option<&AbortSignal>,
) -> Result<HttpResponse, Failure> {
    let max_retries = retry_options.max_retries.unwrap_or(0);
    retry(
        signal,
        || Failure::plain(REQUEST_ABORTED),
        |_| send_once(transport, request, signal),
        |failure, retry_index| {
            if is_aborted(signal) {
                return Err(Failure::plain(REQUEST_ABORTED));
            }
            let retryable = failure
                .status
                .is_some_and(|code| matches!(code, 408 | 409 | 429) || code >= 500);
            if retry_index >= max_retries || !failure.api || !retryable {
                return Err(failure);
            }
            Ok((0.5 * 2f64.powi(retry_index as i32)).min(8.0) * 1000.0)
        },
    )
    .await
}

fn check_chunk_error(chunk: &[u8]) -> Result<(), Failure> {
    let Some(JsonValue::Object(object)) = std::str::from_utf8(chunk)
        .ok()
        .and_then(|text| parse(text).ok())
    else {
        return Ok(());
    };
    let Some(error) = object.get("error") else {
        return Ok(());
    };
    let code = error.get("code").and_then(JsonValue::as_f64).unwrap_or(0.0);
    if !(400.0..600.0).contains(&code) {
        return Ok(());
    }

    let status = error.get("status").map_or("undefined".to_string(), |val| match val {
        JsonValue::String(text) => text.clone(),
        other => jsrt::json::stringify(other),
    });
    Err(Failure {
        status: Some(code as u16),
        api: true,
        ..Failure::plain(format!(
            "got status: {status}. {}",
            jsrt::json::stringify(&JsonValue::Object(object))
        ))
    })
}

fn drain_sse_frames(
    buffer: &mut Vec<u8>,
    handle: &mut impl FnMut(&JsonValue) -> Result<(), Failure>,
) -> Result<(), Failure> {
    while let Some((offset, sep_len)) = frame_boundary(buffer, &["\n\n", "\r\r", "\r\n\r\n"]) {
        let event = String::from_utf8_lossy(&buffer[..offset]).into_owned();
        buffer.drain(..offset + sep_len);
        if let Some(data) = event.trim().strip_prefix("data:") {
            let data = data.trim();
            let parsed = parse_json(data).map_err(|err| {
                Failure::plain(format!(
                    "exception parsing stream chunk {data}. SyntaxError: {err}"
                ))
            })?;
            handle(&parsed)?;
        }
    }
    Ok(())
}

/// The SDK's `processStreamResponse`: events split on `\n\n`, `\r\r` or `\r\n\r\n`; `data:`
/// events parse as JSON. A network chunk that is itself a JSON error object throws an
/// `ApiError`. An abort throws the fetch `AbortError`.
async fn read_google_stream(
    response: &mut HttpResponse,
    signal: Option<&AbortSignal>,
    mut handle: impl FnMut(&JsonValue) -> Result<(), Failure>,
) -> Result<(), Failure> {
    let mut buffer: Vec<u8> = Vec::new();
    while let Some(chunk) = next_chunk::<Failure>(response.body.as_mut(), signal).await? {
        check_chunk_error(&chunk)?;
        buffer.extend_from_slice(&chunk);
        drain_sse_frames(&mut buffer, &mut handle)?;
    }
    if !String::from_utf8_lossy(&buffer).trim().is_empty() {
        return Err(Failure::plain("Incomplete JSON segment at the end"));
    }
    Ok(())
}

struct GoogleStream {
    /// Index of the open text or thinking block.
    current: Option<usize>,
    tool_calls: &'static AtomicU64,
}

impl Run<'_, '_, GoogleStream> {
    fn close_block(&mut self) {
        let index = self.state.current.take();
        close_content_block(self, index);
    }

    fn handle_text_part(&mut self, text: &str, thinking: bool, signature: Option<&str>) {
        push_content_delta(self, |state| &mut state.current, text, thinking, signature);
    }

    fn resolve_tool_call_id(&self, call: &JsonValue, name: &str) -> String {
        let provided = call
            .get("id")
            .and_then(JsonValue::as_str)
            .filter(|id| !id.is_empty());
        let duplicate = provided.is_some_and(|id| {
            self.output.content.iter().any(|block| {
                matches!(block, AssistantContent::ToolCall(existing) if existing.id == id)
            })
        });
        match provided {
            Some(id) if !duplicate => id.to_string(),
            _ => format!(
                "{name}_{}_{}",
                jsrt::date::now_ms(),
                self.state.tool_calls.fetch_add(1, Ordering::Relaxed) + 1
            ),
        }
    }

    fn handle_function_call(&mut self, call: &JsonValue, signature: Option<&str>) {
        self.close_block();
        let name = call
            .get("name")
            .and_then(JsonValue::as_str)
            .unwrap_or_default()
            .to_string();
        let id = self.resolve_tool_call_id(call, &name);
        let arguments = call
            .get("args")
            .filter(|args| !args.is_null())
            .cloned()
            .unwrap_or_else(|| JsonValue::Object(JsonMap::new()));

        let tool_call = ToolCall {
            id,
            name,
            arguments,
            thought_signature: signature.filter(|sig| !sig.is_empty()).map(str::to_string),
            namespace: None,
        };
        let index = self.output.content.len();
        self.output
            .content
            .push(AssistantContent::ToolCall(tool_call.clone()));

        self.emit(|partial| AssistantMessageEvent::ToolCallStart {
            content_index: index,
            partial,
        });
        let delta = jsrt::json::stringify(&tool_call.arguments);
        self.emit(|partial| AssistantMessageEvent::ToolCallDelta {
            content_index: index,
            delta,
            partial,
        });
        self.emit(|partial| AssistantMessageEvent::ToolCallEnd {
            content_index: index,
            tool_call,
            partial,
        });
    }

    fn apply_finish_reason(&mut self, candidate: &JsonValue) -> Result<(), Failure> {
        let Some(reason) = candidate
            .get("finishReason")
            .and_then(JsonValue::as_str)
            .filter(|raw| !raw.is_empty())
        else {
            return Ok(());
        };
        self.output.raw_stop_reason = Some(reason.to_string());
        self.output.stop_reason = map_stop_reason(reason).map_err(Failure::plain)?;
        let has_tool = self
            .output
            .content
            .iter()
            .any(|block| matches!(block, AssistantContent::ToolCall(_)));
        if has_tool && self.output.stop_reason == StopReason::Stop {
            self.output.stop_reason = StopReason::ToolUse;
        }
        Ok(())
    }

    fn apply_usage(&mut self, chunk: &JsonValue, model: &Model) {
        let Some(meta) = chunk.get("usageMetadata").filter(|val| val.is_object()) else {
            return;
        };
        let count = |key: &str| meta.get(key).and_then(JsonValue::as_u64).unwrap_or(0);
        let thoughts = count("thoughtsTokenCount");
        self.output.usage = Usage {
            input: count("promptTokenCount").saturating_sub(count("cachedContentTokenCount")),
            output: count("candidatesTokenCount") + thoughts,
            cache_read: count("cachedContentTokenCount"),
            cache_write: 0,
            cache_write_1h: None,
            reasoning: Some(thoughts),
            total_tokens: count("totalTokenCount"),
            cost: Default::default(),
        };
        calculate_cost(model, &mut self.output.usage);
    }

    fn handle_candidate_parts(&mut self, candidate: &JsonValue) {
        let parts = candidate
            .get("content")
            .and_then(|content| content.get("parts"))
            .and_then(JsonValue::as_array);
        for part in parts.into_iter().flatten() {
            let signature = part.get("thoughtSignature").and_then(JsonValue::as_str);
            if let Some(text) = part.get("text").and_then(JsonValue::as_str) {
                let thinking = part.get("thought") == Some(&JsonValue::Bool(true));
                self.handle_text_part(text, thinking, signature);
            }
            if let Some(call) = part.get("functionCall").filter(|val| val.is_object()) {
                self.handle_function_call(call, signature);
            }
        }
    }

    fn handle(&mut self, chunk: &JsonValue, model: &Model) -> Result<(), Failure> {
        if self.output.response_id.is_none()
            && let Some(id) = chunk
                .get("responseId")
                .and_then(JsonValue::as_str)
                .filter(|raw| !raw.is_empty())
        {
            self.output.response_id = Some(id.to_string());
        }
        if let Some(candidate) = chunk.get("candidates").and_then(|list| list.get_index(0)) {
            self.handle_candidate_parts(candidate);
            self.apply_finish_reason(candidate)?;
        }
        self.apply_usage(chunk, model);
        Ok(())
    }
}

/// `streamSimple`: reasoning clamped to the model, sent as a Gemini 3 level or a token budget.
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
    let google = simple_options(model, context, options, true)?;
    Ok(stream(model, context, &google, transport, sink).await)
}

fn build_simple_thinking(
    model: &Model,
    options: &SimpleStreamOptions,
    lite_budgets: bool,
) -> Result<Option<GoogleThinking>, String> {
    let Some(level) = options
        .reasoning
        .as_deref()
        .map(|raw| clamp_thinking_level(model, raw))
        .filter(|clamped| *clamped != "off")
    else {
        return Ok(Some(GoogleThinking {
            enabled: false,
            ..Default::default()
        }));
    };

    let resolved = google_shared::resolve_google_thinking_level(model, level)?;
    if google_shared::uses_google_thinking_level(&model.id) {
        return Ok(Some(GoogleThinking {
            enabled: true,
            budget_tokens: None,
            level: Some(google_shared::to_google_thinking_level(resolved).into()),
        }));
    }

    let budget = google_budget(model, resolved, options.thinking_budgets.as_ref(), lite_budgets);
    Ok(Some(GoogleThinking {
        enabled: true,
        budget_tokens: Some(budget),
        level: None,
    }))
}

/// The `streamSimple` mapping shared with Vertex; `lite_budgets` selects the Gemini API's
/// 2.5-flash-lite table.
pub(crate) fn simple_options(
    model: &Model,
    context: &TranscriptContext,
    options: &SimpleStreamOptions,
    lite_budgets: bool,
) -> Result<GoogleOptions, String> {
    Ok(GoogleOptions {
        base: build_base_options(model, context, options),
        tool_choice: options.tool_choice.clone(),
        thinking: build_simple_thinking(model, options, lite_budgets)?,
    })
}

/// `getGoogleBudget`: a custom budget, else the per-family default, else `-1` (dynamic). Vertex
/// has no 2.5-flash-lite row (`lite_budgets: false`), so those models take the 2.5-flash
/// budgets.
pub fn google_budget(
    model: &Model,
    level: &str,
    custom: Option<&ThinkingBudgets>,
    lite_budgets: bool,
) -> i64 {
    if let Some(budget) = custom.and_then(|budgets| budgets.level(level)) {
        return budget as i64;
    }
    let table: [i64; 4] = if model.id.contains("2.5-pro") {
        [128, 2048, 8192, 32768]
    } else if lite_budgets && model.id.contains("2.5-flash-lite") {
        [512, 2048, 8192, 24576]
    } else if model.id.contains("2.5-flash") {
        [128, 2048, 8192, 24576]
    } else {
        return -1;
    };
    match level {
        "minimal" => table[0],
        "low" => table[1],
        "medium" => table[2],
        _ => table[3],
    }
}
