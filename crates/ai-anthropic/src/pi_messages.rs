//! pi-messages (`api/pi-messages.ts`): Pi's own message protocol sent directly to a backend
//! (the Radius gateway, or any `"api": "pi-messages"` custom provider). One POST of
//! `{ model, context, options }` to `<baseUrl>/messages`; the response is an SSE stream of
//! serialized assistant-message events ending in `done` or `error`.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll};

use ai_types::env::provider_env_value;
use ai_types::http::{
    AbortSignal, HeaderMap, HttpRequest, HttpResponse, Transport, cancelled, is_aborted,
};
use ai_types::jsutil::Utf8Stream;
use ai_types::options::{CACHE_RETENTION_ENV, SimpleStreamOptions, StreamOptions};
use ai_types::types::{
    AssistantContent,
    AssistantMessage,
    AssistantMessageDiagnostic,
    AssistantMessageEvent,
    CacheRetention,
    DiagnosticErrorInfo,
    EventSink,
    Model,
    StopReason,
    TextContent,
    ThinkingContent,
    ToolCall,
    TranscriptContext,
    Usage,
};
use jsrt::json_parse::{parse_json, parse_streaming_json};
use ultron_json::{
    JsonDecode, JsonDecodeError, JsonEncode, JsonMap, JsonValue, expect_object, optional_field,
    stringify_exact,
};

use crate::provider::{ProviderError, next_chunk};

#[derive(Clone, Default)]
pub struct PiMessagesOptions {
    pub base: StreamOptions,
    pub reasoning: Option<String>,
    /// `"auto" | "none" | "required" | { type: "function", function: { name } }`.
    pub tool_choice: Option<JsonValue>,
    /// Ask the backend for debug metadata (`?debug=1`).
    pub debug: Option<bool>,
}

impl JsonDecode for PiMessagesOptions {
    fn from_json(value: &JsonValue) -> Result<Self, JsonDecodeError> {
        let object = expect_object(value)?;
        Ok(PiMessagesOptions {
            base: StreamOptions::from_json(value)?,
            reasoning: optional_field(object, "reasoning")?,
            tool_choice: optional_field(object, "toolChoice")?,
            debug: optional_field(object, "debug")?,
        })
    }
}

/// A failed request: the message, and for an HTTP failure the `PiMessagesResponseError` code
/// and diagnostic details.
struct Failure {
    message: String,
    response: Option<(Option<String>, JsonMap)>,
}

impl ProviderError for Failure {
    fn plain(message: String) -> Self {
        Failure::plain(message)
    }
}

impl Failure {
    fn plain(message: impl Into<String>) -> Self {
        Failure {
            message: message.into(),
            response: None,
        }
    }
}

const MAX_DIAGNOSTIC_CHARS: usize = 8192;

fn truncate_diagnostic(value: &str) -> String {
    if jsrt::utf16::len(value) > MAX_DIAGNOSTIC_CHARS {
        format!("{}…", jsrt::utf16::head_lossy(value, MAX_DIAGNOSTIC_CHARS))
    } else {
        value.to_string()
    }
}

const STATUS_REASONS: &[(u16, &str)] = &[
    (200, "OK"),
    (201, "Created"),
    (202, "Accepted"),
    (204, "No Content"),
    (301, "Moved Permanently"),
    (302, "Found"),
    (304, "Not Modified"),
    (307, "Temporary Redirect"),
    (308, "Permanent Redirect"),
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

fn status_text(status: u16) -> String {
    STATUS_REASONS
        .iter()
        .find(|(code, _)| *code == status)
        .map_or("", |(_, phrase)| *phrase)
        .to_string()
}

/// `createPiMessagesResponseError`.
fn response_failure(model: &Model, url: &str, status: u16, body: &str) -> Failure {
    let error_body = parse_json(body)
        .ok()
        .filter(|parsed| parsed.get("error").is_some_and(JsonValue::is_object));
    let error = error_body.as_ref().and_then(|parsed| parsed.get("error"));
    let message = error
        .and_then(|err| err.get("message"))
        .and_then(JsonValue::as_str);
    let code = error
        .and_then(|err| err.get("code"))
        .and_then(JsonValue::as_str)
        .map(str::to_string);
    let reason = status_text(status);
    let code_suffix = code
        .as_ref()
        .filter(|val| !val.is_empty())
        .map_or_else(String::new, |val| format!(" ({val})"));
    let text = format!("{status} {reason}: {}{code_suffix}", message.unwrap_or(body));

    let mut details = JsonMap::new();
    details.insert("version".into(), JsonValue::from(1u64));
    details.insert("provider".into(), JsonValue::String(model.provider.clone()));
    details.insert("model".into(), JsonValue::String(model.id.clone()));
    details.insert("url".into(), JsonValue::from(url));
    details.insert("status".into(), JsonValue::from(u64::from(status)));
    details.insert("statusText".into(), JsonValue::String(reason));
    if let Some(error) = error {
        details.insert("error".into(), error.clone());
    }
    if error_body.is_none() {
        details.insert("body".into(), JsonValue::String(truncate_diagnostic(body)));
    }
    details.insert("timestampMs".into(), JsonValue::from(jsrt::date::now_ms()));

    Failure {
        message: text,
        response: Some((code, details)),
    }
}

fn rewrite_diagnostic(rewrite: JsonMap) -> AssistantMessageDiagnostic {
    AssistantMessageDiagnostic {
        kind: "pi_messages_rewrite".into(),
        timestamp: jsrt::date::now_ms(),
        error: None,
        details: Some(rewrite),
    }
}

fn response_failure_diagnostic(
    message: String,
    code: Option<String>,
    details: JsonMap,
) -> AssistantMessageDiagnostic {
    AssistantMessageDiagnostic {
        kind: "pi_messages_response_failure".into(),
        timestamp: jsrt::date::now_ms(),
        error: Some(DiagnosticErrorInfo {
            name: Some("PiMessagesResponseError".into()),
            message,
            stack: None,
            code: code.map(JsonValue::String),
        }),
        details: Some(details),
    }
}

/// `createEventConverter`: wire events applied to one partial message.
struct Converter {
    partial: AssistantMessage,
    tool_json: HashMap<usize, String>,
}

fn index_of(event: &JsonValue) -> usize {
    event
        .get("contentIndex")
        .and_then(JsonValue::as_u64)
        .unwrap_or(0) as usize
}

fn str_of(event: &JsonValue, key: &str) -> Option<String> {
    event
        .get(key)
        .and_then(JsonValue::as_str)
        .map(str::to_string)
}

impl Converter {
    fn set(&mut self, index: usize, block: AssistantContent) {
        let content = &mut self.partial.content;
        if index < content.len() {
            content[index] = block;
        } else {
            content.push(block);
        }
    }

    fn finish(&mut self, event: &JsonValue, failed: bool) -> Result<(), String> {
        let fallback = if failed {
            StopReason::Error
        } else {
            StopReason::Stop
        };
        self.partial.stop_reason = event
            .get("reason")
            .and_then(|val| StopReason::from_json(val).ok())
            .unwrap_or(fallback);
        self.partial.usage = event
            .get("usage")
            .and_then(|val| Usage::from_json(val).ok())
            .unwrap_or_default();
        self.partial.response_id = str_of(event, "responseId");
        if let Some(level) = str_of(event, "providerThinkingLevel") {
            self.partial.provider_thinking_level = Some(level);
        }
        if let Some(rewrite) = event.get("rewrite").and_then(JsonValue::as_object) {
            let diagnostic = rewrite_diagnostic(rewrite.clone());
            self.partial
                .diagnostics
                .get_or_insert_with(Vec::new)
                .push(diagnostic);
        }
        Ok(())
    }

    fn convert_terminal(
        &mut self,
        event: &JsonValue,
        failed: bool,
    ) -> Result<AssistantMessageEvent, String> {
        self.finish(event, failed)?;
        if failed {
            self.partial.error_message = str_of(event, "errorMessage");
            Ok(AssistantMessageEvent::Error {
                reason: self.partial.stop_reason,
                error: self.partial.clone(),
            })
        } else {
            Ok(AssistantMessageEvent::Done {
                reason: self.partial.stop_reason,
                message: self.partial.clone(),
            })
        }
    }

    fn start_content_block(&mut self, index: usize, thinking: bool) -> AssistantMessageEvent {
        if thinking {
            self.set(
                index,
                AssistantContent::Thinking(ThinkingContent {
                    thinking: String::new(),
                    thinking_signature: None,
                    redacted: None,
                }),
            );
            AssistantMessageEvent::ThinkingStart {
                content_index: index,
                partial: self.partial.clone(),
            }
        } else {
            self.set(
                index,
                AssistantContent::Text(TextContent {
                    text: String::new(),
                    text_signature: None,
                }),
            );
            AssistantMessageEvent::TextStart {
                content_index: index,
                partial: self.partial.clone(),
            }
        }
    }

    fn delta_content_block(
        &mut self,
        index: usize,
        event: &JsonValue,
        thinking: bool,
    ) -> AssistantMessageEvent {
        let delta = str_of(event, "delta").unwrap_or_default();
        if thinking {
            if let Some(AssistantContent::Thinking(block)) = self.partial.content.get_mut(index) {
                block.thinking.push_str(&delta);
            }
            AssistantMessageEvent::ThinkingDelta {
                content_index: index,
                delta,
                partial: self.partial.clone(),
            }
        } else {
            if let Some(AssistantContent::Text(block)) = self.partial.content.get_mut(index) {
                block.text.push_str(&delta);
            }
            AssistantMessageEvent::TextDelta {
                content_index: index,
                delta,
                partial: self.partial.clone(),
            }
        }
    }

    fn end_content_block(
        &mut self,
        index: usize,
        event: &JsonValue,
        thinking: bool,
    ) -> AssistantMessageEvent {
        let content = str_of(event, "content").unwrap_or_default();
        if thinking {
            if let Some(AssistantContent::Thinking(block)) = self.partial.content.get_mut(index) {
                block.thinking = content.clone();
                block.thinking_signature = str_of(event, "contentSignature");
                block.redacted = event.get("redacted").and_then(JsonValue::as_bool);
            }
            AssistantMessageEvent::ThinkingEnd {
                content_index: index,
                content,
                partial: self.partial.clone(),
            }
        } else {
            if let Some(AssistantContent::Text(block)) = self.partial.content.get_mut(index) {
                block.text = content.clone();
                block.text_signature = str_of(event, "contentSignature");
            }
            AssistantMessageEvent::TextEnd {
                content_index: index,
                content,
                partial: self.partial.clone(),
            }
        }
    }

    fn convert_content_event(
        &mut self,
        kind: &str,
        index: usize,
        event: &JsonValue,
    ) -> Option<AssistantMessageEvent> {
        match kind {
            "text_start" => Some(self.start_content_block(index, false)),
            "text_delta" => Some(self.delta_content_block(index, event, false)),
            "text_end" => Some(self.end_content_block(index, event, false)),
            "thinking_start" => Some(self.start_content_block(index, true)),
            "thinking_delta" => Some(self.delta_content_block(index, event, true)),
            "thinking_end" => Some(self.end_content_block(index, event, true)),
            _ => None,
        }
    }

    fn convert_toolcall_start(&mut self, index: usize, event: &JsonValue) -> AssistantMessageEvent {
        self.set(
            index,
            AssistantContent::ToolCall(ToolCall {
                id: str_of(event, "id").unwrap_or_default(),
                name: str_of(event, "toolName").unwrap_or_default(),
                arguments: JsonValue::Object(JsonMap::new()),
                thought_signature: None,
                namespace: None,
            }),
        );
        self.tool_json.insert(index, String::new());
        AssistantMessageEvent::ToolCallStart {
            content_index: index,
            partial: self.partial.clone(),
        }
    }

    fn convert_toolcall_delta(&mut self, index: usize, event: &JsonValue) -> AssistantMessageEvent {
        let delta = str_of(event, "delta").unwrap_or_default();
        let buffer = self.tool_json.entry(index).or_default();
        buffer.push_str(&delta);
        let arguments = parse_streaming_json(buffer);
        if let Some(AssistantContent::ToolCall(call)) = self.partial.content.get_mut(index) {
            call.arguments = arguments;
        }
        AssistantMessageEvent::ToolCallDelta {
            content_index: index,
            delta,
            partial: self.partial.clone(),
        }
    }

    fn convert_toolcall_end(
        &mut self,
        index: usize,
        event: &JsonValue,
    ) -> Result<Option<AssistantMessageEvent>, String> {
        let wire = event
            .get("toolCall")
            .and_then(JsonValue::as_object)
            .cloned()
            .unwrap_or_default();
        let Some(AssistantContent::ToolCall(call)) = self.partial.content.get_mut(index) else {
            return Ok(None);
        };
        let mut merged = call.to_json();
        if let Some(object) = merged.as_object_mut() {
            for (key, value) in wire {
                if key != "type" {
                    object.insert(key, value);
                }
            }
        }
        *call = ToolCall::from_json(&merged).map_err(|err| err.to_string())?;
        let tool_call = call.clone();
        self.tool_json.remove(&index);
        Ok(Some(AssistantMessageEvent::ToolCallEnd {
            content_index: index,
            tool_call,
            partial: self.partial.clone(),
        }))
    }

    fn convert_toolcall_event(
        &mut self,
        kind: &str,
        index: usize,
        event: &JsonValue,
    ) -> Result<Option<AssistantMessageEvent>, String> {
        match kind {
            "toolcall_start" => Ok(Some(self.convert_toolcall_start(index, event))),
            "toolcall_delta" => Ok(Some(self.convert_toolcall_delta(index, event))),
            "toolcall_end" => self.convert_toolcall_end(index, event),
            _ => Ok(None),
        }
    }

    /// One wire event as a stream event; `Ok(None)` for nothing to emit.
    fn convert(&mut self, event: &JsonValue) -> Result<Option<AssistantMessageEvent>, String> {
        let index = index_of(event);
        let kind = event
            .get("type")
            .and_then(JsonValue::as_str)
            .unwrap_or_default();
        match kind {
            "done" => self.convert_terminal(event, false).map(Some),
            "error" => self.convert_terminal(event, true).map(Some),
            "start" => Ok(Some(AssistantMessageEvent::Start {
                partial: self.partial.clone(),
            })),
            _ => match self.convert_content_event(kind, index, event) {
                Some(ev) => Ok(Some(ev)),
                None => self.convert_toolcall_event(kind, index, event),
            },
        }
    }
}

/// `parsePiMessagesEvent`: the first `data:` line of a frame, unless `[DONE]`.
fn parse_frame(raw: &str) -> Result<Option<JsonValue>, String> {
    let Some(data) = raw
        .split('\n')
        .find(|line| line.starts_with("data:"))
        .map(|line| jsrt::string::trim(&line[5..]))
    else {
        return Ok(None);
    };
    if data.is_empty() || data == "[DONE]" {
        return Ok(None);
    }
    parse_json(data).map(Some).map_err(|err| err.to_string())
}

fn drain_pi_frames(
    buffer: &mut String,
    on_event: &mut impl FnMut(JsonValue) -> Result<bool, String>,
) -> Result<bool, Failure> {
    while let Some(split) = buffer.find("\n\n") {
        let frame = buffer[..split].to_string();
        buffer.drain(..split + 2);
        if let Some(event) = parse_frame(&frame).map_err(Failure::plain)?
            && on_event(event).map_err(Failure::plain)?
        {
            return Ok(true);
        }
    }
    Ok(false)
}

async fn read_events(
    response: &mut HttpResponse,
    signal: Option<&AbortSignal>,
    mut on_event: impl FnMut(JsonValue) -> Result<bool, String>,
) -> Result<bool, Failure> {
    let mut decoder = Utf8Stream::default();
    let mut buffer = String::new();
    loop {
        let (text, done) = match next_chunk::<Failure>(response.body.as_mut(), signal).await? {
            Some(bytes) => (decoder.push(&bytes), false),
            None => (decoder.finish(), true),
        };
        buffer.push_str(&text);
        buffer = buffer.replace("\r\n", "\n");
        if drain_pi_frames(&mut buffer, &mut on_event)? {
            return Ok(true);
        }
        if done {
            break;
        }
    }
    if !jsrt::string::trim(&buffer).is_empty()
        && let Some(event) = parse_frame(&buffer).map_err(Failure::plain)?
    {
        return on_event(event).map_err(Failure::plain);
    }
    Ok(false)
}

fn resolve_cache_retention(options: &StreamOptions) -> Option<CacheRetention> {
    options.cache_retention.or_else(|| {
        (provider_env_value(CACHE_RETENTION_ENV, options.env.as_ref()).as_deref() == Some("long"))
            .then_some(CacheRetention::Long)
    })
}

fn is_form_unreserved(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'*' | b'-' | b'.' | b'_')
}

fn hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn decode_query_component(raw: &str) -> Vec<u8> {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut cursor = 0;
    while cursor < bytes.len() {
        if bytes[cursor] == b'+' {
            out.push(b' ');
            cursor += 1;
        } else if bytes[cursor] == b'%'
            && cursor + 2 < bytes.len()
            && let (Some(high), Some(low)) =
                (hex_nibble(bytes[cursor + 1]), hex_nibble(bytes[cursor + 2]))
        {
            out.push((high << 4) | low);
            cursor += 3;
        } else {
            out.push(bytes[cursor]);
            cursor += 1;
        }
    }
    out
}

fn encode_query_component(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(bytes.len());
    for &byte in bytes {
        if byte == b' ' {
            out.push('+');
        } else if is_form_unreserved(byte) {
            out.push(char::from(byte));
        } else {
            out.push('%');
            out.push(char::from(HEX[usize::from(byte >> 4)]));
            out.push(char::from(HEX[usize::from(byte & 0x0f)]));
        }
    }
    out
}

/// The request URL: `<baseUrl>/messages`, with `?debug=1` when asked.
fn request_url(model: &Model, debug: bool) -> Result<String, String> {
    let trimmed = model.base_url.trim_end_matches('/');
    let raw = format!("{trimmed}/messages");
    let Some((scheme, rest)) = raw.split_once("://") else {
        return Err(format!("Invalid URL: {raw}"));
    };
    if scheme.is_empty() || rest.is_empty() || rest.starts_with('/') {
        return Err(format!("Invalid URL: {raw}"));
    }
    if !debug {
        return Ok(raw);
    }
    let (without_frag, fragment) = match raw.split_once('#') {
        Some((before, frag)) => (before, Some(frag)),
        None => (raw.as_str(), None),
    };
    let (base, query) = match without_frag.split_once('?') {
        Some((before, existing)) => (before, Some(existing)),
        None => (without_frag, None),
    };
    let mut pairs: Vec<String> = Vec::new();
    for pair in query.into_iter().flat_map(|existing| existing.split('&')) {
        if pair.is_empty() {
            continue;
        }
        let (raw_key, raw_val) = pair.split_once('=').unwrap_or((pair, ""));
        let key_bytes = decode_query_component(raw_key);
        if key_bytes == b"debug" {
            continue;
        }
        let val_bytes = decode_query_component(raw_val);
        pairs.push(format!(
            "{}={}",
            encode_query_component(&key_bytes),
            encode_query_component(&val_bytes)
        ));
    }
    pairs.push("debug=1".into());
    let mut rebuilt = format!("{base}?{}", pairs.join("&"));
    if let Some(frag) = fragment {
        rebuilt.push('#');
        rebuilt.push_str(frag);
    }
    Ok(rebuilt)
}

fn payload(model: &Model, context: &TranscriptContext, options: &PiMessagesOptions) -> JsonValue {
    let base = &options.base;
    let mut request_options = JsonMap::new();
    if let Some(temperature) = base.temperature {
        request_options.insert("temperature".into(), JsonValue::from(temperature));
    }
    if let Some(max_tokens) = base.max_tokens {
        request_options.insert("maxTokens".into(), JsonValue::from(max_tokens));
    }
    if let Some(reasoning) = &options.reasoning {
        request_options.insert("reasoning".into(), JsonValue::String(reasoning.clone()));
    }
    if let Some(retention) = resolve_cache_retention(base) {
        request_options.insert("cacheRetention".into(), retention.to_json());
    }
    if let Some(session) = &base.session_id {
        request_options.insert("sessionId".into(), JsonValue::String(session.clone()));
    }
    if let Some(choice) = &options.tool_choice {
        request_options.insert("toolChoice".into(), choice.clone());
    }

    let mut body = JsonMap::new();
    body.insert("model".into(), JsonValue::String(model.id.clone()));
    body.insert("context".into(), context.to_json());
    body.insert("options".into(), JsonValue::Object(request_options));
    JsonValue::Object(body)
}

fn build_request(
    model: &Model,
    context: &TranscriptContext,
    options: &PiMessagesOptions,
) -> Result<(String, HttpRequest), Failure> {
    let base = &options.base;
    let api_key = base
        .api_key
        .clone()
        .filter(|key| !key.is_empty())
        .ok_or_else(|| {
            Failure::plain(format!(
                "No API key provided for provider \"{}\"",
                model.provider
            ))
        })?;
    let url = request_url(model, options.debug == Some(true)).map_err(Failure::plain)?;
    let mut body = payload(model, context, options);
    if let Some(next) = base.on_payload.as_ref().and_then(|hook| hook(&body, model)) {
        body = next;
    }

    let mut headers = HeaderMap::new();
    headers.insert("authorization".into(), format!("Bearer {api_key}"));
    headers.insert("accept".into(), "text/event-stream".into());
    headers.insert("content-type".into(), "application/json".into());
    for (name, value) in base.headers.iter().flatten() {
        if let Some(value) = value {
            headers.insert(name.to_ascii_lowercase(), value.clone());
        }
    }

    let request = HttpRequest {
        method: "POST".into(),
        url: url.clone(),
        headers,
        body: stringify_exact(&body),
    };
    Ok((url, request))
}

struct SendOrCancel<F, C> {
    send: Pin<Box<F>>,
    cancel: Pin<Box<C>>,
}

impl<F: Future, C: Future<Output = ()>> Future for SendOrCancel<F, C> {
    type Output = Option<F::Output>;

    fn poll(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();
        if let Poll::Ready(val) = this.send.as_mut().poll(context) {
            return Poll::Ready(Some(val));
        }
        if let Poll::Ready(()) = this.cancel.as_mut().poll(context) {
            return Poll::Ready(None);
        }
        Poll::Pending
    }
}

async fn send_cancellable(
    transport: &dyn Transport,
    request: HttpRequest,
    signal: Option<&AbortSignal>,
) -> Result<HttpResponse, Failure> {
    let outcome = SendOrCancel {
        send: Box::pin(transport.send(request)),
        cancel: Box::pin(cancelled(signal)),
    }
    .await;
    match outcome {
        Some(sent) => sent.map_err(Failure::plain),
        None => Err(Failure::aborted()),
    }
}

async fn drive(
    model: &Model,
    context: &TranscriptContext,
    options: &PiMessagesOptions,
    transport: &dyn Transport,
    converter: &mut Converter,
    sink: &mut EventSink<'_>,
) -> Result<(), Failure> {
    let signal = options.base.signal();
    let (url, request) = build_request(model, context, options)?;
    if is_aborted(signal) {
        return Err(Failure::aborted());
    }
    let mut response = send_cancellable(transport, request, signal).await?;
    if !(200..300).contains(&response.status) {
        let text = response.read_text().await;
        return Err(response_failure(model, &url, response.status, &text));
    }
    let terminal = read_events(&mut response, signal, |wire| {
        let Some(event) = converter.convert(&wire)? else {
            return Ok(false);
        };
        sink(&event);
        Ok(matches!(
            event,
            AssistantMessageEvent::Done { .. } | AssistantMessageEvent::Error { .. }
        ))
    })
    .await?;
    if terminal {
        Ok(())
    } else {
        Err(Failure::plain(format!(
            "{} stream ended without a terminal event",
            model.provider
        )))
    }
}

/// Stream one response. A terminal `done`/`error` from the backend ends the stream; every
/// failure ends with an `error` event carrying a fresh message (no partial content).
pub async fn stream(
    model: &Model,
    context: &TranscriptContext,
    options: &PiMessagesOptions,
    transport: &dyn Transport,
    sink: &mut EventSink<'_>,
) -> AssistantMessage {
    let mut converter = Converter {
        partial: AssistantMessage::pending(model, jsrt::date::now_ms()),
        tool_json: HashMap::new(),
    };
    let mut last: Option<AssistantMessage> = None;
    let outcome = {
        let mut record = |event: &AssistantMessageEvent| {
            if let AssistantMessageEvent::Done { message, .. }
            | AssistantMessageEvent::Error { error: message, .. } = event
            {
                last = Some(message.clone());
            }
            sink(event);
        };
        drive(
            model,
            context,
            options,
            transport,
            &mut converter,
            &mut record,
        )
        .await
    };

    match outcome {
        Ok(()) => last.unwrap_or(converter.partial),
        Err(failure) => {
            let aborted = is_aborted(options.base.signal());
            let mut message = AssistantMessage::pending(model, jsrt::date::now_ms());
            message.stop_reason = if aborted {
                StopReason::Aborted
            } else {
                StopReason::Error
            };
            message.error_message = Some(failure.message.clone());
            if !aborted && let Some((code, details)) = failure.response {
                let diag = response_failure_diagnostic(failure.message, code, details);
                message.diagnostics = Some(vec![diag]);
            }
            let reason = message.stop_reason;
            sink(&AssistantMessageEvent::Error {
                reason,
                error: message.clone(),
            });
            message
        }
    }
}

/// `streamSimple`: the simple options as they are, plus `reasoning` and `toolChoice`.
pub async fn stream_simple(
    model: &Model,
    context: &TranscriptContext,
    options: &SimpleStreamOptions,
    transport: &dyn Transport,
    sink: &mut EventSink<'_>,
) -> AssistantMessage {
    let options = PiMessagesOptions {
        base: options.base.clone(),
        reasoning: options.reasoning.clone(),
        tool_choice: options.tool_choice.clone().map(JsonValue::String),
        debug: None,
    };
    stream(model, context, &options, transport, sink).await
}
