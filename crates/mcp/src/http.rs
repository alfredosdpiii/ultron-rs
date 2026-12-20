//! Streamable HTTP transport (`transports/streamable-http.ts`): JSON-RPC over POST, answered with
//! JSON or an SSE stream; the session id and protocol version travel as headers; a
//! server-to-client GET stream opens after initialization and reconnects with backoff; a response
//! stream that drops before its answer is resumed with GET and `Last-Event-ID`; close ends the
//! session with DELETE.
//!
//! HTTP failures are [`Error::Http`]; network failures (`TypeError` from fetch) have status 0.

use crate::json_object;
use crate::jsonrpc::{Error, HttpErrorKind, INTERNAL_ERROR, is_request, parse_message};
use crate::net::{HttpClient, HttpResponse};
use crate::stdio::DEFAULT_MAX_MESSAGE_BYTES;
use crate::{Incoming, Sink, Transport};
use ai_types::net::ProxyEnv;
use jsrt::sync;
use std::io::Read;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use ultron_http::Method;
use ultron_json::JsonValue;

const MAX_ERROR_BODY_BYTES: usize = 8 * 1024;
const ERROR_MESSAGE_BODY_CHARS: usize = 500;

type BaseHeaders = (Vec<(String, String)>, Option<String>);

#[derive(Debug, Clone, PartialEq)]
pub struct SseEvent {
    pub event: Option<String>,
    pub data: String,
    pub id: Option<String>,
}

/// What the SSE parser reports, in stream order.
#[derive(Debug, Clone, PartialEq)]
pub enum SseItem {
    Event(SseEvent),
    Id(String),
    Retry(u64),
}

/// Incremental `text/event-stream` parser (`consumeSseStream`). Feed bytes, then `finish`.
pub struct SseParser {
    max_event_bytes: usize,
    buffered: Vec<u8>,
    event: Option<String>,
    id: Option<String>,
    data: Vec<String>,
    data_bytes: usize,
}

impl SseParser {
    pub fn new(max_event_bytes: usize) -> Self {
        Self {
            max_event_bytes,
            buffered: Vec::new(),
            event: None,
            id: None,
            data: Vec::new(),
            data_bytes: 0,
        }
    }

    fn too_big(&self) -> String {
        format!("MCP SSE event exceeds {} bytes", self.max_event_bytes)
    }

    fn dispatch(&mut self, out: &mut Vec<SseItem>) {
        let event = self.event.take();
        let id = self.id.take();
        if self.data.is_empty() {
            return;
        }
        out.push(SseItem::Event(SseEvent {
            event: event.filter(|kind| !kind.is_empty()),
            data: self.data.join("\n"),
            id: id.filter(|item| !item.is_empty()),
        }));
        self.data.clear();
        self.data_bytes = 0;
    }

    fn apply_field(&mut self, field: &str, value: &str, out: &mut Vec<SseItem>) -> Result<(), String> {
        match field {
            "data" => {
                self.data_bytes += value.len() + usize::from(!self.data.is_empty());
                if self.data_bytes > self.max_event_bytes {
                    return Err(self.too_big());
                }
                self.data.push(value.into());
            }
            "event" => self.event = Some(value.into()),
            "id" if !value.contains('\0') => {
                self.id = Some(value.into());
                out.push(SseItem::Id(value.into()));
            }
            "retry" if !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit()) => {
                out.push(SseItem::Retry(value.parse().unwrap_or(u64::MAX)));
            }
            _ => {}
        }
        Ok(())
    }

    fn line(&mut self, raw: &str, out: &mut Vec<SseItem>) -> Result<(), String> {
        let line = raw.strip_suffix('\r').unwrap_or(raw);
        if line.is_empty() {
            self.dispatch(out);
            return Ok(());
        }
        if line.starts_with(':') {
            return Ok(());
        }
        let (field, value) = match line.find(':') {
            Some(colon) => (&line[..colon], &line[colon + 1..]),
            None => (line, ""),
        };
        let value = value.strip_prefix(' ').unwrap_or(value);
        self.apply_field(field, value, out)
    }

    pub fn feed(&mut self, bytes: &[u8]) -> Result<Vec<SseItem>, String> {
        let mut out = Vec::new();
        self.buffered.extend_from_slice(bytes);
        while let Some(newline) = self.buffered.iter().position(|&byte| byte == b'\n') {
            let line: Vec<u8> = self.buffered.drain(..=newline).take(newline).collect();
            self.line(&String::from_utf8_lossy(&line), &mut out)?;
        }
        if self.buffered.len() > self.max_event_bytes {
            return Err(self.too_big());
        }
        Ok(out)
    }

    pub fn finish(&mut self) -> Result<Vec<SseItem>, String> {
        let mut out = Vec::new();
        if !self.buffered.is_empty() {
            let rest = std::mem::take(&mut self.buffered);
            self.line(&String::from_utf8_lossy(&rest), &mut out)?;
        }
        self.dispatch(&mut out);
        Ok(out)
    }
}

/// An HTTP failure as the client's error.
pub fn http_failure(
    kind: HttpErrorKind,
    status: u16,
    message: impl Into<String>,
    body: &str,
) -> Error {
    Error::Http {
        kind,
        status,
        message: message.into(),
        body: body.into(),
    }
}

/// `(kind, status)` of an HTTP failure.
pub fn http_error(error: &Error) -> Option<(HttpErrorKind, u16)> {
    match error {
        Error::Http { kind, status, .. } => Some((*kind, *status)),
        _ => None,
    }
}

fn network_error(error: &str) -> Error {
    http_failure(HttpErrorKind::Network, 0, format!("fetch failed: {error}"), "")
}

fn describe_failure(status: u16, body: &str) -> String {
    let text = body.trim();
    let snippet = if text.chars().count() > ERROR_MESSAGE_BODY_CHARS {
        format!(
            "{}...",
            text.chars()
                .take(ERROR_MESSAGE_BODY_CHARS - 3)
                .collect::<String>()
        )
    } else {
        text.to_string()
    };
    let sep = if snippet.is_empty() { "" } else { ": " };
    format!("MCP HTTP request failed with status {status}{sep}{snippet}")
}

fn content_type(response: &HttpResponse) -> Option<String> {
    let value = response.header("content-type")?;
    Some(
        value
            .split(';')
            .next()
            .unwrap_or_default()
            .trim()
            .to_lowercase(),
    )
}

/// What a 401 (or a 403 asking for more scope) hands to the [`AuthProvider`]
/// (`UnauthorizedContext`).
pub struct Unauthorized {
    pub status: u16,
    /// The `WWW-Authenticate` header.
    pub challenge: Option<String>,
    pub server_url: String,
    /// The access token the rejected request carried.
    pub token: Option<String>,
}

/// Supplies bearer tokens to the transport and may refresh them after a 401 (`AuthProvider`). The
/// token is read for every request, so a provider's refreshed credential applies at once.
pub trait AuthProvider: Send + Sync {
    fn token(&self) -> Result<Option<String>, Error>;
    /// After a rejected request: refresh (the request is then retried once), or fail with why not.
    fn on_unauthorized(&self, _context: &Unauthorized) -> Result<(), Error> {
        Err(Error::Other("no refresh".into()))
    }
    /// Whether [`AuthProvider::on_unauthorized`] is implemented: without it a 401 fails the
    /// request at once.
    fn refreshes(&self) -> bool {
        false
    }
}

/// 401, or 403 with an `insufficient_scope` bearer challenge (step-up authorization).
fn needs_authorization(response: &HttpResponse) -> bool {
    match response.status() {
        401 => true,
        403 => response.header("www-authenticate").is_some_and(|header| {
            crate::oauth::parse_www_authenticate(Some(header))
                .error
                .as_deref()
                == Some("insufficient_scope")
        }),
        _ => false,
    }
}

#[derive(Clone, Default)]
pub struct HttpOptions {
    pub url: String,
    pub headers: Vec<(String, String)>,
    /// Open the server-to-client GET stream after initialization. Default (None): true.
    pub open_get_stream: Option<bool>,
    pub max_message_bytes: Option<usize>,
    /// Delay before the first GET stream reconnect, unless the server sent `retry`. Default 1000
    /// ms.
    pub reconnect_initial_delay: Option<Duration>,
    /// Upper bound of the exponential backoff. Default 30 s.
    pub reconnect_max_delay: Option<Duration>,
    /// Consecutive failed reconnects before giving up. Default 5.
    pub reconnect_max_retries: Option<u32>,
    pub auth: Option<Arc<dyn AuthProvider>>,
    /// The proxies requests go through (`Some`: exactly these, from the run's environment;
    /// `None`: this process's environment).
    pub proxy: Option<ProxyEnv>,
}

#[derive(Default)]
struct State {
    started: bool,
    closed: bool,
    session_id: Option<String>,
    protocol_version: Option<String>,
    get_started: bool,
    sink: Option<Sink>,
}

struct Shared {
    options: HttpOptions,
    client: HttpClient,
    state: Mutex<State>,
}

pub struct HttpTransport(Arc<Shared>);

impl HttpTransport {
    pub fn new(options: HttpOptions) -> Self {
        let client = HttpClient::new(options.proxy.as_ref(), None)
            .unwrap_or_else(|_| HttpClient::plain(options.proxy.as_ref(), None));
        HttpTransport(Arc::new(Shared {
            options,
            client,
            state: Mutex::new(State::default()),
        }))
    }

    pub fn session_id(&self) -> Option<String> {
        sync::lock(&self.0.state).session_id.clone()
    }
}

impl Shared {
    fn closed(&self) -> bool {
        sync::lock(&self.state).closed
    }

    fn emit(&self, incoming: Incoming) {
        let sink = sync::lock(&self.state).sink.clone();
        if let Some(sink) = sink {
            sink(incoming);
        }
    }

    /// Headers for a request: configured headers, session headers, and the provider's current
    /// token (returned alongside for a 401 handler).
    fn base_headers(&self) -> Result<BaseHeaders, Error> {
        let mut headers = self.options.headers.clone();
        let state = sync::lock(&self.state);
        if let Some(id) = &state.session_id {
            headers.push(("Mcp-Session-Id".into(), id.clone()));
        }
        if let Some(version) = &state.protocol_version {
            headers.push(("MCP-Protocol-Version".into(), version.clone()));
        }
        drop(state);

        let token = match &self.options.auth {
            Some(auth) => auth.token()?,
            None => None,
        };
        if let Some(token) = &token {
            headers.push(("Authorization".into(), format!("Bearer {token}")));
        }
        Ok((headers, token))
    }

    /// `authorizedFetch`: a 401 (or a 403 asking for more scope) goes to the auth provider once,
    /// and the request is retried with whatever credentials it left behind.
    fn authorized(
        &self,
        method: Method,
        extra_headers: &[(&str, &str)],
        body: Option<Vec<u8>>,
    ) -> Result<HttpResponse, Error> {
        let mut attempt = 0;
        loop {
            let (mut headers, token) = self.base_headers()?;
            for (name, value) in extra_headers {
                headers.push(((*name).to_string(), (*value).to_string()));
            }
            let response = self
                .client
                .send(method.clone(), &self.options.url, &headers, body.clone(), None)
                .map_err(|error| network_error(&error))?;

            let Some(auth) = self.options.auth.as_ref().filter(|provider| provider.refreshes())
            else {
                return Ok(response);
            };
            if attempt > 0 || !needs_authorization(&response) {
                return Ok(response);
            }

            let context = Unauthorized {
                status: response.status(),
                challenge: response.header("www-authenticate").map(String::from),
                server_url: self.options.url.clone(),
                token,
            };
            drop(response);
            auth.on_unauthorized(&context)?;
            attempt += 1;
        }
    }

    fn capture_session(&self, response: &HttpResponse) {
        if let Some(id) = response
            .header("mcp-session-id")
            .filter(|value| !value.is_empty())
        {
            sync::lock(&self.state).session_id = Some(id.into());
        }
    }

    fn check(&self, response: HttpResponse) -> Result<HttpResponse, Error> {
        let status = response.status();
        if response.is_success() {
            return Ok(response);
        }

        let mut bytes = Vec::new();
        drop(response.take(MAX_ERROR_BODY_BYTES as u64).read_to_end(&mut bytes));
        let body = String::from_utf8_lossy(&bytes).into_owned();
        if status == 401 {
            return Err(http_failure(
                HttpErrorKind::AuthRequired,
                401,
                "MCP server requires authentication",
                &body,
            ));
        }
        if status == 404 && sync::lock(&self.state).session_id.is_some() {
            return Err(http_failure(
                HttpErrorKind::SessionExpired,
                404,
                "MCP session expired",
                &body,
            ));
        }
        Err(http_failure(
            HttpErrorKind::Status,
            status,
            describe_failure(status, &body),
            &body,
        ))
    }

    fn handle_sse_item(
        &self,
        item: SseItem,
        cursor: &mut Cursor,
        on_message: &mut dyn FnMut(&JsonValue),
    ) {
        let event = match item {
            SseItem::Id(id) => {
                cursor.last_event_id = Some(id);
                return;
            }
            SseItem::Retry(millis) => {
                cursor.retry_ms = Some(millis);
                return;
            }
            SseItem::Event(event) => event,
        };
        cursor.received = true;
        if event.data.trim().is_empty()
            || event.event.as_deref().is_some_and(|kind| kind != "message")
        {
            return;
        }
        match ultron_json::parse(&event.data)
            .map_err(|error| Error::Other(error.to_string()))
            .and_then(parse_message)
        {
            Ok(message) => {
                on_message(&message);
                self.emit(Incoming::Message(message));
            }
            Err(error) => self.emit(Incoming::Error(error.to_string())),
        }
    }

    /// Reads an SSE body (`consumeSse`), emitting JSON-RPC messages: every `id` field moves the
    /// cursor's last event id, every valid `retry` field its server delay, and an event with data
    /// marks it as having received one.
    fn consume(
        &self,
        mut body: HttpResponse,
        cursor: &mut Cursor,
        on_message: &mut dyn FnMut(&JsonValue),
    ) -> Result<(), Error> {
        let max = self
            .options
            .max_message_bytes
            .unwrap_or(DEFAULT_MAX_MESSAGE_BYTES);
        let mut parser = SseParser::new(max);
        let mut chunk = vec![0u8; 16 * 1024];
        loop {
            if self.closed() {
                return Ok(());
            }
            let count = body.read(&mut chunk).map_err(|error| {
                http_failure(HttpErrorKind::Network, 0, format!("terminated: {error}"), "")
            })?;
            let items = if count == 0 {
                parser.finish()
            } else {
                parser.feed(&chunk[..count])
            }
            .map_err(Error::Other)?;
            for item in items {
                self.handle_sse_item(item, cursor, on_message);
            }
            if count == 0 {
                return Ok(());
            }
        }
    }

    /// Sleeps up to `delay`; false when the transport closed meanwhile.
    fn sleep(&self, delay: Duration) -> bool {
        let end = Instant::now() + delay;
        while Instant::now() < end {
            if self.closed() {
                return false;
            }
            std::thread::sleep(
                Duration::from_millis(20).min(end.saturating_duration_since(Instant::now())),
            );
        }
        !self.closed()
    }

    fn max_delay(&self) -> Duration {
        self.options
            .reconnect_max_delay
            .unwrap_or(Duration::from_secs(30))
    }

    fn max_retries(&self) -> u32 {
        self.options.reconnect_max_retries.unwrap_or(5)
    }

    /// `reconnectDelay`: the server's `retry`, else the initial delay doubled per attempt, capped.
    fn reconnect_delay(&self, attempt: u32, server_delay_ms: Option<u64>) -> Duration {
        if let Some(millis) = server_delay_ms {
            return Duration::from_millis(millis);
        }
        let initial = self
            .options
            .reconnect_initial_delay
            .unwrap_or(Duration::from_secs(1));
        initial
            .saturating_mul(2u32.saturating_pow(attempt))
            .min(self.max_delay())
    }

    /// `openSseStream`: a GET SSE stream, resuming after `last_event_id` (`Last-Event-ID`) when
    /// there is one; `None` when the server answers 405 (no GET stream).
    fn open_sse_stream(&self, last_event_id: Option<&str>) -> Result<Option<HttpResponse>, Error> {
        let mut extra = vec![("accept", "text/event-stream")];
        if let Some(id) = last_event_id {
            extra.push(("last-event-id", id));
        }
        let response = self.authorized(Method::Get, &extra, None)?;
        if response.status() == 405 {
            return Ok(None);
        }
        let response = self.check(response)?;
        self.capture_session(&response);
        if content_type(&response).as_deref() != Some("text/event-stream") {
            let kind = content_type(&response).unwrap_or_else(|| "missing".into());
            return Err(http_failure(
                HttpErrorKind::Status,
                response.status(),
                format!("Unsupported MCP GET response content type: {kind}"),
                "",
            ));
        }
        Ok(Some(response))
    }

    fn emit_response_stream_failure(&self, id: &JsonValue, failure: Option<Error>) {
        if self.closed() {
            return;
        }
        let reason = match failure {
            None => "stream ended without a response".to_string(),
            Some(error) => error.to_string(),
        };
        let error_obj = json_object([
            ("code", JsonValue::from(INTERNAL_ERROR)),
            (
                "message",
                JsonValue::from(format!("MCP response stream failed: {reason}")),
            ),
        ]);
        self.emit(Incoming::Message(json_object([
            ("jsonrpc", JsonValue::from("2.0")),
            ("id", id.clone()),
            ("error", error_obj),
        ])));
    }

    fn consume_response_once(
        &self,
        stream: HttpResponse,
        id: &JsonValue,
        cursor: &mut Cursor,
    ) -> (bool, Option<Error>) {
        let mut answered = false;
        let mut on_message = |msg: &JsonValue| {
            if msg.get("method").is_none() && msg.get("id") == Some(id) {
                answered = true;
            }
        };
        let failure = self.consume(stream, cursor, &mut on_message).err();
        (answered, failure)
    }

    fn can_resume_response_stream(
        &self,
        failure: &Option<Error>,
        cursor: &Cursor,
        attempt: u32,
    ) -> bool {
        !failure.as_ref().is_some_and(|err| !is_retryable(err))
            && cursor.last_event_id.is_some()
            && attempt < self.max_retries()
    }

    fn try_reopen_response_stream(
        &self,
        last_event_id: Option<&str>,
        failure: &mut Option<Error>,
    ) -> Result<Option<HttpResponse>, ()> {
        match self.open_sse_stream(last_event_id) {
            Ok(opened) => Ok(opened),
            Err(error) => {
                let retryable = is_retryable(&error);
                *failure = Some(error);
                if retryable { Ok(None) } else { Err(()) }
            }
        }
    }

    /// `consumeResponseStream`: the SSE stream answering request `id`. When it ends or breaks
    /// before the response and the server assigned event ids, it is resumed with GET and
    /// `Last-Event-ID` (backoff, or the server's `retry`), up to the reconnect limit; an attempt
    /// that delivered events resets the count. Otherwise only this request fails.
    fn consume_response_stream(&self, body: HttpResponse, id: &JsonValue) {
        let mut cursor = Cursor::default();
        let mut stream = Some(body);
        let mut failure: Option<Error> = None;
        let mut attempt: u32 = 0;

        loop {
            if let Some(next_stream) = stream.take() {
                let (answered, err) = self.consume_response_once(next_stream, id, &mut cursor);
                failure = err;
                if answered || self.closed() {
                    return;
                }
            }
            if !self.can_resume_response_stream(&failure, &cursor, attempt) {
                break;
            }
            if cursor.received {
                attempt = 0;
            }
            cursor.received = false;
            let delay = self.reconnect_delay(attempt, cursor.retry_ms);
            attempt += 1;
            if !self.sleep(delay) {
                return;
            }
            let last_id = cursor.last_event_id.as_deref();
            let Ok(opened) = self.try_reopen_response_stream(last_id, &mut failure) else {
                break;
            };
            stream = opened;
        }
        self.emit_response_stream_failure(id, failure);
    }

    fn handle_get_stream_error(&self, error: &Error) -> bool {
        if self.closed() {
            return false;
        }
        if !is_retryable(error) {
            self.emit(Incoming::Error(error.to_string()));
            return false;
        }
        true
    }

    fn poll_get_stream_once(&self, cursor: &mut Cursor, attempt: &mut u32) -> Result<bool, Error> {
        let Some(response) = self.open_sse_stream(cursor.last_event_id.as_deref())? else {
            return Ok(false);
        };
        let opened_at = Instant::now();
        self.consume(response, cursor, &mut |_| {})?;
        if cursor.received || opened_at.elapsed() > self.max_delay() {
            *attempt = 0;
        }
        Ok(true)
    }

    /// The server-to-client GET stream, reopened with backoff (or the server's `retry`) while it
    /// keeps failing transiently, resuming after the last event id it saw.
    fn run_get_stream(self: Arc<Self>) {
        let mut cursor = Cursor::default();
        let mut attempt: u32 = 0;
        while !self.closed() {
            match self.poll_get_stream_once(&mut cursor, &mut attempt) {
                Ok(false) => return,
                Ok(true) => {}
                Err(error) if !self.handle_get_stream_error(&error) => return,
                Err(_) => {}
            }
            cursor.received = false;
            if attempt >= self.max_retries() {
                let message = "MCP server-to-client stream dropped and could not be reopened";
                self.emit(Incoming::Error(message.into()));
                return;
            }
            let delay = self.reconnect_delay(attempt, cursor.retry_ms);
            attempt += 1;
            if !self.sleep(delay) {
                return;
            }
        }
    }
}

/// Where a stream stands for resumption (`StreamCursor`).
#[derive(Default)]
struct Cursor {
    last_event_id: Option<String>,
    retry_ms: Option<u64>,
    received: bool,
}

/// Network failures and transient statuses (408, 429, 5xx) are worth reopening a stream for.
fn is_retryable(error: &Error) -> bool {
    match http_error(error) {
        Some((HttpErrorKind::Network, _)) => true,
        Some((_, status)) => status == 408 || status == 429 || status >= 500,
        None => false,
    }
}

impl HttpTransport {
    fn maybe_start_get_stream(&self, message: &JsonValue) {
        let shared = &self.0;
        let is_initialized = message.get("method").and_then(JsonValue::as_str)
            == Some("notifications/initialized");
        if !is_initialized || shared.options.open_get_stream == Some(false) {
            return;
        }
        let first = {
            let mut state = sync::lock(&shared.state);
            let first = !state.get_started && !state.closed;
            state.get_started = true;
            first
        };
        if first {
            let shared = Arc::clone(shared);
            std::thread::spawn(move || shared.run_get_stream());
        }
    }

    fn emit_json_response(&self, response: HttpResponse) -> Result<(), Error> {
        let bytes = response
            .bytes()
            .map_err(|error| network_error(&error.to_string()))?;
        let text = std::str::from_utf8(&bytes).map_err(|error| Error::Other(error.to_string()))?;
        let body = ultron_json::parse(text).map_err(|error| Error::Other(error.to_string()))?;
        let items = match body {
            JsonValue::Array(items) => items,
            other => vec![other],
        };
        for item in items {
            self.0.emit(Incoming::Message(parse_message(item)?));
        }
        Ok(())
    }

    fn handle_request_response(
        &self,
        message: &JsonValue,
        response: HttpResponse,
        done: std::sync::mpsc::Sender<Result<(), Error>>,
    ) {
        let shared = &self.0;
        let status = response.status();
        let method = message
            .get("method")
            .and_then(JsonValue::as_str)
            .unwrap_or_default();
        if status == 202 || status == 204 {
            drop(done.send(Err(http_failure(
                HttpErrorKind::Status,
                status,
                format!("MCP server accepted request {method} without a response"),
                "",
            ))));
            return;
        }
        match content_type(&response).as_deref() {
            Some("application/json") => {
                drop(done.send(self.emit_json_response(response)));
            }
            Some("text/event-stream") => {
                let id = message.get("id").cloned().unwrap_or(JsonValue::Null);
                drop(done.send(Ok(())));
                shared.consume_response_stream(response, &id);
            }
            other => {
                let kind = other.unwrap_or("missing");
                let err = http_failure(
                    HttpErrorKind::Status,
                    status,
                    format!("Unsupported MCP response content type: {kind}"),
                    "",
                );
                drop(done.send(Err(err)));
            }
        }
    }
}

impl Transport for HttpTransport {
    fn start(&self, sink: Sink) -> Result<(), Error> {
        let mut state = sync::lock(&self.0.state);
        if state.started {
            return Err(Error::Other(
                "MCP Streamable HTTP transport already started".into(),
            ));
        }
        if state.closed {
            return Err(Error::closed());
        }
        state.started = true;
        state.sink = Some(sink);
        Ok(())
    }

    fn set_protocol_version(&self, version: &str) {
        sync::lock(&self.0.state).protocol_version = Some(version.into());
    }

    fn send(&self, message: &JsonValue) -> Result<(), Error> {
        let shared = &self.0;
        {
            let state = sync::lock(&shared.state);
            if !state.started || state.closed {
                return Err(Error::closed());
            }
        }
        let body = message.to_string().into_bytes();
        if !is_request(message) {
            let response = shared.authorized(
                Method::Post,
                &[
                    ("accept", "application/json, text/event-stream"),
                    ("content-type", "application/json"),
                ],
                Some(body),
            )?;
            let response = shared.check(response)?;
            shared.capture_session(&response);
            drop(response);
            self.maybe_start_get_stream(message);
            return Ok(());
        }

        let (tx, rx) = std::sync::mpsc::channel();
        let transport = HttpTransport(Arc::clone(shared));
        let request_message = message.clone();
        std::thread::spawn(move || {
            let response = transport.0.authorized(
                Method::Post,
                &[
                    ("accept", "application/json, text/event-stream"),
                    ("content-type", "application/json"),
                ],
                Some(body),
            );
            let response = match response.and_then(|resp| transport.0.check(resp)) {
                Ok(resp) => resp,
                Err(error) => {
                    drop(tx.send(Err(error)));
                    return;
                }
            };
            transport.0.capture_session(&response);
            transport.handle_request_response(&request_message, response, tx);
        });
        rx.recv().unwrap_or_else(|_| Err(Error::closed()))
    }

    fn close(&self) {
        let shared = &self.0;
        let (started, session) = {
            let mut state = sync::lock(&shared.state);
            if state.closed {
                return;
            }
            state.closed = true;
            (state.started, state.session_id.clone())
        };
        if started
            && session.is_some()
            && let Ok((headers, _)) = shared.base_headers()
        {
            drop(shared.client.send(
                Method::Delete,
                &shared.options.url,
                &headers,
                None,
                Some(Duration::from_secs(1)),
            ));
        }
        shared.emit(Incoming::Closed);
    }
}
