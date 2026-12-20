//! The MCP client (`client.ts`): initialize handshake, requests with timeouts, progress and
//! cancellation, paginated lists, tool calls, resources, and the server-to-client requests and
//! notifications.

use crate::json_object;
use crate::jsonrpc::{self, Error, INTERNAL_ERROR, METHOD_NOT_FOUND, id_text, is_id};
use crate::{Incoming, Sink, Transport};
use jsrt::sync;
use std::collections::{HashMap, HashSet};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};
use ultron_json::{JsonMap, JsonValue};

pub const LATEST_PROTOCOL_VERSION: &str = "2025-11-25";
pub const SUPPORTED_PROTOCOL_VERSIONS: [&str; 4] = [
    LATEST_PROTOCOL_VERSION,
    "2025-06-18",
    "2025-03-26",
    "2024-11-05",
];
const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_LIST_PAGES: usize = 1_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnState {
    Idle,
    Connecting,
    Connected,
    Closed,
}

impl ConnState {
    pub fn as_str(self) -> &'static str {
        match self {
            ConnState::Idle => "idle",
            ConnState::Connecting => "connecting",
            ConnState::Connected => "connected",
            ConnState::Closed => "closed",
        }
    }
}

#[derive(Default, Clone)]
pub struct ClientOptions {
    pub name: String,
    pub version: String,
    pub title: Option<String>,
    pub capabilities: JsonMap,
    pub protocol_version: Option<String>,
    /// `Duration::ZERO` disables the timeout. Default: 30 s.
    pub request_timeout: Option<Duration>,
    /// Answered to `roots/list`; also announces the `roots` capability.
    pub roots: Option<Vec<JsonValue>>,
}

pub type ProgressListener = Arc<dyn Fn(&JsonValue) + Send + Sync>;

#[derive(Default, Clone)]
pub struct RequestOptions {
    /// `Duration::ZERO` disables the timeout. Default: the client's.
    pub timeout: Option<Duration>,
    pub cancel: Option<CancelToken>,
    /// Asks the server for progress (`_meta.progressToken`); each notification renews the timeout.
    pub on_progress: Option<ProgressListener>,
}

type CancelCallback = Box<dyn FnOnce(&str) + Send>;

/// An `AbortSignal`: cancelling runs the registered callbacks once with the reason.
#[derive(Clone, Default)]
pub struct CancelToken(Arc<Mutex<(Option<String>, Vec<CancelCallback>)>>);

impl CancelToken {
    pub fn new() -> Self {
        Self::default()
    }

    /// Cancels with `reason` (default `Aborted`); later calls do nothing.
    pub fn cancel(&self, reason: Option<&str>) {
        let callbacks = {
            let mut inner = sync::lock(&self.0);
            if inner.0.is_some() {
                return;
            }
            let reason = reason.unwrap_or("Aborted").to_string();
            inner.0 = Some(reason);
            std::mem::take(&mut inner.1)
        };
        let reason = self.reason().unwrap_or_default();
        for callback in callbacks {
            callback(&reason);
        }
    }

    pub fn reason(&self) -> Option<String> {
        sync::lock(&self.0).0.clone()
    }

    pub fn is_cancelled(&self) -> bool {
        sync::lock(&self.0).0.is_some()
    }

    fn on_cancel(&self, callback: CancelCallback) {
        let mut inner = sync::lock(&self.0);
        match inner.0.clone() {
            Some(reason) => {
                drop(inner);
                callback(&reason);
            }
            None => inner.1.push(callback),
        }
    }
}

/// Handles a server-to-client request; `Ok(JsonValue::Null)` answers `{}`.
pub type RequestHandler =
    Arc<dyn Fn(Option<&JsonValue>, &CancelToken) -> Result<JsonValue, Error> + Send + Sync>;
type NotificationListener = Arc<dyn Fn(Option<&JsonValue>) + Send + Sync>;
type ErrorListener = Arc<dyn Fn(&str) + Send + Sync>;

struct Pending {
    id: JsonValue,
    tx: Sender<Result<JsonValue, Error>>,
    timeout: Duration,
    deadline: Option<Instant>,
    on_progress: Option<ProgressListener>,
    progress_token: Option<String>,
}

struct State {
    conn: ConnState,
    transport: Option<Arc<dyn Transport>>,
    next_id: u64,
    server_info: Option<JsonValue>,
    capabilities: Option<JsonValue>,
    instructions: Option<String>,
    protocol_version: Option<String>,
    pending: HashMap<String, Pending>,
    progress: HashMap<String, String>,
    incoming: HashMap<String, CancelToken>,
}

struct Inner {
    options: ClientOptions,
    state: Mutex<State>,
    handlers: Mutex<HashMap<String, RequestHandler>>,
    notification_listeners: Mutex<HashMap<String, Vec<NotificationListener>>>,
    error_listeners: Mutex<Vec<ErrorListener>>,
    close_listeners: Mutex<Vec<Arc<dyn Fn() + Send + Sync>>>,
}

#[derive(Clone)]
pub struct Client(Arc<Inner>);

fn parse_mcp_error(error: &JsonValue) -> Error {
    Error::Mcp {
        code: error
            .get("code")
            .and_then(JsonValue::as_i64)
            .unwrap_or_default(),
        message: error
            .get("message")
            .and_then(JsonValue::as_str)
            .unwrap_or_default()
            .to_string(),
        data: error.get("data").cloned(),
    }
}

fn format_request_reply(id: JsonValue, outcome: Result<JsonValue, Error>) -> JsonValue {
    match outcome {
        Ok(JsonValue::Null) => json_object([
            ("jsonrpc", JsonValue::from("2.0")),
            ("id", id),
            ("result", JsonValue::Object(JsonMap::new())),
        ]),
        Ok(result) => json_object([
            ("jsonrpc", JsonValue::from("2.0")),
            ("id", id),
            ("result", result),
        ]),
        Err(Error::Mcp {
            code,
            message,
            data,
        }) => {
            let mut err_map = JsonMap::new();
            err_map.insert("code".into(), JsonValue::from(code));
            err_map.insert("message".into(), JsonValue::from(message));
            if let Some(data) = data {
                err_map.insert("data".into(), data);
            }
            json_object([
                ("jsonrpc", JsonValue::from("2.0")),
                ("id", id),
                ("error", JsonValue::Object(err_map)),
            ])
        }
        Err(other) => {
            let err_obj = json_object([
                ("code", JsonValue::from(INTERNAL_ERROR)),
                ("message", JsonValue::from(other.to_string())),
            ]);
            json_object([
                ("jsonrpc", JsonValue::from("2.0")),
                ("id", id),
                ("error", err_obj),
            ])
        }
    }
}

fn request_key_of(id: &JsonValue) -> String {
    id.to_string()
}

fn compute_deadline(timeout: Duration) -> Option<Instant> {
    (!timeout.is_zero()).then(|| Instant::now() + timeout)
}

fn validate_initialize_result(value: &JsonValue) -> Result<(), Error> {
    let info = value.get("serverInfo");
    let valid = value.get("protocolVersion").is_some_and(JsonValue::is_string)
        && value.get("capabilities").is_some_and(JsonValue::is_object)
        && info.is_some_and(JsonValue::is_object)
        && info
            .and_then(|obj| obj.get("name"))
            .is_some_and(JsonValue::is_string)
        && info
            .and_then(|obj| obj.get("version"))
            .is_some_and(JsonValue::is_string)
        && value.get("instructions").is_none_or(JsonValue::is_string);
    if valid {
        Ok(())
    } else {
        Err(Error::invalid("Invalid MCP initialize result"))
    }
}

type Page = (Vec<JsonValue>, Option<String>);

fn validate_list_page(
    method: &str,
    list_key: &str,
    value: &JsonValue,
    is_item: fn(&JsonMap) -> bool,
) -> Result<Page, Error> {
    let Some(items) = value.get(list_key).and_then(JsonValue::as_array) else {
        return Err(Error::invalid(format!("Invalid MCP {method} result")));
    };
    if !items
        .iter()
        .all(|item| item.as_object().is_some_and(is_item))
    {
        return Err(Error::invalid(format!(
            "Invalid entry in MCP {method} result"
        )));
    }
    let cursor = match value.get("nextCursor") {
        None | Some(JsonValue::Null) => None,
        Some(JsonValue::String(text)) if text.is_empty() => None,
        Some(JsonValue::String(text)) => Some(text.clone()),
        Some(_) => return Err(Error::invalid(format!("Invalid MCP {method} cursor"))),
    };
    Ok((items.clone(), cursor))
}

fn optional_string(item: &JsonMap, field: &str) -> bool {
    item.get(field).is_none_or(JsonValue::is_string)
}

fn is_tool(tool: &JsonMap) -> bool {
    tool.get("name").is_some_and(JsonValue::is_string)
        && tool.get("inputSchema").is_some_and(JsonValue::is_object)
}

fn is_resource(resource: &JsonMap) -> bool {
    resource.get("uri").is_some_and(JsonValue::is_string) && optional_string(resource, "name")
}

fn is_resource_template(template: &JsonMap) -> bool {
    template
        .get("uriTemplate")
        .is_some_and(JsonValue::is_string)
        && optional_string(template, "name")
}

/// `{ ...item, name: item.name ?? item[fallback] }`.
fn with_name(mut item: JsonValue, fallback: &str) -> JsonValue {
    if let Some(map) = item.as_object_mut() {
        let name = match map.get("name") {
            Some(name) if !name.is_null() => name.clone(),
            _ => map.get(fallback).cloned().unwrap_or(JsonValue::Null),
        };
        map.insert("name".into(), name);
    }
    item
}

fn page_value(list_key: &str, items: Vec<JsonValue>, cursor: Option<String>) -> JsonValue {
    let mut page = JsonMap::new();
    page.insert(list_key.into(), JsonValue::Array(items));
    if let Some(cursor) = cursor {
        page.insert("nextCursor".into(), JsonValue::String(cursor));
    }
    JsonValue::Object(page)
}

fn validate_read_resource_result(value: JsonValue) -> Result<JsonValue, Error> {
    let Some(contents) = value.get("contents").and_then(JsonValue::as_array) else {
        return Err(Error::invalid("Invalid MCP resources/read result"));
    };
    let valid = |item: &JsonValue| {
        item.get("uri").is_some_and(JsonValue::is_string)
            && (item.get("text").is_some_and(JsonValue::is_string)
                || item.get("blob").is_some_and(JsonValue::is_string))
    };
    if !contents.iter().all(valid) {
        return Err(Error::invalid(
            "Invalid contents in MCP resources/read result",
        ));
    }
    Ok(value)
}

/// `content` is required by the spec, but servers that only return `structuredContent` omit it.
fn validate_call_tool_result(value: JsonValue) -> Result<JsonValue, Error> {
    let JsonValue::Object(mut map) = value else {
        return Err(Error::invalid("Invalid MCP tools/call result"));
    };
    if map.get("content").is_some_and(|item| !item.is_array()) {
        return Err(Error::invalid("Invalid MCP tools/call result"));
    }
    if map
        .get("structuredContent")
        .is_some_and(|item| !item.is_object())
    {
        return Err(Error::invalid(
            "Invalid MCP tools/call structured content",
        ));
    }
    if !map.contains_key("content") {
        map.insert("content".into(), JsonValue::Array(Vec::new()));
    }
    Ok(JsonValue::Object(map))
}

impl Client {
    pub fn new(options: ClientOptions) -> Self {
        let mut handlers: HashMap<String, RequestHandler> = HashMap::new();
        handlers.insert(
            "ping".into(),
            Arc::new(|_, _| Ok(JsonValue::Object(JsonMap::new()))),
        );
        if let Some(roots) = options.roots.clone() {
            handlers.insert(
                "roots/list".into(),
                Arc::new(move |_, _| {
                    Ok(json_object([("roots", JsonValue::Array(roots.clone()))]))
                }),
            );
        }

        Client(Arc::new(Inner {
            options,
            state: Mutex::new(State {
                conn: ConnState::Idle,
                transport: None,
                next_id: 1,
                server_info: None,
                capabilities: None,
                instructions: None,
                protocol_version: None,
                pending: HashMap::new(),
                progress: HashMap::new(),
                incoming: HashMap::new(),
            }),
            handlers: Mutex::new(handlers),
            notification_listeners: Mutex::new(HashMap::new()),
            error_listeners: Mutex::new(Vec::new()),
            close_listeners: Mutex::new(Vec::new()),
        }))
    }

    pub fn connection_state(&self) -> ConnState {
        sync::lock(&self.0.state).conn
    }

    pub fn server_info(&self) -> Option<JsonValue> {
        sync::lock(&self.0.state).server_info.clone()
    }

    pub fn server_capabilities(&self) -> Option<JsonValue> {
        sync::lock(&self.0.state).capabilities.clone()
    }

    pub fn instructions(&self) -> Option<String> {
        sync::lock(&self.0.state).instructions.clone()
    }

    pub fn protocol_version(&self) -> Option<String> {
        sync::lock(&self.0.state).protocol_version.clone()
    }

    pub fn set_request_handler(&self, method: &str, handler: RequestHandler) {
        sync::lock(&self.0.handlers).insert(method.into(), handler);
    }

    pub fn on_notification(
        &self,
        method: &str,
        listener: impl Fn(Option<&JsonValue>) + Send + Sync + 'static,
    ) {
        sync::lock(&self.0.notification_listeners)
            .entry(method.into())
            .or_default()
            .push(Arc::new(listener));
    }

    pub fn on_error(&self, listener: impl Fn(&str) + Send + Sync + 'static) {
        sync::lock(&self.0.error_listeners).push(Arc::new(listener));
    }

    /// Called once when the connection closes, whether the transport dropped or `close()` was
    /// called.
    pub fn on_close(&self, listener: impl Fn() + Send + Sync + 'static) {
        sync::lock(&self.0.close_listeners).push(Arc::new(listener));
    }

    /// Starts the transport, runs the `initialize` handshake, and returns the server's initialize
    /// result.
    pub fn connect(&self, transport: Arc<dyn Transport>) -> Result<JsonValue, Error> {
        {
            let mut state = sync::lock(&self.0.state);
            if state.conn != ConnState::Idle {
                return Err(Error::Other(format!(
                    "Cannot connect MCP client in {} state",
                    state.conn.as_str()
                )));
            }
            state.conn = ConnState::Connecting;
            state.transport = Some(transport.clone());
        }

        let weak: Weak<Inner> = Arc::downgrade(&self.0);
        let sink: Sink = Arc::new(move |event| {
            if let Some(inner) = weak.upgrade() {
                Client(inner).handle_incoming(event);
            }
        });
        let result = self.handshake(&transport, sink);
        if result.is_err() {
            self.close();
        }
        result
    }

    fn handshake(&self, transport: &Arc<dyn Transport>, sink: Sink) -> Result<JsonValue, Error> {
        transport.start(sink)?;
        let options = &self.0.options;
        let mut capabilities = options.capabilities.clone();
        if options.roots.is_some() && !capabilities.contains_key("roots") {
            capabilities.insert("roots".into(), JsonValue::Object(JsonMap::new()));
        }

        let mut client_info = JsonMap::new();
        client_info.insert("name".into(), JsonValue::from(options.name.as_str()));
        client_info.insert("version".into(), JsonValue::from(options.version.as_str()));
        if let Some(title) = &options.title {
            client_info.insert("title".into(), JsonValue::from(title.as_str()));
        }

        let requested_version = options
            .protocol_version
            .as_deref()
            .unwrap_or(LATEST_PROTOCOL_VERSION);
        let params = json_object([
            ("protocolVersion", JsonValue::from(requested_version)),
            ("capabilities", JsonValue::Object(capabilities)),
            ("clientInfo", JsonValue::Object(client_info)),
        ]);

        let result =
            self.request_internal("initialize", Some(params), RequestOptions::default(), true)?;
        validate_initialize_result(&result)?;

        let version = result
            .get("protocolVersion")
            .and_then(JsonValue::as_str)
            .unwrap_or_default()
            .to_string();
        if !SUPPORTED_PROTOCOL_VERSIONS.contains(&version.as_str()) {
            return Err(Error::Other(format!(
                "MCP server selected unsupported protocol version {version}"
            )));
        }

        {
            let mut state = sync::lock(&self.0.state);
            state.protocol_version = Some(version.clone());
            state.server_info = result.get("serverInfo").cloned();
            state.capabilities = result.get("capabilities").cloned();
            state.instructions = result
                .get("instructions")
                .and_then(JsonValue::as_str)
                .map(str::to_string);
        }

        transport.set_protocol_version(&version);
        self.notify_internal("notifications/initialized", None, true)?;
        let mut state = sync::lock(&self.0.state);
        if state.conn != ConnState::Connecting {
            return Err(Error::closed());
        }
        state.conn = ConnState::Connected;
        Ok(result)
    }

    pub fn request(
        &self,
        method: &str,
        params: Option<JsonValue>,
        options: RequestOptions,
    ) -> Result<JsonValue, Error> {
        self.request_internal(method, params, options, false)
    }

    pub fn notify(&self, method: &str, params: Option<JsonValue>) -> Result<(), Error> {
        self.notify_internal(method, params, false)
    }

    pub fn ping(&self, options: RequestOptions) -> Result<(), Error> {
        self.request("ping", None, options).map(drop)
    }

    pub fn list_tools(&self, options: RequestOptions) -> Result<Vec<JsonValue>, Error> {
        self.list_all("tools/list", "tools", is_tool, options)
    }

    /// Every resource, following `nextCursor` through all pages.
    pub fn list_resources(&self, options: RequestOptions) -> Result<Vec<JsonValue>, Error> {
        let items = self.list_all("resources/list", "resources", is_resource, options)?;
        Ok(items
            .into_iter()
            .map(|item| with_name(item, "uri"))
            .collect())
    }

    /// One page of resources: `{ resources, nextCursor? }`.
    pub fn list_resources_page(
        &self,
        cursor: Option<&str>,
        options: RequestOptions,
    ) -> Result<JsonValue, Error> {
        let (items, next) =
            self.list_page("resources/list", "resources", is_resource, cursor, options)?;
        let items = items
            .into_iter()
            .map(|item| with_name(item, "uri"))
            .collect();
        Ok(page_value("resources", items, next))
    }

    pub fn list_resource_templates(
        &self,
        options: RequestOptions,
    ) -> Result<Vec<JsonValue>, Error> {
        let items = self.list_all(
            "resources/templates/list",
            "resourceTemplates",
            is_resource_template,
            options,
        )?;
        Ok(items
            .into_iter()
            .map(|item| with_name(item, "uriTemplate"))
            .collect())
    }

    pub fn read_resource(&self, uri: &str, options: RequestOptions) -> Result<JsonValue, Error> {
        let params = json_object([("uri", JsonValue::from(uri))]);
        validate_read_resource_result(self.request("resources/read", Some(params), options)?)
    }

    pub fn call_tool(
        &self,
        name: &str,
        args: Option<JsonValue>,
        options: RequestOptions,
    ) -> Result<JsonValue, Error> {
        let mut params = JsonMap::new();
        params.insert("name".into(), JsonValue::from(name));
        if let Some(args) = args {
            params.insert("arguments".into(), args);
        }
        validate_call_tool_result(self.request(
            "tools/call",
            Some(JsonValue::Object(params)),
            options,
        )?)
    }

    fn list_page(
        &self,
        method: &str,
        list_key: &str,
        is_item: fn(&JsonMap) -> bool,
        cursor: Option<&str>,
        options: RequestOptions,
    ) -> Result<Page, Error> {
        let params = cursor.map(|token| json_object([("cursor", JsonValue::from(token))]));
        validate_list_page(method, list_key, &self.request(method, params, options)?, is_item)
    }

    fn list_all(
        &self,
        method: &str,
        list_key: &str,
        is_item: fn(&JsonMap) -> bool,
        options: RequestOptions,
    ) -> Result<Vec<JsonValue>, Error> {
        let mut items = Vec::new();
        let mut cursors = HashSet::new();
        let mut cursor: Option<String> = None;
        for _ in 0..MAX_LIST_PAGES {
            let (page, next) =
                self.list_page(method, list_key, is_item, cursor.as_deref(), options.clone())?;
            items.extend(page);
            let Some(next) = next else {
                return Ok(items);
            };
            if !cursors.insert(next.clone()) {
                return Err(Error::Other(format!(
                    "MCP {method} returned duplicate cursor: {next}"
                )));
            }
            cursor = Some(next);
        }
        Err(Error::Other(format!(
            "MCP {method} exceeded {MAX_LIST_PAGES} pages"
        )))
    }

    /// Closes the connection: in-flight requests fail with `McpConnectionClosedError`, then the
    /// transport closes.
    pub fn close(&self) {
        let transport = sync::lock(&self.0.state).transport.take();
        self.mark_closed(Error::closed());
        if let Some(transport) = transport {
            transport.close();
        }
    }

    fn require_transport(&self, allow_connecting: bool) -> Result<Arc<dyn Transport>, Error> {
        let state = sync::lock(&self.0.state);
        match &state.transport {
            Some(transport)
                if state.conn == ConnState::Connected
                    || (allow_connecting && state.conn == ConnState::Connecting) =>
            {
                Ok(transport.clone())
            }
            _ => Err(Error::ConnectionClosed(format!(
                "MCP client is {}",
                state.conn.as_str()
            ))),
        }
    }

    fn attach_progress_token(params: Option<JsonValue>, id: &JsonValue) -> Option<JsonValue> {
        let mut map = match params {
            Some(JsonValue::Object(map)) => map,
            _ => JsonMap::new(),
        };
        let mut meta = match map.get("_meta") {
            Some(JsonValue::Object(meta)) => meta.clone(),
            _ => JsonMap::new(),
        };
        meta.insert("progressToken".into(), id.clone());
        map.insert("_meta".into(), JsonValue::Object(meta));
        Some(JsonValue::Object(map))
    }

    fn register_pending_request(
        &self,
        method: &str,
        params: Option<JsonValue>,
        options: &RequestOptions,
        timeout: Duration,
        tx: mpsc::Sender<Result<JsonValue, Error>>,
    ) -> (JsonValue, JsonValue) {
        let mut state = sync::lock(&self.0.state);
        let id = JsonValue::from(state.next_id);
        state.next_id += 1;
        let progress_token = options.on_progress.is_some().then(|| request_key_of(&id));
        let params = if progress_token.is_some() {
            Self::attach_progress_token(params, &id)
        } else {
            params
        };

        let mut message = JsonMap::new();
        message.insert("jsonrpc".into(), JsonValue::from("2.0"));
        message.insert("id".into(), id.clone());
        message.insert("method".into(), JsonValue::from(method));
        if let Some(params) = params {
            message.insert("params".into(), params);
        }

        if let Some(token) = &progress_token {
            state.progress.insert(token.clone(), request_key_of(&id));
        }
        state.pending.insert(
            request_key_of(&id),
            Pending {
                id: id.clone(),
                tx,
                timeout,
                deadline: compute_deadline(timeout),
                on_progress: options.on_progress.clone(),
                progress_token,
            },
        );
        (id, JsonValue::Object(message))
    }

    fn expire_if_due(&self, request_key: &str, timeout: Duration, cancellable: bool) {
        let expired = sync::lock(&self.0.state)
            .pending
            .get(request_key)
            .and_then(|pending| pending.deadline)
            .is_some_and(|limit| limit <= Instant::now());
        if !expired {
            return;
        }
        let millis = u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX);
        self.cancel_pending(
            request_key,
            Error::Timeout(millis),
            cancellable,
            Some("Request timed out"),
        );
    }

    fn wait_for_response(
        &self,
        request_key: &str,
        rx: mpsc::Receiver<Result<JsonValue, Error>>,
        timeout: Duration,
        cancellable: bool,
    ) -> Result<JsonValue, Error> {
        loop {
            let current = sync::lock(&self.0.state)
                .pending
                .get(request_key)
                .map(|pending| pending.deadline);
            let received = match current {
                Some(Some(limit)) => {
                    rx.recv_timeout(limit.saturating_duration_since(Instant::now()))
                }
                _ => rx.recv().map_err(|_| RecvTimeoutError::Disconnected),
            };

            match received {
                Ok(outcome) => return outcome,
                Err(RecvTimeoutError::Timeout) => {
                    self.expire_if_due(request_key, timeout, cancellable);
                }
                Err(RecvTimeoutError::Disconnected) => return Err(Error::closed()),
            }
        }
    }

    fn bind_cancel_hook(&self, cancel: &CancelToken, request_key: String, cancellable: bool) {
        let weak = Arc::downgrade(&self.0);
        cancel.on_cancel(Box::new(move |reason| {
            let Some(inner) = weak.upgrade() else {
                return;
            };
            Client(inner).cancel_pending(&request_key, Error::Aborted, cancellable, Some(reason));
        }));
    }

    fn request_internal(
        &self,
        method: &str,
        params: Option<JsonValue>,
        options: RequestOptions,
        allow_connecting: bool,
    ) -> Result<JsonValue, Error> {
        let transport = self.require_transport(allow_connecting)?;
        if options
            .cancel
            .as_ref()
            .is_some_and(CancelToken::is_cancelled)
        {
            return Err(Error::Aborted);
        }

        let timeout = options
            .timeout
            .or(self.0.options.request_timeout)
            .unwrap_or(DEFAULT_REQUEST_TIMEOUT);
        let cancellable = method != "initialize";
        let (tx, rx) = mpsc::channel();
        let (id, message) = self.register_pending_request(method, params, &options, timeout, tx);
        let request_key = request_key_of(&id);

        if let Some(cancel) = &options.cancel {
            self.bind_cancel_hook(cancel, request_key.clone(), cancellable);
        }

        if let Err(error) = transport.send(&message) {
            self.cancel_pending(&request_key, error, false, None);
        }
        self.wait_for_response(&request_key, rx, timeout, cancellable)
    }

    fn notify_internal(
        &self,
        method: &str,
        params: Option<JsonValue>,
        allow_connecting: bool,
    ) -> Result<(), Error> {
        let transport = self.require_transport(allow_connecting)?;
        let mut message = JsonMap::new();
        message.insert("jsonrpc".into(), JsonValue::from("2.0"));
        message.insert("method".into(), JsonValue::from(method));
        if let Some(params) = params {
            message.insert("params".into(), params);
        }
        transport.send(&JsonValue::Object(message))
    }

    fn remove_pending(state: &mut State, request_key: &str) -> Option<Pending> {
        let entry = state.pending.remove(request_key)?;
        if let Some(token) = &entry.progress_token {
            state.progress.remove(token);
        }
        Some(entry)
    }

    fn cancel_pending(
        &self,
        request_key: &str,
        error: Error,
        notify_server: bool,
        reason: Option<&str>,
    ) {
        let (entry, transport) = {
            let mut state = sync::lock(&self.0.state);
            let Some(entry) = Self::remove_pending(&mut state, request_key) else {
                return;
            };
            (entry, state.transport.clone())
        };
        drop(entry.tx.send(Err(error)));

        if let (true, Some(transport)) = (notify_server, transport) {
            let mut params = JsonMap::new();
            params.insert("requestId".into(), entry.id);
            if let Some(reason) = reason.filter(|text| !text.is_empty()) {
                params.insert("reason".into(), JsonValue::from(reason));
            }
            let notice = json_object([
                ("jsonrpc", JsonValue::from("2.0")),
                ("method", JsonValue::from("notifications/cancelled")),
                ("params", JsonValue::Object(params)),
            ]);
            if let Err(send_err) = transport.send(&notice) {
                self.emit_error(&send_err.to_string());
            }
        }
    }

    /// Idempotent: fails in-flight requests, cancels server requests being served, and flips the
    /// state.
    fn mark_closed(&self, error: Error) {
        let (was_closed, pending, incoming) = {
            let mut state = sync::lock(&self.0.state);
            let was_closed = state.conn == ConnState::Closed;
            state.conn = ConnState::Closed;
            state.progress.clear();
            let pending: Vec<Pending> = state.pending.drain().map(|(_, item)| item).collect();
            let incoming: Vec<CancelToken> =
                state.incoming.drain().map(|(_, token)| token).collect();
            (was_closed, pending, incoming)
        };
        if !was_closed {
            let listeners = sync::lock(&self.0.close_listeners).clone();
            for listener in listeners {
                listener();
            }
        }
        for entry in pending {
            drop(entry.tx.send(Err(error.clone())));
        }
        for token in incoming {
            token.cancel(Some(&error.to_string()));
        }
    }

    fn emit_error(&self, message: &str) {
        let listeners = sync::lock(&self.0.error_listeners).clone();
        for listener in listeners {
            listener(message);
        }
    }

    fn handle_incoming(&self, event: Incoming) {
        if sync::lock(&self.0.state).transport.is_none() {
            return;
        }
        match event {
            Incoming::Message(message) => self.handle_message(message),
            Incoming::Error(error) => self.emit_error(&error),
            Incoming::Closed => self.mark_closed(Error::closed()),
        }
    }

    fn handle_message(&self, message: JsonValue) {
        if jsonrpc::is_response(&message) {
            self.handle_response(&message);
        } else if jsonrpc::is_request(&message) {
            let client = self.clone();
            std::thread::spawn(move || client.handle_request(message));
        } else if jsonrpc::is_notification(&message) {
            let method = message
                .get("method")
                .and_then(JsonValue::as_str)
                .unwrap_or_default();
            self.handle_notification(method, message.get("params"));
        } else {
            self.emit_error("Received invalid JSON-RPC message");
        }
    }

    fn handle_response(&self, message: &JsonValue) {
        let id = message.get("id").unwrap_or(&JsonValue::Null);
        let entry = Self::remove_pending(&mut sync::lock(&self.0.state), &request_key_of(id));
        let Some(entry) = entry else {
            self.emit_error(&format!(
                "Received response for unknown MCP request {}",
                id_text(id)
            ));
            return;
        };

        let outcome = match message.get("error") {
            Some(error) => Err(parse_mcp_error(error)),
            None => Ok(message.get("result").cloned().unwrap_or(JsonValue::Null)),
        };
        drop(entry.tx.send(outcome));
    }

    fn handle_request(&self, message: JsonValue) {
        let Some(transport) = sync::lock(&self.0.state).transport.clone() else {
            return;
        };
        let id = message.get("id").cloned().unwrap_or(JsonValue::Null);
        let method = message
            .get("method")
            .and_then(JsonValue::as_str)
            .unwrap_or_default();
        let handler = sync::lock(&self.0.handlers).get(method).cloned();

        let Some(handler) = handler else {
            let error = json_object([
                ("code", JsonValue::from(METHOD_NOT_FOUND)),
                ("message", JsonValue::from(format!("Method not found: {method}"))),
            ]);
            let reply = json_object([
                ("jsonrpc", JsonValue::from("2.0")),
                ("id", id),
                ("error", error),
            ]);
            if let Err(send_err) = transport.send(&reply) {
                self.emit_error(&send_err.to_string());
            }
            return;
        };

        let token = CancelToken::new();
        let key_str = request_key_of(&id);
        sync::lock(&self.0.state)
            .incoming
            .insert(key_str.clone(), token.clone());

        let reply = format_request_reply(id, handler(message.get("params"), &token));

        if let Err(send_err) = transport.send(&reply) {
            self.emit_error(&send_err.to_string());
        }
        sync::lock(&self.0.state).incoming.remove(&key_str);
    }

    fn handle_cancelled(&self, params: Option<&JsonValue>) {
        let Some(id) = params
            .and_then(|obj| obj.get("requestId"))
            .filter(|id| is_id(id))
        else {
            return;
        };
        let token = sync::lock(&self.0.state)
            .incoming
            .get(&request_key_of(id))
            .cloned();
        let reason = params.and_then(|obj| obj.get("reason")).map(id_text);
        if let Some(token) = token {
            token.cancel(reason.as_deref());
        }
    }

    fn handle_notification(&self, method: &str, params: Option<&JsonValue>) {
        match method {
            "notifications/progress" => self.handle_progress(params),
            "notifications/cancelled" => self.handle_cancelled(params),
            _ => {}
        }

        let listeners = sync::lock(&self.0.notification_listeners)
            .get(method)
            .cloned()
            .unwrap_or_default();
        for listener in listeners {
            listener(params);
        }
    }

    fn handle_progress(&self, params: Option<&JsonValue>) {
        let Some(params) = params.filter(|value| value.is_object()) else {
            return;
        };
        let Some(token) = params.get("progressToken").filter(|token| is_id(token)) else {
            return;
        };
        if !params.get("progress").is_some_and(JsonValue::is_number) {
            return;
        }

        let listener = {
            let mut state = sync::lock(&self.0.state);
            let Some(request_key) = state.progress.get(&request_key_of(token)).cloned() else {
                return;
            };
            let Some(entry) = state.pending.get_mut(&request_key) else {
                return;
            };
            entry.deadline = compute_deadline(entry.timeout);
            entry.on_progress.clone()
        };
        if let Some(listener) = listener {
            listener(params);
        }
    }
}
