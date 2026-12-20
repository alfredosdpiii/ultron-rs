//! OpenAI Codex (ChatGPT backend) Responses provider (`api/openai-codex-responses.ts`): request
//! body, headers, ChatGPT JWT account id, WebSocket transport with session cache and SSE fallback,
//! retry policy, usage-limit errors, and Codex event mapping.

mod websocket;

pub use websocket::{
    OpenAICodexWebSocketDebugStats,
    advance_ws_clock,
    close_ws_sessions,
    reset_ws_debug_stats,
    ws_debug_stats,
};

use std::time::Duration;

use ai_types::http::{
    AbortSignal, Body, DEFAULT_MAX_RETRY_DELAY_MS, HeaderBuilder, HeaderMap, HttpRequest,
    HttpResponse, Transport, cancelled, is_aborted, until_http_date_ms,
};
use ai_types::jsutil::{Utf8Stream, latin1, loose_match};
use ai_types::options::{SimpleStreamOptions, StreamOptions, pi_user_agent};
use ai_types::transcript;
use ai_types::types::{
    AssistantMessage,
    AssistantMessageDiagnostic,
    CacheRetention,
    DiagnosticErrorInfo,
    EventSink,
    Mapped,
    Model,
    OrderedMap,
    Tool,
    TranscriptContext,
};
use jsrt::json_parse::parse_json;
use ultron_json::{
    JsonDecode, JsonDecodeError, JsonMap, JsonValue, expect_object, json_object, optional_field,
    stringify_exact,
};

use crate::constrained::grammar_tool_input_properties;
use crate::openai_responses::{
    self,
    ConvertOptions,
    OPENAI_TOOL_CALL_PROVIDERS,
    ResponsesRun,
    TierPricing,
    ToolOptions,
};
use crate::provider::{
    ProviderError, REQUEST_WAS_ABORTED, Select3Outcome, compat_flag, json_pointer, next_chunk,
    prepare_simple_options, retry, select_three,
};

const DEFAULT_CODEX_BASE_URL: &str = "https://chatgpt.com/backend-api";
const JWT_CLAIM_PATH: &str = "https://api.openai.com/auth";
const BASE_DELAY_MS: f64 = 1000.0;
const CODEX_NO_STOP_REASON: &str = "Codex stream ended without a stop reason";
const CODEX_RESPONSE_STATUSES: &[&str] = &[
    "completed",
    "incomplete",
    "failed",
    "cancelled",
    "queued",
    "in_progress",
];

#[derive(Clone, Default)]
pub struct OpenAICodexResponsesOptions {
    pub base: StreamOptions,
    /// `"none" | "minimal" | "low" | "medium" | "high" | "xhigh" | "max"`.
    pub reasoning_effort: Option<String>,
    /// `"auto" | "concise" | "detailed" | "off" | "on"`; `null` means `auto`.
    pub reasoning_summary: Option<String>,
    pub service_tier: Option<String>,
    pub text_verbosity: Option<String>,
    pub tool_choice: Option<String>,
}

impl JsonDecode for OpenAICodexResponsesOptions {
    fn from_json(value: &JsonValue) -> Result<Self, JsonDecodeError> {
        let object = expect_object(value)?;
        Ok(OpenAICodexResponsesOptions {
            base: StreamOptions::from_json(value)?,
            reasoning_effort: optional_field(object, "reasoningEffort")?,
            reasoning_summary: optional_field(object, "reasoningSummary")?,
            service_tier: optional_field(object, "serviceTier")?,
            text_verbosity: optional_field(object, "textVerbosity")?,
            tool_choice: optional_field(object, "toolChoice")?,
        })
    }
}

/// `extractAccountId`: `chatgpt_account_id` from the JWT's `https://api.openai.com/auth` claim.
pub fn extract_account_id(token: &str) -> Result<String, String> {
    let fail = || "Failed to extract accountId from token".to_string();
    let parts: Vec<&str> = token.split('.').collect();
    if parts.len() != 3 {
        return Err(fail());
    }
    let decoded = jsrt::base64::atob(parts[1]).ok_or_else(fail)?;
    let payload = parse_json(&latin1(&decoded)).map_err(|_| fail())?;
    match payload
        .get(JWT_CLAIM_PATH)
        .and_then(|claim| claim.get("chatgpt_account_id"))
    {
        Some(JsonValue::String(id)) if !id.is_empty() => Ok(id.clone()),
        Some(value) if jsrt::value::truthy(Some(value)) => Ok(jsrt::value::string(Some(value))),
        _ => Err(fail()),
    }
}

pub fn resolve_codex_url(base_url: &str) -> String {
    let raw = if jsrt::string::trim(base_url).is_empty() {
        DEFAULT_CODEX_BASE_URL
    } else {
        base_url
    };
    let normalized = raw.trim_end_matches('/');
    if normalized.ends_with("/codex/responses") {
        normalized.to_string()
    } else if normalized.ends_with("/codex") {
        format!("{normalized}/responses")
    } else {
        format!("{normalized}/codex/responses")
    }
}

fn resolve_codex_effort<'a>(model: &'a Model, effort: &'a str) -> Option<&'a str> {
    if effort != "none" {
        return Some(model.mapped_or(effort));
    }
    match model.thinking_level("off") {
        Mapped::Missing => Some("none"),
        Mapped::Unsupported => None,
        Mapped::Value(value) => Some(value),
    }
}

fn apply_codex_reasoning(
    body: &mut JsonMap,
    model: &Model,
    options: &OpenAICodexResponsesOptions,
) {
    let summary = options.reasoning_summary.as_deref().unwrap_or("auto");
    if let Some(effort) = &options.reasoning_effort {
        let Some(mapped) = resolve_codex_effort(model, effort) else {
            return;
        };
        let reasoning = json_object! {
            "effort" => mapped,
            "summary" => summary,
        };
        body.insert("reasoning".into(), reasoning);
    } else if model.reasoning && model.thinking_level("off") != Mapped::Unsupported {
        let off = openai_responses::reasoning_off_effort(model);
        body.insert("reasoning".into(), json_object! { "effort" => off });
    }
}

fn apply_codex_optional_fields(
    body: &mut JsonMap,
    options: &OpenAICodexResponsesOptions,
    cache_session_id: Option<&str>,
    request_tools: &[Tool],
    tool_options: ToolOptions,
) -> Result<(), String> {
    if let Some(session) = cache_session_id {
        body.insert("prompt_cache_key".into(), JsonValue::from(session));
    }
    body.insert(
        "tool_choice".into(),
        JsonValue::from(options.tool_choice.as_deref().unwrap_or("auto")),
    );
    body.insert("parallel_tool_calls".into(), JsonValue::from(true));
    if let Some(temperature) = options.base.temperature {
        body.insert("temperature".into(), JsonValue::from(temperature));
    }
    if let Some(tier) = &options.service_tier {
        body.insert("service_tier".into(), JsonValue::from(tier.clone()));
    }
    if !request_tools.is_empty() {
        let converted = openai_responses::convert_responses_tools(request_tools, tool_options)?;
        body.insert("tools".into(), JsonValue::Array(converted));
    }
    Ok(())
}

fn build_request_body(
    model: &Model,
    context: &TranscriptContext,
    options: &OpenAICodexResponsesOptions,
    cache_session_id: Option<&str>,
    grammar: &OrderedMap<String, String>,
    now: i64,
) -> Result<JsonMap, String> {
    let supports_additional_tools = compat_flag(model, "supportsAdditionalTools", false);
    let supports_tool_search = compat_flag(model, "supportsToolSearch", false);
    let tool_options = ToolOptions {
        null_strict: true,
        supports_strict_mode: compat_flag(model, "supportsStrictMode", true),
        supports_openai_grammar_tools: compat_flag(model, "supportsOpenAIGrammarTools", false),
        tool_search_result: false,
    };
    let tools = transcript::resolve_transcript_tools(
        &context.messages,
        supports_additional_tools || supports_tool_search,
    );
    let input = openai_responses::convert_responses_messages(
        model,
        context,
        &ConvertOptions {
            tool_call_providers: OPENAI_TOOL_CALL_PROVIDERS,
            include_system_prompt: false,
            grammar,
            mid_convo_system: compat_flag(model, "supportsMidConvoSystemMessages", false),
            additional_tools: supports_additional_tools,
            tool_search: supports_tool_search,
            tool_options,
        },
        now,
    )?;
    let instructions = transcript::initial_system_message(&context.messages)
        .map(transcript::system_message_text)
        .filter(|text| !text.is_empty())
        .unwrap_or_else(|| "You are a helpful assistant.".into());
    let verbosity = options
        .text_verbosity
        .as_deref()
        .filter(|val| !val.is_empty())
        .unwrap_or("low");

    let mut body = JsonMap::new();
    body.insert("model".into(), JsonValue::from(model.id.clone()));
    body.insert("store".into(), JsonValue::from(false));
    body.insert("stream".into(), JsonValue::from(true));
    body.insert("instructions".into(), JsonValue::from(instructions));
    body.insert("input".into(), JsonValue::Array(input));
    body.insert("text".into(), json_object! { "verbosity" => verbosity });
    body.insert(
        "include".into(),
        JsonValue::Array(vec![JsonValue::from("reasoning.encrypted_content")]),
    );
    apply_codex_optional_fields(
        &mut body,
        options,
        cache_session_id,
        &tools.request_tools,
        tool_options,
    )?;
    apply_codex_reasoning(&mut body, model, options);
    Ok(body)
}

/// `buildBaseCodexHeaders`.
fn base_headers(
    model: &Model,
    options: &StreamOptions,
    account_id: &str,
    token: &str,
) -> HeaderBuilder {
    let mut headers = HeaderBuilder::default();
    headers.extend_set(model.headers.iter().flatten());
    headers.extend(options.headers.iter().flatten());
    headers
        .set("Authorization", format!("Bearer {token}"))
        .set("chatgpt-account-id", account_id)
        .set("originator", "pi")
        .set("User-Agent", pi_user_agent());
    headers
}

/// `buildWebSocketHeaders`: base headers with the WebSocket beta, and `request_id` as session and
/// request id.
fn websocket_headers(
    model: &Model,
    options: &StreamOptions,
    account_id: &str,
    token: &str,
    request_id: &str,
) -> HeaderBuilder {
    let mut headers = base_headers(model, options, account_id, token);
    for name in ["accept", "content-type", "openai-beta"] {
        headers.remove(name);
    }
    headers
        .set("OpenAI-Beta", websocket::OPENAI_BETA_RESPONSES_WEBSOCKETS)
        .set("x-client-request-id", request_id)
        .set("session-id", request_id);
    headers
}

fn sse_headers(
    model: &Model,
    options: &StreamOptions,
    account_id: &str,
    token: &str,
    session_id: Option<&str>,
) -> HeaderBuilder {
    let mut headers = base_headers(model, options, account_id, token);
    headers
        .set("OpenAI-Beta", "responses=experimental")
        .set("accept", "text/event-stream")
        .set("content-type", "application/json");
    if let Some(session_id) = session_id {
        headers
            .set("session-id", session_id)
            .set("x-client-request-id", session_id);
    }
    headers
}

fn normalize_timeout_ms(value: Option<f64>) -> Result<Option<u64>, String> {
    match value {
        None => Ok(None),
        Some(val) if !val.is_finite() || val < 0.0 => {
            Err(format!("Invalid timeoutMs: {}", jsrt::number::to_string(val)))
        }
        Some(val) => Ok(Some(val.floor() as u64)),
    }
}

/// Why a Codex request failed: the kind decides retries and the WebSocket fallback.
#[derive(Debug)]
enum CodexError {
    Plain(String),
    /// `RetryDelayExceededError`: never retried.
    RetryDelay(String),
    /// `CodexApiError`: an `error` or `response.failed` event, with its code.
    Api {
        message: String,
        code: Option<String>,
    },
    /// `CodexProtocolError`: an event that is not JSON.
    Protocol(String),
    /// `WebSocketCloseError`: the socket closed before the response completed.
    Closed {
        message: String,
        code: u16,
    },
    /// A non-2xx SSE response, until the retry loop decides on it.
    Status {
        status: u16,
        headers: HeaderMap,
        text: String,
    },
}

impl ProviderError for CodexError {
    fn plain(message: String) -> Self {
        CodexError::Plain(message)
    }

    fn aborted() -> Self {
        aborted_error()
    }
}

impl CodexError {
    fn message(&self) -> &str {
        match self {
            CodexError::Plain(msg) | CodexError::RetryDelay(msg) | CodexError::Protocol(msg) => msg,
            CodexError::Status { text, .. } => text,
            CodexError::Api { message, .. } | CodexError::Closed { message, .. } => message,
        }
    }

    /// `isCodexNonTransportError`.
    fn is_non_transport(&self) -> bool {
        matches!(self, CodexError::Api { .. } | CodexError::Protocol(_))
    }

    fn api_code(&self) -> Option<&str> {
        match self {
            CodexError::Api { code, .. } => code.as_deref(),
            _ => None,
        }
    }

    /// `extractDiagnosticError`.
    fn diagnostic(&self) -> DiagnosticErrorInfo {
        let (name, code) = match self {
            CodexError::Plain(_) | CodexError::RetryDelay(_) | CodexError::Status { .. } => {
                ("Error", None)
            }
            CodexError::Api { code, .. } => {
                ("CodexApiError", code.as_ref().map(|val| JsonValue::from(val.clone())))
            }
            CodexError::Protocol(_) => ("CodexProtocolError", None),
            CodexError::Closed { code, .. } => {
                ("WebSocketCloseError", Some(JsonValue::from(u64::from(*code))))
            }
        };
        DiagnosticErrorInfo {
            name: Some(name.into()),
            message: self.message().to_string(),
            stack: None,
            code,
        }
    }
}

fn aborted_error() -> CodexError {
    CodexError::Plain(REQUEST_WAS_ABORTED.into())
}

fn is_terminal_rate_limit_error(text: &str) -> bool {
    let lower = text.to_lowercase();
    [
        "gousagelimiterror",
        "freeusagelimiterror",
        "monthly usage limit reached",
        "available balance",
        "insufficient_quota",
        "out of budget",
        "quota exceeded",
        "billing",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

fn is_retryable_error(status: u16, text: &str) -> bool {
    if status == 429 && is_terminal_rate_limit_error(text) {
        return false;
    }
    if matches!(status, 429 | 500 | 502 | 503 | 504) {
        return true;
    }
    loose_match(text, "rate", "limit")
        || text.to_lowercase().contains("overloaded")
        || loose_match(text, "service", "unavailable")
        || loose_match(text, "upstream", "connect")
        || loose_match(text, "connection", "refused")
}

/// `getRetryAfterDelayMs`: `retry-after-ms`, else `retry-after` in seconds, else as an HTTP date.
fn retry_after_delay_ms(headers: &HeaderMap) -> Option<f64> {
    if let Some(value) = headers.get("retry-after-ms") {
        let millis = jsrt::number::parse(value);
        if millis.is_finite() {
            return Some(millis.max(0.0));
        }
    }
    let retry_after = headers.get("retry-after").filter(|val| !val.is_empty())?;
    let seconds = jsrt::number::parse(retry_after);
    if seconds.is_finite() {
        return Some((seconds * 1000.0).max(0.0));
    }
    until_http_date_ms(retry_after).map(|ms| ms.max(0.0))
}

fn validate_retry_delay_ms(delay_ms: f64, max: Option<f64>) -> Result<f64, CodexError> {
    let max = max.unwrap_or(DEFAULT_MAX_RETRY_DELAY_MS);
    if max > 0.0 && delay_ms > max {
        return Err(CodexError::RetryDelay(format!(
            "Server requested {}s retry delay (max: {}s)",
            (delay_ms / 1000.0).ceil(),
            (max / 1000.0).ceil()
        )));
    }
    Ok(delay_ms)
}

fn canonical_status_reason(status: u16) -> &'static str {
    const TABLE: &[(u16, &str)] = &[
        (400, "Bad Request"),
        (401, "Unauthorized"),
        (402, "Payment Required"),
        (403, "Forbidden"),
        (404, "Not Found"),
        (405, "Method Not Allowed"),
        (408, "Request Timeout"),
        (409, "Conflict"),
        (410, "Gone"),
        (413, "Payload Too Large"),
        (415, "Unsupported Media Type"),
        (422, "Unprocessable Entity"),
        (429, "Too Many Requests"),
        (500, "Internal Server Error"),
        (501, "Not Implemented"),
        (502, "Bad Gateway"),
        (503, "Service Unavailable"),
        (504, "Gateway Timeout"),
    ];
    TABLE
        .iter()
        .find_map(|&(code, reason)| (code == status).then_some(reason))
        .unwrap_or("")
}

fn default_error_message(status: u16, raw: &str) -> String {
    if !raw.is_empty() {
        return raw.to_string();
    }
    let text = canonical_status_reason(status);
    if text.is_empty() {
        "Request failed".into()
    } else {
        text.to_string()
    }
}

fn is_usage_limit_error(code: &str, status: u16) -> bool {
    let lower = code.to_lowercase();
    lower.contains("usage_limit_reached")
        || lower.contains("usage_not_included")
        || lower.contains("rate_limit_exceeded")
        || status == 429
}

fn format_usage_limit_message(err: &JsonValue, now: i64) -> String {
    let plan = match err
        .get("plan_type")
        .filter(|plan| jsrt::value::truthy(Some(plan)))
    {
        Some(plan) => format!(" ({} plan)", jsrt::value::string(Some(plan)).to_lowercase()),
        None => String::new(),
    };
    let when = match err
        .get("resets_at")
        .filter(|val| jsrt::value::truthy(Some(val)))
        .and_then(JsonValue::as_f64)
    {
        Some(resets_at) => {
            let minutes = ((resets_at * 1000.0 - now as f64) / 60000.0 + 0.5)
                .floor()
                .max(0.0);
            format!(" Try again in ~{} min.", jsrt::number::to_string(minutes))
        }
        None => String::new(),
    };
    jsrt::string::trim(&format!("You have hit your ChatGPT usage limit{plan}.{when}")).to_string()
}

/// `parseErrorResponse`: the error message, and a friendly one for ChatGPT usage limits.
pub fn parse_error_response(status: u16, raw: &str, now: i64) -> (String, Option<String>) {
    let mut message = default_error_message(status, raw);
    let mut friendly = None;
    if let Ok(parsed) = parse_json(raw)
        && let Some(err) = parsed
            .get("error")
            .filter(|val| jsrt::value::truthy(Some(val)))
    {
        let code = [err.get("code"), err.get("type")]
            .into_iter()
            .find(|val| jsrt::value::truthy(*val))
            .flatten()
            .map_or_else(String::new, |val| jsrt::value::string(Some(val)));
        if is_usage_limit_error(&code, status) {
            friendly = Some(format_usage_limit_message(err, now));
        }
        if let Some(text) = err
            .get("message")
            .filter(|msg| jsrt::value::truthy(Some(msg)))
        {
            message = jsrt::value::string(Some(text));
        } else if let Some(friendly_msg) = &friendly {
            message = friendly_msg.clone();
        }
    }
    (message, friendly)
}

/// `parseSSE`: frames end at a blank line (`\n\n`); `data:` lines are trimmed and joined; `[DONE]`
/// is skipped.
#[derive(Default)]
struct CodexSse {
    decoder: Utf8Stream,
    buffer: String,
}

fn parse_codex_sse_frame(chunk: &str) -> Result<Option<JsonValue>, CodexError> {
    let lines: Vec<&str> = chunk
        .split('\n')
        .filter(|line| line.starts_with("data:"))
        .map(|line| jsrt::string::trim(&line[5..]))
        .collect();
    if lines.is_empty() {
        return Ok(None);
    }

    let joined = lines.join("\n");
    let data = jsrt::string::trim(&joined);
    if data.is_empty() || data == "[DONE]" {
        return Ok(None);
    }

    parse_json(data).map(Some).map_err(|err| {
        let message = jsrt::json::parse(data)
            .err()
            .unwrap_or_else(|| err.to_string());
        CodexError::Protocol(format!("Invalid Codex SSE JSON: {message}"))
    })
}

impl CodexSse {
    fn frames(&mut self, text: &str, done: bool) -> Result<Vec<JsonValue>, CodexError> {
        self.buffer.push_str(text);
        if done && !jsrt::string::trim(&self.buffer).is_empty() {
            self.buffer.push_str("\n\n");
        }

        let mut out = Vec::new();
        while let Some(index) = self.buffer.find("\n\n") {
            let chunk = self.buffer[..index].to_string();
            self.buffer.drain(..index + 2);
            if let Some(value) = parse_codex_sse_frame(&chunk)? {
                out.push(value);
            }
        }
        Ok(out)
    }
}

fn normalize_terminal_event(mut event: JsonValue, output: &mut AssistantMessage) -> JsonValue {
    if let Some(end_turn) =
        json_pointer(&event, "/response/end_turn").and_then(JsonValue::as_bool)
    {
        output.end_turn = Some(end_turn);
    }

    if let Some(response) = event.get_mut("response").and_then(JsonValue::as_object_mut) {
        let valid_status = response
            .get("status")
            .and_then(JsonValue::as_str)
            .filter(|status| CODEX_RESPONSE_STATUSES.contains(status))
            .map(str::to_string);
        match valid_status {
            Some(status) => response.insert("status".into(), JsonValue::from(status)),
            None => response.remove("status"),
        };
    }

    if let Some(obj) = event.as_object_mut() {
        obj.insert("type".into(), JsonValue::from("response.completed"));
    }
    event
}

/// `mapCodexEvents` for one event: `Ok(None)` skips it, a terminal event is returned as
/// `response.completed`.
fn map_codex_event(
    event: JsonValue,
    output: &mut AssistantMessage,
) -> Result<Option<(JsonValue, bool)>, CodexError> {
    let Some(kind) = event
        .get("type")
        .and_then(JsonValue::as_str)
        .filter(|kind| !kind.is_empty())
    else {
        return Ok(None);
    };
    let field = |value: &JsonValue, key: &str| {
        value
            .get(key)
            .and_then(JsonValue::as_str)
            .map(str::to_string)
    };
    match kind {
        "error" => {
            let nested = event.get("error").filter(|val| val.is_object());
            let code = field(&event, "code").or_else(|| nested.and_then(|obj| field(obj, "code")));
            let message =
                field(&event, "message").or_else(|| nested.and_then(|obj| field(obj, "message")));
            let text = message
                .filter(|msg| !msg.is_empty())
                .or(code.clone().filter(|val| !val.is_empty()))
                .unwrap_or_else(|| jsrt::json::stringify(&event));
            Err(CodexError::Api {
                message: format!("Codex error: {text}"),
                code,
            })
        }
        "response.failed" => {
            let message = json_pointer(&event, "/response/error/message")
                .and_then(JsonValue::as_str)
                .filter(|msg| !msg.is_empty())
                .unwrap_or("Codex response failed");
            Err(CodexError::Api {
                message: message.to_string(),
                code: json_pointer(&event, "/response/error/code")
                    .and_then(JsonValue::as_str)
                    .map(str::to_string),
            })
        }
        "response.done" | "response.completed" | "response.incomplete" => {
            Ok(Some((normalize_terminal_event(event, output), true)))
        }
        _ => Ok(Some((event, false))),
    }
}

async fn process_stream(
    run: &mut ResponsesRun<'_, '_>,
    response: &mut HttpResponse,
    model: &Model,
    grammar: &OrderedMap<String, String>,
    service_tier: Option<&str>,
    signal: Option<&AbortSignal>,
) -> Result<(), CodexError> {
    let mut sse = CodexSse::default();
    let body: &mut dyn Body = response.body.as_mut();
    'read: loop {
        let (text, done) = match next_chunk::<CodexError>(body, signal).await? {
            Some(bytes) => (sse.decoder.push(&bytes), false),
            None => (sse.decoder.finish(), true),
        };
        if is_aborted(signal) {
            return Err(aborted_error());
        }
        for event in sse.frames(&text, done)? {
            let Some((event, terminal)) = map_codex_event(event, &mut run.output)? else {
                continue;
            };
            run.handle(&event, model, grammar, TierPricing::Codex(service_tier))
                .map_err(CodexError::Plain)?;
            if terminal {
                break 'read;
            }
        }
        if done {
            break;
        }
    }
    run.terminated().map_err(CodexError::Plain)
}

/// Stream one Codex response; failures end with an `error` event.
pub async fn stream(
    model: &Model,
    context: &TranscriptContext,
    options: &OpenAICodexResponsesOptions,
    transport: &dyn Transport,
    sink: &mut EventSink<'_>,
) -> AssistantMessage {
    let (context, now, mut run) =
        openai_responses::prepare_responses_run(model, context, "openai-codex-responses", sink);
    let result = drive(&mut run, model, &context, options, transport, now).await;
    run.end(
        result.map_err(|error| error.message().to_string()),
        options.base.signal(),
    )
}

struct PreparedCodexRequest<'a> {
    account_id: String,
    grammar: OrderedMap<String, String>,
    cache_session_id: Option<&'a str>,
    body: JsonValue,
    body_json: String,
    sse_headers: HeaderMap,
    ws_headers: HeaderMap,
    http_timeout_ms: Option<u64>,
    connect_timeout_ms: Option<u64>,
}

fn resolve_codex_sessions(base: &StreamOptions) -> (Option<&str>, Option<String>, String) {
    let cache_session_id = if base.cache_retention == Some(CacheRetention::None) {
        None
    } else {
        base.session_id.as_deref()
    };
    let codex_session_id = cache_session_id.map(openai_responses::clamp_prompt_cache_key);
    let websocket_request_id = codex_session_id
        .clone()
        .filter(|id| !id.is_empty())
        .unwrap_or_else(|| jsrt::random::uuid_v7(jsrt::date::now_ms()));
    (cache_session_id, codex_session_id, websocket_request_id)
}

fn prepare_codex_request<'a>(
    model: &Model,
    context: &TranscriptContext,
    options: &'a OpenAICodexResponsesOptions,
    now: i64,
) -> Result<PreparedCodexRequest<'a>, CodexError> {
    let base = &options.base;
    let api_key = base
        .api_key
        .clone()
        .filter(|key| !key.is_empty())
        .ok_or_else(|| CodexError::Plain(format!("No API key for provider: {}", model.provider)))?;
    let account_id = extract_account_id(&api_key).map_err(CodexError::Plain)?;
    let grammar = grammar_tool_input_properties(
        &transcript::declared_tools(&context.messages),
        compat_flag(model, "supportsOpenAIGrammarTools", false),
    )
    .map_err(CodexError::Plain)?;
    let (cache_session_id, codex_session, ws_req_id) = resolve_codex_sessions(base);
    let mut body = JsonValue::Object(
        build_request_body(
            model,
            context,
            options,
            codex_session.as_deref(),
            &grammar,
            now,
        )
        .map_err(CodexError::Plain)?,
    );
    if let Some(next) = base
        .on_payload
        .as_ref()
        .and_then(|hook| hook(&body, model))
    {
        body = next;
    }
    let sse_headers =
        sse_headers(model, base, &account_id, &api_key, codex_session.as_deref()).build();
    let ws_headers = websocket_headers(model, base, &account_id, &api_key, &ws_req_id).build();
    let body_json = stringify_exact(&body);
    let http_timeout_ms =
        normalize_timeout_ms(base.timeout_ms.map(|ms| ms as f64)).map_err(CodexError::Plain)?;
    let connect_timeout_ms =
        normalize_timeout_ms(base.websocket_connect_timeout_ms).map_err(CodexError::Plain)?;
    Ok(PreparedCodexRequest {
        account_id,
        grammar,
        cache_session_id,
        body,
        body_json,
        sse_headers,
        ws_headers,
        http_timeout_ms,
        connect_timeout_ms,
    })
}

fn should_retry_websocket(
    error: &CodexError,
    started: bool,
    aborted: bool,
    retried_missing: &mut bool,
    retried_limit: &mut bool,
) -> bool {
    if aborted {
        return false;
    }
    if error.api_code() == Some(websocket::PREVIOUS_RESPONSE_NOT_FOUND_CODE) && !*retried_missing {
        *retried_missing = true;
        return true;
    }
    if !started && error.api_code() == Some(websocket::WS_CONN_LIMIT_CODE) && !*retried_limit {
        *retried_limit = true;
        return true;
    }
    false
}

fn record_transport_failure_diagnostic(
    run: &mut ResponsesRun<'_, '_>,
    configured: &str,
    started: bool,
    request_bytes: usize,
    error: &CodexError,
) {
    let mut details = JsonMap::new();
    details.insert("configuredTransport".into(), JsonValue::from(configured));
    if !started {
        details.insert("fallbackTransport".into(), JsonValue::from("sse"));
    }
    details.insert("eventsEmitted".into(), JsonValue::from(started));
    details.insert(
        "phase".into(),
        JsonValue::from(if started {
            "after_message_stream_start"
        } else {
            "before_message_stream_start"
        }),
    );
    details.insert("requestBytes".into(), JsonValue::from(request_bytes));
    run.output
        .diagnostics
        .get_or_insert_with(Vec::new)
        .push(AssistantMessageDiagnostic {
            kind: "provider_transport_failure".into(),
            timestamp: jsrt::date::now_ms(),
            error: Some(error.diagnostic()),
            details: Some(details),
        });
}

enum WebSocketOutcome {
    Completed,
    FallbackToSse,
}

async fn try_websocket_transport(
    run: &mut ResponsesRun<'_, '_>,
    transport: &dyn Transport,
    request: &websocket::Request<'_>,
    configured: &str,
    request_bytes: usize,
    start_emitted: &mut bool,
) -> Result<WebSocketOutcome, CodexError> {
    let mut retried_limit = false;
    let mut retried_missing = false;
    loop {
        let mut started = false;
        let attempt = websocket::process_websocket_stream(
            run,
            transport,
            request,
            &mut started,
            start_emitted,
        )
        .await;
        let error = match attempt {
            Ok(()) => {
                run.stopped(request.signal, CODEX_NO_STOP_REASON)
                    .map_err(CodexError::Plain)?;
                return Ok(WebSocketOutcome::Completed);
            }
            Err(error) => error,
        };
        let aborted = is_aborted(request.signal);
        if should_retry_websocket(
            &error,
            started,
            aborted,
            &mut retried_missing,
            &mut retried_limit,
        ) {
            continue;
        }
        let limit_before_start =
            !started && error.api_code() == Some(websocket::WS_CONN_LIMIT_CODE);
        if aborted || (error.is_non_transport() && !limit_before_start) {
            return Err(error);
        }
        record_transport_failure_diagnostic(run, configured, started, request_bytes, &error);
        websocket::record_websocket_failure(request.cache_session_id, error.message());
        if started {
            return Err(error);
        }
        websocket::record_websocket_sse_fallback(request.cache_session_id);
        return Ok(WebSocketOutcome::FallbackToSse);
    }
}

async fn send_and_process_sse(
    run: &mut ResponsesRun<'_, '_>,
    transport: &dyn Transport,
    model: &Model,
    options: &OpenAICodexResponsesOptions,
    prepared: PreparedCodexRequest<'_>,
    start_emitted: bool,
) -> Result<(), CodexError> {
    let base = &options.base;
    let signal = base.signal();
    let mut headers = prepared.sse_headers;
    headers.insert("content-encoding".into(), "zstd".into());
    let request = HttpRequest {
        method: "POST".into(),
        url: resolve_codex_url(&model.base_url),
        headers,
        body: prepared.body_json,
    };
    let mut response =
        send_with_codex_retry(transport, &request, base, prepared.http_timeout_ms, signal).await?;
    if !start_emitted {
        run.start();
    }
    process_stream(
        run,
        &mut response,
        model,
        &prepared.grammar,
        options.service_tier.as_deref(),
        signal,
    )
    .await?;
    run.stopped(signal, CODEX_NO_STOP_REASON)
        .map_err(CodexError::Plain)
}

async fn drive(
    run: &mut ResponsesRun<'_, '_>,
    model: &Model,
    context: &TranscriptContext,
    options: &OpenAICodexResponsesOptions,
    transport: &dyn Transport,
    now: i64,
) -> Result<(), CodexError> {
    let base = &options.base;
    let signal = base.signal();
    let prepared = prepare_codex_request(model, context, options, now)?;
    let configured = base
        .transport
        .as_deref()
        .filter(|val| !val.is_empty())
        .unwrap_or("auto");
    let mut start_emitted = false;
    let websocket_disabled =
        configured != "sse" && websocket::is_websocket_sse_fallback_active(prepared.cache_session_id);
    if websocket_disabled {
        websocket::record_websocket_sse_fallback(prepared.cache_session_id);
    }
    if configured != "sse" && !websocket_disabled {
        let url = websocket::resolve_codex_websocket_url(&model.base_url);
        let request = websocket::Request {
            url: &url,
            body: &prepared.body,
            headers: &prepared.ws_headers,
            model,
            grammar: &prepared.grammar,
            service_tier: options.service_tier.as_deref(),
            idle_timeout_ms: prepared.http_timeout_ms,
            connect_timeout_ms: prepared.connect_timeout_ms,
            cache_session_id: prepared.cache_session_id,
            account_id: &prepared.account_id,
            transport_kind: base.transport.as_deref().unwrap_or_default(),
            signal,
        };
        if matches!(
            try_websocket_transport(
                run,
                transport,
                &request,
                configured,
                prepared.body_json.len(),
                &mut start_emitted,
            )
            .await?,
            WebSocketOutcome::Completed
        ) {
            return Ok(());
        }
    }
    send_and_process_sse(run, transport, model, options, prepared, start_emitted).await
}

/// One `fetch` with the response-header timeout.
async fn send_once(
    transport: &dyn Transport,
    request: &HttpRequest,
    timeout_ms: Option<u64>,
    signal: Option<&AbortSignal>,
) -> Result<HttpResponse, CodexError> {
    let timeout = async {
        match timeout_ms.filter(|ms| *ms > 0) {
            Some(ms) => ultron_async::sleep(Duration::from_millis(ms)).await,
            None => std::future::pending().await,
        }
    };
    match select_three(transport.send(request.clone()), cancelled(signal), timeout).await {
        Select3Outcome::First(sent) => sent.map_err(CodexError::Plain),
        Select3Outcome::Second(()) => Err(aborted_error()),
        Select3Outcome::Third(()) => Err(CodexError::Plain(format!(
            "Codex SSE response headers timed out after {}ms",
            timeout_ms.unwrap_or_default()
        ))),
    }
}

async fn send_codex_attempt(
    transport: &dyn Transport,
    request: &HttpRequest,
    timeout_ms: Option<u64>,
    signal: Option<&AbortSignal>,
) -> Result<HttpResponse, CodexError> {
    if is_aborted(signal) {
        return Err(aborted_error());
    }
    let mut response = send_once(transport, request, timeout_ms, signal).await?;
    if (200..300).contains(&response.status) {
        return Ok(response);
    }
    let text = response.read_text().await;
    Err(CodexError::Status {
        status: response.status,
        headers: response.headers,
        text,
    })
}

fn retry_delay_for_status(
    headers: &HeaderMap,
    attempt: u32,
    max_retry_delay_ms: Option<f64>,
) -> Result<f64, CodexError> {
    match retry_after_delay_ms(headers) {
        None => Ok(BASE_DELAY_MS * 2f64.powi(attempt as i32)),
        Some(delay) => validate_retry_delay_ms(delay, max_retry_delay_ms),
    }
}

fn classify_codex_retry(
    error: CodexError,
    attempt: u32,
    max_retries: u32,
    max_retry_delay_ms: Option<f64>,
) -> Result<f64, CodexError> {
    let error = match error {
        CodexError::Status {
            status,
            headers,
            text,
        } => {
            if attempt < max_retries && is_retryable_error(status, &text) {
                return retry_delay_for_status(&headers, attempt, max_retry_delay_ms);
            }
            let (message, friendly) = parse_error_response(status, &text, jsrt::date::now_ms());
            CodexError::Plain(friendly.unwrap_or(message))
        }
        error => error,
    };
    if error.message() == REQUEST_WAS_ABORTED {
        return Err(aborted_error());
    }
    let retryable =
        !matches!(error, CodexError::RetryDelay(_)) && !error.message().contains("usage limit");
    if attempt < max_retries && retryable {
        Ok(BASE_DELAY_MS * 2f64.powi(attempt as i32))
    } else {
        Err(error)
    }
}

/// The SSE request with Codex's retry loop (`maxRetries` default 0, 1 s doubling, `retry-after`
/// honored).
async fn send_with_codex_retry(
    transport: &dyn Transport,
    request: &HttpRequest,
    base: &StreamOptions,
    timeout_ms: Option<u64>,
    signal: Option<&AbortSignal>,
) -> Result<HttpResponse, CodexError> {
    let max_retries = base.max_retries.unwrap_or(0);
    retry(
        signal,
        aborted_error,
        |_| send_codex_attempt(transport, request, timeout_ms, signal),
        |error, attempt| classify_codex_retry(error, attempt, max_retries, base.max_retry_delay_ms),
    )
    .await
}

/// `streamSimple`: reasoning clamped to the model's levels and sent as `reasoningEffort`.
pub async fn stream_simple(
    model: &Model,
    context: &TranscriptContext,
    options: &SimpleStreamOptions,
    transport: &dyn Transport,
    sink: &mut EventSink<'_>,
) -> Result<AssistantMessage, String> {
    let (base, reasoning_effort) = prepare_simple_options(model, context, options)?;
    let codex = OpenAICodexResponsesOptions {
        base,
        reasoning_effort,
        tool_choice: options.tool_choice.clone(),
        ..Default::default()
    };
    Ok(stream(model, context, &codex, transport, sink).await)
}
