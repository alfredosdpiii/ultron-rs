//! The Codex WebSocket transport (`processWebSocketStream` and its helpers in
//! `api/openai-codex-responses.ts`): one `response.create` message per request on a socket cached
//! per session and ChatGPT account (reused while open, closed after five idle minutes or before
//! the backend's 55-minute connection limit, a busy one never shared), the response events read as
//! SSE events are, and in `websocket-cached`/`auto` mode only the input added since the previous
//! response sent, as `previous_response_id` on the same connection.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

use ai_types::http::{AbortSignal, HeaderMap, Transport, cancelled, is_aborted};
use ai_types::types::{AssistantMessageEvent, Message, Model, OrderedMap, TranscriptContext};
use jsrt::json_parse::parse_json;
use ultron_encoding::Url;
use ultron_json::{JsonEncode, JsonMap, JsonValue, stringify_exact};

use super::{CodexError, aborted_error, map_codex_event};
use crate::openai_responses::{
    ConvertOptions, OPENAI_TOOL_CALL_PROVIDERS, ResponsesRun, TierPricing, ToolOptions,
    convert_responses_messages,
};
use crate::provider::{Select3Outcome, extend_json_map, select_three};
use crate::websocket::{NO_WEBSOCKET, WebSocketConnection, WsEvent};

pub(super) const OPENAI_BETA_RESPONSES_WEBSOCKETS: &str = "responses_websockets=2026-02-06";
const SESSION_WS_CACHE_TTL_MS: u64 = 5 * 60 * 1000;
const SESSION_WS_MAX_AGE_MS: i64 = 55 * 60 * 1000;
const DEFAULT_WS_CONNECT_TIMEOUT_MS: u64 = 15_000;
pub(super) const WS_CONN_LIMIT_CODE: &str = "websocket_connection_limit_reached";
pub(super) const PREVIOUS_RESPONSE_NOT_FOUND_CODE: &str = "previous_response_not_found";
const WS_TOO_BIG_CLOSE_CODE: u16 = 1009;
const NORMAL_CLOSE_CODE: u16 = 1000;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct OpenAICodexWebSocketDebugStats {
    pub requests: u64,
    pub connections_created: u64,
    pub connections_reused: u64,
    pub cached_context_requests: u64,
    pub store_true_requests: u64,
    pub full_context_requests: u64,
    pub delta_requests: u64,
    pub last_input_items: u64,
    pub last_delta_input_items: Option<u64>,
    pub last_previous_response_id: Option<String>,
    pub websocket_failures: u64,
    pub sse_fallbacks: u64,
    pub websocket_fallback_active: Option<bool>,
    pub last_web_socket_error: Option<String>,
}

impl JsonEncode for OpenAICodexWebSocketDebugStats {
    fn to_json(&self) -> JsonValue {
        let mut map = JsonMap::new();
        let counters: [(&str, u64); 10] = [
            ("requests", self.requests),
            ("connectionsCreated", self.connections_created),
            ("connectionsReused", self.connections_reused),
            ("cachedContextRequests", self.cached_context_requests),
            ("storeTrueRequests", self.store_true_requests),
            ("fullContextRequests", self.full_context_requests),
            ("deltaRequests", self.delta_requests),
            ("lastInputItems", self.last_input_items),
            ("websocketFailures", self.websocket_failures),
            ("sseFallbacks", self.sse_fallbacks),
        ];
        for (key, count) in counters {
            map.insert(key.into(), JsonValue::from(count));
        }

        if let Some(items) = self.last_delta_input_items {
            map.insert("lastDeltaInputItems".into(), JsonValue::from(items));
        }
        if let Some(id) = &self.last_previous_response_id {
            map.insert("lastPreviousResponseId".into(), JsonValue::from(id.clone()));
        }
        if let Some(active) = self.websocket_fallback_active {
            map.insert("websocketFallbackActive".into(), JsonValue::from(active));
        }
        if let Some(error) = &self.last_web_socket_error {
            map.insert("lastWebSocketError".into(), JsonValue::from(error.clone()));
        }
        JsonValue::Object(map)
    }
}

/// `CachedWebSocketContinuationState`.
#[derive(Clone)]
struct Continuation {
    last_request_body: JsonMap,
    last_response_id: String,
    last_response_items: Vec<JsonValue>,
}

/// `CachedWebSocketConnection`: the socket is out of the cache while a request uses it (`busy`).
struct Entry {
    id: u64,
    socket: Option<Box<dyn WebSocketConnection>>,
    busy: bool,
    created_at: i64,
    continuation: Option<Continuation>,
    /// Bumped whenever the idle timer is cleared or rescheduled.
    idle_generation: u64,
}

#[derive(Default)]
struct WebSocketState {
    stats: HashMap<String, OpenAICodexWebSocketDebugStats>,
    sse_fallback_sessions: HashSet<String>,
    /// `websocketSessionCache`: session id, then ChatGPT account id.
    cache: HashMap<String, HashMap<String, Entry>>,
    next_id: u64,
}

static WEBSOCKET_STATE: LazyLock<Mutex<WebSocketState>> = LazyLock::new(Mutex::default);
static CLOCK_OFFSET_MS: AtomicI64 = AtomicI64::new(0);

fn state() -> std::sync::MutexGuard<'static, WebSocketState> {
    jsrt::sync::lock(&WEBSOCKET_STATE)
}

/// `Date.now()` for the connection age limit.
fn clock() -> i64 {
    jsrt::date::now_ms() + CLOCK_OFFSET_MS.load(Ordering::SeqCst)
}

/// Moves the clock the connection age limit is measured on (tests: what faking `Date.now` does).
pub fn advance_ws_clock(ms: i64) {
    CLOCK_OFFSET_MS.fetch_add(ms, Ordering::SeqCst);
}

pub fn ws_debug_stats(session_id: &str) -> Option<OpenAICodexWebSocketDebugStats> {
    state().stats.get(session_id).cloned()
}

pub fn reset_ws_debug_stats(session_id: Option<&str>) {
    let mut guard = state();
    match session_id {
        Some(id) => {
            guard.stats.remove(id);
            guard.sse_fallback_sessions.remove(id);
        }
        None => {
            guard.stats.clear();
            guard.sse_fallback_sessions.clear();
        }
    }
}

fn close_detached(mut socket: Box<dyn WebSocketConnection>, reason: &'static str) {
    drop(ultron_async::spawn(async move {
        socket.close(NORMAL_CLOSE_CODE, reason).await;
    }));
}

/// `closeOpenAICodexWebSocketSessions`: close the cached sockets of `session_id`, or of every
/// session.
pub fn close_ws_sessions(session_id: Option<&str>) {
    let removed: Vec<Entry> = {
        let mut guard = state();
        match session_id {
            Some(id) => guard
                .cache
                .remove(id)
                .map_or_else(Vec::new, |accounts| accounts.into_values().collect()),
            None => guard
                .cache
                .drain()
                .flat_map(|(_, accounts)| accounts.into_values())
                .collect(),
        }
    };
    for entry in removed {
        if let Some(socket) = entry.socket {
            close_detached(socket, "debug_close");
        }
    }
}

pub(super) fn is_websocket_sse_fallback_active(session_id: Option<&str>) -> bool {
    session_id.is_some_and(|id| state().sse_fallback_sessions.contains(id))
}

pub(super) fn record_websocket_sse_fallback(session_id: Option<&str>) {
    let Some(id) = session_id else {
        return;
    };
    let mut guard = state();
    let active = guard.sse_fallback_sessions.contains(id);
    let stats = guard.stats.entry(id.to_string()).or_default();
    stats.sse_fallbacks += 1;
    stats.websocket_fallback_active = Some(active);
}

pub(super) fn record_websocket_failure(session_id: Option<&str>, message: &str) {
    let Some(id) = session_id else {
        return;
    };
    let mut guard = state();
    guard.sse_fallback_sessions.insert(id.to_string());
    let stats = guard.stats.entry(id.to_string()).or_default();
    stats.websocket_failures += 1;
    stats.last_web_socket_error = Some(message.to_string());
    stats.websocket_fallback_active = Some(true);
}

/// `resolveCodexWebSocketUrl`: the SSE URL with `wss:`/`ws:`.
pub(super) fn resolve_codex_websocket_url(base_url: &str) -> String {
    let url = super::resolve_codex_url(base_url);
    let url = Url::parse(&url).map_or(url, |parsed| parsed.to_string());
    if let Some(rest) = url.strip_prefix("https:") {
        format!("wss:{rest}")
    } else if let Some(rest) = url.strip_prefix("http:") {
        format!("ws:{rest}")
    } else {
        url
    }
}

/// `connectWebSocket`: open, or fail with the connect timeout (default 15 s; 0 waits forever) or
/// the abort.
async fn connect(
    transport: &dyn Transport,
    url: &str,
    headers: &HeaderMap,
    signal: Option<&AbortSignal>,
    connect_timeout_ms: Option<u64>,
) -> Result<Box<dyn WebSocketConnection>, CodexError> {
    if !transport.websocket_available() {
        return Err(CodexError::Plain(NO_WEBSOCKET.into()));
    }
    if is_aborted(signal) {
        return Err(aborted_error());
    }
    let timeout_ms = connect_timeout_ms.unwrap_or(DEFAULT_WS_CONNECT_TIMEOUT_MS);
    let deadline = async {
        match timeout_ms {
            0 => std::future::pending().await,
            ms => ultron_async::sleep(Duration::from_millis(ms)).await,
        }
    };
    match select_three(
        transport.websocket(url.to_string(), headers.clone()),
        cancelled(signal),
        deadline,
    )
    .await
    {
        Select3Outcome::First(opened) => opened.map_err(CodexError::Plain),
        Select3Outcome::Second(()) => Err(aborted_error()),
        Select3Outcome::Third(()) => Err(CodexError::Plain(format!(
            "WebSocket connect timeout after {timeout_ms}ms"
        ))),
    }
}

struct Slot {
    session: String,
    account: String,
    id: u64,
}

struct Acquired {
    socket: Box<dyn WebSocketConnection>,
    slot: Option<Slot>,
    reused: bool,
    continuation: Option<Continuation>,
}

enum Cached {
    None,
    Expired(Box<dyn WebSocketConnection>),
    Idle(Box<dyn WebSocketConnection>, u64, Option<Continuation>),
    Busy,
}

async fn connect_untracked(
    transport: &dyn Transport,
    url: &str,
    headers: &HeaderMap,
    signal: Option<&AbortSignal>,
    connect_timeout_ms: Option<u64>,
) -> Result<Acquired, CodexError> {
    let socket = connect(transport, url, headers, signal, connect_timeout_ms).await?;
    Ok(Acquired {
        socket,
        slot: None,
        reused: false,
        continuation: None,
    })
}

fn take_cached_entry(session: &str, account: &str) -> Cached {
    let mut guard = state();
    let Some(entry) = guard
        .cache
        .get_mut(session)
        .and_then(|accounts| accounts.get_mut(account))
    else {
        return Cached::None;
    };
    entry.idle_generation += 1;
    if entry.busy {
        return Cached::Busy;
    }
    if clock() - entry.created_at >= SESSION_WS_MAX_AGE_MS {
        let socket = entry.socket.take();
        remove_entry(&mut guard, session, account, None);
        return socket.map_or(Cached::None, Cached::Expired);
    }
    entry.busy = true;
    let id = entry.id;
    let continuation = entry.continuation.take();
    match entry.socket.take() {
        Some(socket) => Cached::Idle(socket, id, continuation),
        None => Cached::None,
    }
}

fn insert_new_entry(session: &str, account: &str) -> Slot {
    let mut guard = state();
    guard.next_id += 1;
    let id = guard.next_id;
    guard.cache.entry(session.to_string()).or_default().insert(
        account.to_string(),
        Entry {
            id,
            socket: None,
            busy: true,
            created_at: clock(),
            continuation: None,
            idle_generation: 0,
        },
    );
    Slot {
        session: session.to_string(),
        account: account.to_string(),
        id,
    }
}

fn reused_acquired(
    socket: Box<dyn WebSocketConnection>,
    session: &str,
    account: &str,
    id: u64,
    continuation: Option<Continuation>,
) -> Acquired {
    Acquired {
        socket,
        slot: Some(Slot {
            session: session.to_string(),
            account: account.to_string(),
            id,
        }),
        reused: true,
        continuation,
    }
}

/// `acquireWebSocket`.
async fn acquire(
    transport: &dyn Transport,
    url: &str,
    headers: &HeaderMap,
    session: Option<&str>,
    account: &str,
    signal: Option<&AbortSignal>,
    connect_timeout_ms: Option<u64>,
) -> Result<Acquired, CodexError> {
    let Some(session) = session else {
        return connect_untracked(transport, url, headers, signal, connect_timeout_ms).await;
    };
    match take_cached_entry(session, account) {
        Cached::Busy => {
            return connect_untracked(transport, url, headers, signal, connect_timeout_ms).await;
        }
        Cached::Expired(mut socket) => {
            socket.close(NORMAL_CLOSE_CODE, "connection_age_limit").await;
        }
        Cached::Idle(mut socket, id, continuation) => {
            if socket.is_open().await {
                return Ok(reused_acquired(socket, session, account, id, continuation));
            }
            socket.close(NORMAL_CLOSE_CODE, "done").await;
            remove_entry(&mut state(), session, account, Some(id));
        }
        Cached::None => {}
    }
    let socket = connect(transport, url, headers, signal, connect_timeout_ms).await?;
    let slot = insert_new_entry(session, account);
    Ok(Acquired {
        socket,
        slot: Some(slot),
        reused: false,
        continuation: None,
    })
}

/// Drop the cache entry of `session`/`account` (only entry `id`, when given).
fn remove_entry(state: &mut WebSocketState, session: &str, account: &str, id: Option<u64>) {
    let Some(accounts) = state.cache.get_mut(session) else {
        return;
    };
    if id.is_none_or(|target| accounts.get(account).is_some_and(|entry| entry.id == target)) {
        accounts.remove(account);
    }
    if accounts.is_empty() {
        state.cache.remove(session);
    }
}

/// `release({ keep })`: a socket kept open goes back to its slot with its continuation, its idle
/// timer started; anything else is closed.
async fn release(mut acquired: Acquired, keep: bool, continuation: Option<Continuation>) {
    let Some(slot) = acquired.slot.take() else {
        acquired.socket.close(NORMAL_CLOSE_CODE, "done").await;
        return;
    };
    if !keep || !acquired.socket.is_open().await {
        acquired.socket.close(NORMAL_CLOSE_CODE, "done").await;
        remove_entry(&mut state(), &slot.session, &slot.account, Some(slot.id));
        return;
    }
    let socket = acquired.socket;
    let kept: Result<u64, Box<dyn WebSocketConnection>> = {
        let mut guard = state();
        match guard
            .cache
            .get_mut(&slot.session)
            .and_then(|accounts| accounts.get_mut(&slot.account))
            .filter(|entry| entry.id == slot.id)
        {
            Some(entry) => {
                entry.socket = Some(socket);
                entry.busy = false;
                entry.continuation = continuation;
                entry.idle_generation += 1;
                Ok(entry.idle_generation)
            }
            None => Err(socket),
        }
    };
    let generation = match kept {
        Ok(generation) => Some(generation),
        Err(mut socket) => {
            socket.close(NORMAL_CLOSE_CODE, "done").await;
            None
        }
    };
    if let Some(generation) = generation {
        schedule_idle_expiry(slot, generation);
    }
}

fn take_idle_expired_socket(
    slot: &Slot,
    generation: u64,
) -> Option<Box<dyn WebSocketConnection>> {
    let mut guard = state();
    let entry = guard
        .cache
        .get_mut(&slot.session)
        .and_then(|accounts| accounts.get_mut(&slot.account))
        .filter(|entry| entry.id == slot.id && !entry.busy && entry.idle_generation == generation);
    let socket = entry.and_then(|entry| entry.socket.take());
    if socket.is_some() {
        remove_entry(&mut guard, &slot.session, &slot.account, Some(slot.id));
    }
    socket
}

fn schedule_idle_expiry(slot: Slot, generation: u64) {
    drop(ultron_async::spawn(async move {
        ultron_async::sleep(Duration::from_millis(SESSION_WS_CACHE_TTL_MS)).await;
        if let Some(mut socket) = take_idle_expired_socket(&slot, generation) {
            socket.close(NORMAL_CLOSE_CODE, "idle_timeout").await;
        }
    }));
}

fn without_input(body: &JsonMap) -> String {
    let mut rest = body.clone();
    rest.remove("input");
    rest.remove("previous_response_id");
    stringify_exact(&JsonValue::Object(rest))
}

fn input_of(body: &JsonMap) -> Vec<JsonValue> {
    body.get("input")
        .and_then(JsonValue::as_array)
        .cloned()
        .unwrap_or_default()
}

/// `getCachedWebSocketInputDelta`: the input added since the previous request and its response, if
/// the request is otherwise the same.
fn input_delta(body: &JsonMap, continuation: &Continuation) -> Option<Vec<JsonValue>> {
    if without_input(body) != without_input(&continuation.last_request_body) {
        return None;
    }
    let current = input_of(body);
    let mut baseline = input_of(&continuation.last_request_body);
    baseline.extend(continuation.last_response_items.iter().cloned());
    if current.len() < baseline.len() {
        return None;
    }
    let prefix = stringify_exact(&JsonValue::Array(current[..baseline.len()].to_vec()));
    if prefix != stringify_exact(&JsonValue::Array(baseline.clone())) {
        return None;
    }
    Some(current[baseline.len()..].to_vec())
}

/// `buildCachedWebSocketRequestBody`: the request to send, and the continuation the entry keeps.
fn cached_request_body(
    body: &JsonMap,
    continuation: Option<Continuation>,
) -> (JsonMap, Option<Continuation>) {
    let Some(continuation) = continuation else {
        return (body.clone(), None);
    };
    match input_delta(body, &continuation) {
        Some(delta) if !continuation.last_response_id.is_empty() => {
            let mut request = body.clone();
            request.insert(
                "previous_response_id".into(),
                JsonValue::from(continuation.last_response_id.clone()),
            );
            request.insert("input".into(), JsonValue::Array(delta));
            (request, Some(continuation))
        }
        _ => (body.clone(), None),
    }
}

/// The text of a message (`decodeWebSocketData`).
fn message_text(event: WsEvent) -> Result<Option<String>, WsEvent> {
    match event {
        WsEvent::Text(text) => Ok(Some(text)),
        WsEvent::Binary(bytes) => Ok(Some(String::from_utf8_lossy(&bytes).into_owned())),
        other => Err(other),
    }
}

/// `extractWebSocketCloseError`.
fn close_error(code: u16, reason: &str) -> CodexError {
    let mut reason_text = if reason.is_empty() {
        String::new()
    } else {
        format!(" {reason}")
    };
    if reason_text.is_empty() && code == WS_TOO_BIG_CLOSE_CODE {
        reason_text = " message too big".into();
    }
    CodexError::Closed {
        message: format!("WebSocket closed {code}{reason_text}")
            .trim()
            .to_string(),
        code,
    }
}

/// What one request needs besides the socket.
pub(super) struct Request<'a> {
    pub url: &'a str,
    pub body: &'a JsonValue,
    pub headers: &'a HeaderMap,
    pub model: &'a Model,
    pub grammar: &'a OrderedMap<String, String>,
    pub service_tier: Option<&'a str>,
    pub idle_timeout_ms: Option<u64>,
    pub connect_timeout_ms: Option<u64>,
    pub cache_session_id: Option<&'a str>,
    pub account_id: &'a str,
    pub transport_kind: &'a str,
    pub signal: Option<&'a AbortSignal>,
}

fn record_request_stats(
    session: &str,
    reused: bool,
    use_cached_context: bool,
    request_body: &JsonMap,
) {
    let mut guard = state();
    let stats = guard.stats.entry(session.to_string()).or_default();
    stats.requests += 1;
    if reused {
        stats.connections_reused += 1;
    } else {
        stats.connections_created += 1;
    }
    if use_cached_context {
        stats.cached_context_requests += 1;
    }
    if request_body.get("store") == Some(&JsonValue::Bool(true)) {
        stats.store_true_requests += 1;
    }
    let items = request_body
        .get("input")
        .and_then(JsonValue::as_array)
        .map_or(0, Vec::len) as u64;
    stats.last_input_items = items;
    match request_body
        .get("previous_response_id")
        .and_then(JsonValue::as_str)
        .filter(|id| !id.is_empty())
    {
        Some(id) => {
            stats.delta_requests += 1;
            stats.last_delta_input_items = Some(items);
            stats.last_previous_response_id = Some(id.to_string());
        }
        None => {
            stats.full_context_requests += 1;
            stats.last_delta_input_items = None;
            stats.last_previous_response_id = None;
        }
    }
}

fn build_next_continuation(
    run: &ResponsesRun<'_, '_>,
    request: &Request<'_>,
    full_body: JsonMap,
    response_id: &str,
) -> Continuation {
    let context = TranscriptContext {
        messages: vec![Message::Assistant(run.output.clone())],
    };
    let items = convert_responses_messages(
        request.model,
        &context,
        &ConvertOptions {
            tool_call_providers: OPENAI_TOOL_CALL_PROVIDERS,
            include_system_prompt: false,
            grammar: request.grammar,
            mid_convo_system: false,
            additional_tools: false,
            tool_search: false,
            tool_options: ToolOptions::default(),
        },
        jsrt::date::now_ms(),
    )
    .unwrap_or_default()
    .into_iter()
    .filter(|item| {
        !matches!(
            item.get("type").and_then(JsonValue::as_str),
            Some("function_call_output" | "custom_tool_call_output")
        )
    })
    .collect();
    Continuation {
        last_request_body: full_body,
        last_response_id: response_id.to_string(),
        last_response_items: items,
    }
}

/// `processWebSocketStream`: `started` turns true with the first response event (when `start` is
/// emitted unless `start_emitted` says it was).
pub(super) async fn process_websocket_stream(
    run: &mut ResponsesRun<'_, '_>,
    transport: &dyn Transport,
    request: &Request<'_>,
    started: &mut bool,
    start_emitted: &mut bool,
) -> Result<(), CodexError> {
    let mut acquired = acquire(
        transport,
        request.url,
        request.headers,
        request.cache_session_id,
        request.account_id,
        request.signal,
        request.connect_timeout_ms,
    )
    .await?;
    let use_cached_context = matches!(request.transport_kind, "websocket-cached" | "auto");
    let full_body = request.body.as_object().cloned().unwrap_or_default();
    let previous = acquired.continuation.take();
    let (request_body, kept) = if use_cached_context && acquired.slot.is_some() {
        cached_request_body(&full_body, previous)
    } else {
        (full_body.clone(), previous)
    };
    if let Some(session) = request.cache_session_id {
        record_request_stats(session, acquired.reused, use_cached_context, &request_body);
    }
    let mut message = JsonMap::new();
    message.insert("type".into(), JsonValue::from("response.create"));
    extend_json_map(&mut message, &request_body);
    let outcome = read_response(
        run,
        acquired.socket.as_mut(),
        request,
        &message,
        started,
        start_emitted,
    )
    .await;
    match outcome {
        Ok(()) => {
            let aborted = is_aborted(request.signal);
            let continuation = match (&run.output.response_id, aborted) {
                (Some(response_id), false) if use_cached_context && acquired.slot.is_some() => {
                    Some(build_next_continuation(run, request, full_body, response_id))
                }
                _ => kept,
            };
            release(acquired, !aborted, continuation).await;
            Ok(())
        }
        Err(error) => {
            release(acquired, false, None).await;
            Err(error)
        }
    }
}

async fn next_ws_event(
    socket: &mut dyn WebSocketConnection,
    idle_timeout_ms: Option<u64>,
    signal: Option<&AbortSignal>,
) -> Result<WsEvent, CodexError> {
    if is_aborted(signal) {
        return Err(aborted_error());
    }
    let idle = async {
        match idle_timeout_ms.filter(|ms| *ms > 0) {
            Some(ms) => ultron_async::sleep(Duration::from_millis(ms)).await,
            None => std::future::pending().await,
        }
    };
    match select_three(socket.next_event(), cancelled(signal), idle).await {
        Select3Outcome::First(event) => Ok(event),
        Select3Outcome::Second(()) => Err(aborted_error()),
        Select3Outcome::Third(()) => {
            socket.close(NORMAL_CLOSE_CODE, "idle_timeout").await;
            Err(CodexError::Plain(format!(
                "WebSocket idle timeout after {}ms",
                idle_timeout_ms.unwrap_or_default()
            )))
        }
    }
}

fn extract_frame_text(event: WsEvent) -> Result<Option<String>, CodexError> {
    match message_text(event) {
        Ok(Some(text)) if text.is_empty() => Ok(None),
        Ok(Some(text)) => Ok(Some(text)),
        Ok(None) => Ok(None),
        Err(WsEvent::Error(message)) => Err(CodexError::Plain(message)),
        Err(WsEvent::Closed { code, reason, .. }) => Err(close_error(code, &reason)),
        Err(_) => Ok(None),
    }
}

fn decode_ws_event(text: &str) -> Result<JsonValue, CodexError> {
    parse_json(text).map_err(|err| {
        let message = jsrt::json::parse(text)
            .err()
            .unwrap_or_else(|| err.to_string());
        CodexError::Protocol(format!("Invalid Codex WebSocket JSON: {message}"))
    })
}

fn mark_started(run: &mut ResponsesRun<'_, '_>, started: &mut bool, start_emitted: &mut bool) {
    if *started {
        return;
    }
    *started = true;
    if !*start_emitted {
        *start_emitted = true;
        run.emit(|partial| AssistantMessageEvent::Start { partial });
    }
}

/// Send the request and read its events until the response completes.
async fn read_response(
    run: &mut ResponsesRun<'_, '_>,
    socket: &mut dyn WebSocketConnection,
    request: &Request<'_>,
    message: &JsonMap,
    started: &mut bool,
    start_emitted: &mut bool,
) -> Result<(), CodexError> {
    let text = stringify_exact(&JsonValue::Object(message.clone()));
    socket.send_text(&text).await;
    loop {
        let raw_event = next_ws_event(socket, request.idle_timeout_ms, request.signal).await?;
        let Some(text) = extract_frame_text(raw_event)? else {
            continue;
        };
        let event = decode_ws_event(&text)?;
        let Some((event, terminal)) = map_codex_event(event, &mut run.output)? else {
            continue;
        };
        mark_started(run, started, start_emitted);
        run.handle(
            &event,
            request.model,
            request.grammar,
            TierPricing::Codex(request.service_tier),
        )
        .map_err(CodexError::Plain)?;
        if terminal {
            break;
        }
    }
    run.terminated().map_err(CodexError::Plain)
}
