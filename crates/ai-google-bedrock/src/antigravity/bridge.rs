//! The per-session MCP inventory bridge: a loopback streamable-HTTP MCP server that `agy`
//! connects to as the session's only extra server. It lists the request's tools and executes
//! nothing: a `tools/call` is captured for Ultron's loop and its HTTP response is held open
//! until Ultron answers it through `Captured::reply` (a live session) or drops it, so the agent
//! can neither see a result nor run past the call.
//! Requests without the session's bearer token are refused.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use ai_types::types::Tool;
use ultron_async::channel::{Receiver, Sender};
use ultron_json::{JsonMap, JsonValue, parse, stringify_exact};

use crate::provider::json_object;

const PATH: &str = "/mcp";
/// A request body larger than this is refused; tool arguments are code cells, never this big.
const MAX_BODY: usize = 16 << 20;

#[derive(Default)]
struct HoldState {
    answer: Option<JsonValue>,
    closed: bool,
}

#[derive(Clone)]
struct HoldSlot(Arc<(Mutex<HoldState>, Condvar)>);

impl HoldSlot {
    fn new() -> Self {
        Self(Arc::new((Mutex::new(HoldState::default()), Condvar::new())))
    }

    fn cancel(&self) {
        let mut state = jsrt::sync::lock(&self.0.0);
        state.closed = true;
        self.0.1.notify_all();
    }

    fn wait(&self) -> Option<JsonValue> {
        let mut state = jsrt::sync::lock(&self.0.0);
        while state.answer.is_none() && !state.closed {
            state = self
                .0
                .1
                .wait(state)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
        state.answer.take()
    }
}

/// Answering end for one held `tools/call`; dropping it closes the held HTTP request without
/// replying.
pub struct ReplySender {
    slot: HoldSlot,
}

impl ReplySender {
    pub fn send(self, value: JsonValue) -> Result<(), JsonValue> {
        let mut state = jsrt::sync::lock(&self.slot.0.0);
        if state.closed || state.answer.is_some() {
            return Err(value);
        }
        state.answer = Some(value);
        self.slot.0.1.notify_all();
        Ok(())
    }

    pub fn is_closed(&self) -> bool {
        jsrt::sync::lock(&self.slot.0.0).closed
    }
}

impl Drop for ReplySender {
    fn drop(&mut self) {
        self.slot.cancel();
    }
}

/// One tool call the agent made through the bridge; sending an MCP `CallToolResult` on `reply`
/// answers it.
pub struct Captured {
    pub name: String,
    pub arguments: JsonValue,
    pub reply: ReplySender,
}

#[derive(Default)]
struct ReadyState {
    listed: bool,
    wakers: Vec<Waker>,
}

struct ReadyFlag(Mutex<ReadyState>);

impl ReadyFlag {
    fn new() -> Self {
        Self(Mutex::new(ReadyState::default()))
    }

    fn mark_ready(&self) {
        let mut state = jsrt::sync::lock(&self.0);
        if !state.listed {
            state.listed = true;
            for waker in state.wakers.drain(..) {
                waker.wake();
            }
        }
    }

    fn is_ready(&self) -> bool {
        jsrt::sync::lock(&self.0).listed
    }
}

struct WaitReady {
    flag: Arc<ReadyFlag>,
}

impl Future for WaitReady {
    type Output = ();

    fn poll(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<()> {
        let mut state = jsrt::sync::lock(&self.flag.0);
        if state.listed {
            return Poll::Ready(());
        }
        state.wakers.push(context.waker().clone());
        Poll::Pending
    }
}

/// A running bridge; dropping it closes the listener and releases every held connection.
pub struct Bridge {
    pub url: String,
    pub token: String,
    pub calls: Receiver<Captured>,
    has_tools: bool,
    addr: SocketAddr,
    shared: Arc<Inventory>,
}

impl Drop for Bridge {
    fn drop(&mut self) {
        self.shared.shutdown.store(true, Ordering::SeqCst);
        let pending: Vec<HoldSlot> = jsrt::sync::lock(&self.shared.cancels)
            .drain()
            .map(|(_, slot)| slot)
            .collect();
        for slot in pending {
            slot.cancel();
        }
        let _ = TcpStream::connect(self.addr);
    }
}

/// The MCP `tools/list` entries of `tools`.
pub fn manifest(tools: &[Tool]) -> JsonValue {
    let entries: Vec<JsonValue> = tools
        .iter()
        .map(|tool| {
            json_object([
                ("name", JsonValue::String(tool.name.clone())),
                ("description", JsonValue::String(tool.description.clone())),
                ("inputSchema", tool.parameters.clone()),
            ])
        })
        .collect();
    JsonValue::Array(entries)
}

impl Bridge {
    pub fn start(manifest: JsonValue) -> io::Result<Bridge> {
        let listener = TcpListener::bind(("127.0.0.1", 0))?;
        let addr = listener.local_addr()?;
        let url = format!("http://{addr}{PATH}");
        let token = jsrt::random::random_hex(16);
        let (sender, calls) = ultron_async::unbounded_channel();
        let names: HashSet<String> = manifest
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|tool| {
                let name = tool.get("name")?.as_str()?;
                Some(name.to_string())
            })
            .collect();
        let has_tools = !names.is_empty();
        let shared = Arc::new(Inventory {
            names,
            manifest,
            authorization: format!("Bearer {token}"),
            sender,
            ready: Arc::new(ReadyFlag::new()),
            cancels: Mutex::new(HashMap::new()),
            shutdown: AtomicBool::new(false),
        });
        let accept_shared = Arc::clone(&shared);
        std::thread::Builder::new()
            .name("agy-mcp-bridge".into())
            .spawn(move || accept_loop(listener, accept_shared))?;
        Ok(Bridge {
            url,
            token,
            calls,
            has_tools,
            addr,
            shared,
        })
    }

    /// Waits until `agy` connects and finishes `tools/list` (or `timeout` elapses).
    /// Returns immediately when this bridge has no tools to advertise.
    pub async fn wait_ready(&self, duration: Duration) -> bool {
        if !self.has_tools || self.shared.ready.is_ready() {
            return true;
        }
        let wait = WaitReady {
            flag: Arc::clone(&self.shared.ready),
        };
        ultron_async::timeout(duration, wait).await.is_ok()
    }
}

struct Inventory {
    manifest: JsonValue,
    names: HashSet<String>,
    authorization: String,
    sender: Sender<Captured>,
    ready: Arc<ReadyFlag>,
    /// Held `tools/call`s by JSON-RPC id; agy's `notifications/cancelled` releases one.
    cancels: Mutex<HashMap<String, HoldSlot>>,
    shutdown: AtomicBool,
}

fn accept_loop(listener: TcpListener, shared: Arc<Inventory>) {
    while let Ok((stream, _)) = listener.accept() {
        if shared.shutdown.load(Ordering::SeqCst) {
            break;
        }
        let conn_shared = Arc::clone(&shared);
        let _ = std::thread::Builder::new()
            .name("agy-mcp-conn".into())
            .spawn(move || serve(stream, conn_shared));
    }
}

struct Request {
    method: String,
    path: String,
    authorization: Option<String>,
    body: Vec<u8>,
}

enum Reply {
    Json(JsonValue),
    Status(u16),
    Hold(JsonValue, HoldSlot),
}

#[derive(Default)]
struct Headers {
    length: usize,
    chunked: bool,
    authorization: Option<String>,
}

fn apply_header(headers: &mut Headers, header: &str) -> Option<()> {
    let (name, value) = header.split_once(':')?;
    match name.trim().to_ascii_lowercase().as_str() {
        "content-length" => headers.length = value.trim().parse().ok()?,
        "authorization" => headers.authorization = Some(value.trim().to_string()),
        "transfer-encoding" => {
            if !value.trim().eq_ignore_ascii_case("chunked") {
                return None;
            }
            headers.chunked = true;
        }
        _ => {}
    }
    Some(())
}

fn read_headers(reader: &mut BufReader<TcpStream>, line: &mut String) -> Option<Headers> {
    let mut headers = Headers::default();
    loop {
        line.clear();
        reader.read_line(line).ok().filter(|count| *count > 0)?;
        let header = line.trim_end();
        if header.is_empty() {
            return Some(headers);
        }
        apply_header(&mut headers, header)?;
    }
}

fn read_chunk_size(reader: &mut BufReader<TcpStream>, line: &mut String) -> Option<usize> {
    line.clear();
    reader.read_line(line).ok().filter(|count| *count > 0)?;
    usize::from_str_radix(line.trim().split(';').next()?, 16).ok()
}

fn drain_trailers(reader: &mut BufReader<TcpStream>, line: &mut String) -> Option<()> {
    loop {
        line.clear();
        if reader.read_line(line).ok()? <= 2 {
            return Some(());
        }
    }
}

fn read_chunked_body(reader: &mut BufReader<TcpStream>, line: &mut String) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    loop {
        let size = read_chunk_size(reader, line)?;
        if size == 0 {
            drain_trailers(reader, line)?;
            return Some(out);
        }
        if out.len().saturating_add(size) > MAX_BODY {
            return None;
        }
        let start = out.len();
        out.resize(start + size, 0);
        reader.read_exact(&mut out[start..]).ok()?;
        let mut crlf = [0u8; 2];
        reader.read_exact(&mut crlf).ok()?;
    }
}

fn read_fixed_body(reader: &mut BufReader<TcpStream>, length: usize) -> Option<Vec<u8>> {
    if length > MAX_BODY {
        return None;
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body).ok()?;
    Some(body)
}

fn read_request(reader: &mut BufReader<TcpStream>) -> Option<Request> {
    let mut line = String::new();
    reader.read_line(&mut line).ok().filter(|count| *count > 0)?;
    let mut parts = line.split_whitespace();
    let method = parts.next()?.to_string();
    let path = parts.next()?.to_string();
    let headers = read_headers(reader, &mut line)?;
    let body = if headers.chunked {
        read_chunked_body(reader, &mut line)?
    } else {
        read_fixed_body(reader, headers.length)?
    };
    Some(Request {
        method,
        path,
        authorization: headers.authorization,
        body,
    })
}

fn rpc_result(id: &JsonValue, result: JsonValue) -> Reply {
    Reply::Json(json_object([
        ("jsonrpc", JsonValue::String("2.0".into())),
        ("id", id.clone()),
        ("result", result),
    ]))
}

fn handle_notification(inventory: &Inventory, message: &JsonValue) -> Reply {
    if message.get("method").and_then(JsonValue::as_str) == Some("notifications/cancelled")
        && let Some(request_id) = message
            .get("params")
            .and_then(|params| params.get("requestId"))
    {
        let key = stringify_exact(request_id);
        if let Some(slot) = jsrt::sync::lock(&inventory.cancels).remove(&key) {
            slot.cancel();
        }
    }
    Reply::Status(202)
}

fn handle_tool_call(inventory: &Inventory, id: &JsonValue, params: Option<&JsonValue>) -> Reply {
    let name = params
        .and_then(|obj| obj.get("name"))
        .and_then(JsonValue::as_str)
        .unwrap_or_default();
    if !inventory.names.contains(name) {
        let error_block = json_object([
            ("type", JsonValue::String("text".into())),
            ("text", JsonValue::String(format!("Unknown tool: {name}"))),
        ]);
        return rpc_result(
            id,
            json_object([
                ("isError", JsonValue::Bool(true)),
                ("content", JsonValue::Array(vec![error_block])),
            ]),
        );
    }
    let arguments = params
        .and_then(|obj| obj.get("arguments"))
        .cloned()
        .unwrap_or_else(|| JsonValue::Object(JsonMap::new()));
    let slot = HoldSlot::new();
    let reply = ReplySender { slot: slot.clone() };
    jsrt::sync::lock(&inventory.cancels).insert(stringify_exact(id), slot.clone());
    let _ = inventory.sender.send(Captured {
        name: name.to_string(),
        arguments,
        reply,
    });
    Reply::Hold(id.clone(), slot)
}

fn handle_initialize(id: &JsonValue, params: Option<&JsonValue>) -> Reply {
    let version = params
        .and_then(|obj| obj.get("protocolVersion"))
        .and_then(JsonValue::as_str)
        .unwrap_or("2025-06-18");
    let capabilities = json_object([("tools", JsonValue::Object(JsonMap::new()))]);
    let server_info = json_object([
        ("name", JsonValue::String("ultron".into())),
        ("version", JsonValue::String("1".into())),
    ]);
    rpc_result(
        id,
        json_object([
            ("protocolVersion", JsonValue::String(version.to_string())),
            ("capabilities", capabilities),
            ("serverInfo", server_info),
        ]),
    )
}

fn dispatch_rpc(inventory: &Inventory, id: &JsonValue, message: &JsonValue) -> Reply {
    let params = message.get("params");
    match message.get("method").and_then(JsonValue::as_str) {
        Some("initialize") => handle_initialize(id, params),
        Some("ping") => rpc_result(id, JsonValue::Object(JsonMap::new())),
        Some("tools/list") => {
            inventory.ready.mark_ready();
            rpc_result(id, json_object([("tools", inventory.manifest.clone())]))
        }
        Some("tools/call") => handle_tool_call(inventory, id, params),
        _ => Reply::Json(json_object([
            ("jsonrpc", JsonValue::String("2.0".into())),
            ("id", id.clone()),
            (
                "error",
                json_object([
                    ("code", JsonValue::from(-32601i64)),
                    ("message", JsonValue::String("Method not found".into())),
                ]),
            ),
        ])),
    }
}

fn answer(inventory: &Inventory, request: &Request) -> Reply {
    if request.path != PATH {
        return Reply::Status(404);
    }
    if request.authorization.as_deref() != Some(inventory.authorization.as_str()) {
        return Reply::Status(401);
    }
    match request.method.as_str() {
        "GET" => return Reply::Status(405),
        "DELETE" => return Reply::Status(200),
        "POST" => {}
        _ => return Reply::Status(405),
    }
    let Ok(text) = std::str::from_utf8(&request.body) else {
        return Reply::Status(400);
    };
    let Ok(message) = parse(text) else {
        return Reply::Status(400);
    };
    let Some(id) = message.get("id") else {
        return handle_notification(inventory, &message);
    };
    dispatch_rpc(inventory, id, &message)
}

fn resolve_reply(inventory: &Inventory, reply: Reply) -> Option<(u16, String)> {
    match reply {
        Reply::Json(value) => Some((200, stringify_exact(&value))),
        Reply::Status(status) => Some((status, String::new())),
        Reply::Hold(id, slot) => {
            let result = slot.wait();
            jsrt::sync::lock(&inventory.cancels).remove(&stringify_exact(&id));
            let result = result?;
            let response = json_object([
                ("jsonrpc", JsonValue::String("2.0".into())),
                ("id", id),
                ("result", result),
            ]);
            Some((200, stringify_exact(&response)))
        }
    }
}

fn serve(stream: TcpStream, inventory: Arc<Inventory>) {
    let Ok(mut write) = stream.try_clone() else {
        return;
    };
    let mut reader = BufReader::new(stream);
    while let Some(request) = read_request(&mut reader) {
        let Some((status, body)) = resolve_reply(&inventory, answer(&inventory, &request)) else {
            return;
        };
        let reason = if status == 200 { "OK" } else { "-" };
        let head = format!(
            "HTTP/1.1 {status} {reason}\r\ncontent-type: application/json\r\n\
             content-length: {}\r\n\r\n",
            body.len()
        );
        if write.write_all(head.as_bytes()).is_err() || write.write_all(body.as_bytes()).is_err() {
            return;
        }
    }
}
