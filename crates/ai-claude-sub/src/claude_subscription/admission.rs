//! Request-scoped loopback admission relay (`admission.py`). Forwards exactly the first
//! Messages request upstream, rejects every subsequent attempt locally with [`CONSUMED`], and
//! captures the streamed assistant message before native recovery can replace it.

use super::rewrite::{
    drop_message_breakpoints,
    pin_message_breakpoint,
    restore_queried_turn,
    stream_tool_input,
};
use crate::async_ext::{Either, select2};
use crate::json_ext::set_field;
use ai_types::http::{AbortSignal, HeaderMap, HttpRequest, ReqwestTransport, Transport};
use ai_types::net::{ClientConfig, ProxyEnv};
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{IpAddr, Shutdown, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::Duration;
use ultron_json::{JsonMap, JsonValue};

/// Longest byte silence after response headers before the upstream counts as dead.
pub const UPSTREAM_IDLE: Duration = Duration::from_secs(180);
/// Response body for every refused attempt after the first.
pub const CONSUMED: &str = concat!(
    r#"{"type":"error","error":{"type":"invalid_request_error","#,
    r#""message":"ULTRON_MODEL_ADMISSION_CONSUMED"}}"#,
);
const ERROR_BODY_LIMIT: usize = 65_536;
const HEAD_LIMIT: usize = 65_536;
const UPSTREAM_ERR: &str = "Native upstream must be HTTPS or a loopback HTTP fixture";

/// Validated upstream URL (HTTPS or loopback HTTP, without userinfo, query, or fragment).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpstreamUrl {
    scheme: String,
    host: String,
    port: Option<u16>,
    path: String,
}

impl UpstreamUrl {
    pub fn scheme(&self) -> &str {
        &self.scheme
    }

    pub fn host_str(&self) -> Option<&str> {
        Some(self.host.as_str())
    }

    pub fn port_or_known_default(&self) -> Option<u16> {
        Some(
            self.port
                .unwrap_or(if self.scheme == "https" { 443 } else { 80 }),
        )
    }

    pub fn path(&self) -> &str {
        &self.path
    }

    fn messages_url(&self, query: Option<&str>) -> String {
        let authority = match self.port {
            Some(port) => format!("{}:{port}", self.host),
            None => self.host.clone(),
        };
        let base_path = self.path.trim_end_matches('/');
        match query {
            Some(qs) if !qs.is_empty() => {
                format!("{}://{authority}{base_path}/v1/messages?{qs}", self.scheme)
            }
            _ => format!("{}://{authority}{base_path}/v1/messages", self.scheme),
        }
    }
}

/// Messages SSE stream assembled into the assistant message native would build.
#[derive(Debug, Default)]
pub struct Capture {
    pub message: Option<JsonValue>,
    pub complete: bool,
    pending: String,
    undecoded: Vec<u8>,
    arguments: BTreeMap<u64, String>,
}

impl Capture {
    /// Feeds raw SSE bytes; `Err` names the failure kind.
    pub fn feed(&mut self, chunk: &[u8]) -> Result<(), &'static str> {
        self.undecoded.extend_from_slice(chunk);
        let valid = match std::str::from_utf8(&self.undecoded) {
            Ok(text) => text.len(),
            Err(error) if error.error_len().is_none() => error.valid_up_to(),
            Err(_) => return Err("UnicodeDecodeError"),
        };
        let rest = self.undecoded.split_off(valid);
        let decoded = String::from_utf8(std::mem::replace(&mut self.undecoded, rest))
            .map_err(|_| "UnicodeDecodeError")?;
        self.pending.push_str(&decoded);

        while let Some((start, end)) = frame_break(&self.pending) {
            let frame = self.pending[..start].to_string();
            self.pending.drain(..end);
            let data: Vec<&str> = frame
                .lines()
                .filter_map(|line| line.strip_prefix("data:"))
                .map(|line| line.trim_start_matches(' '))
                .collect();
            if !data.is_empty() {
                let event = ultron_json::parse(&data.join("\n")).map_err(|_| "ValueError")?;
                self.event(&event)?;
            }
        }
        Ok(())
    }

    pub fn event(&mut self, event: &JsonValue) -> Result<(), &'static str> {
        match event.get("type").and_then(JsonValue::as_str).ok_or("KeyError")? {
            "message_start" => self.on_message_start(event),
            "content_block_start" => self.on_content_block_start(event),
            "content_block_delta" => self.on_content_block_delta(event),
            "content_block_stop" => self.on_content_block_stop(event),
            "message_delta" => self.on_message_delta(event),
            "message_stop" => {
                self.on_message_stop();
                Ok(())
            }
            _ => Ok(()),
        }
    }

    fn on_content_block_start(&mut self, event: &JsonValue) -> Result<(), &'static str> {
        let block = event.get("content_block").cloned().ok_or("KeyError")?;
        self.content()?.push(block);
        Ok(())
    }

    fn on_message_stop(&mut self) {
        self.complete = self
            .message
            .as_ref()
            .is_some_and(|msg| jsrt::value::truthy(msg.get("stop_reason")))
            && self.arguments.is_empty();
    }

    fn on_message_start(&mut self, event: &JsonValue) -> Result<(), &'static str> {
        let mut message = event.get("message").cloned().ok_or("KeyError")?;
        if !message.is_object() {
            return Err("TypeError");
        }
        if !message.get("content").is_some_and(JsonValue::is_array) {
            set_field(&mut message, "content", JsonValue::Array(Vec::new()));
        }
        self.message = Some(message);
        Ok(())
    }

    fn append_delta_field(
        &mut self,
        index: u64,
        delta: &JsonValue,
        field: &str,
    ) -> Result<(), &'static str> {
        let piece = delta.get(field).and_then(JsonValue::as_str).ok_or("KeyError")?;
        let block = self.block(index)?;
        let existing = block
            .get(field)
            .and_then(JsonValue::as_str)
            .unwrap_or_default();
        let joined = format!("{existing}{piece}");
        set_field(block, field, JsonValue::String(joined));
        Ok(())
    }

    fn append_input_json_delta(
        &mut self,
        index: u64,
        delta: &JsonValue,
    ) -> Result<(), &'static str> {
        let piece = delta
            .get("partial_json")
            .and_then(JsonValue::as_str)
            .ok_or("KeyError")?;
        self.block(index)?;
        self.arguments.entry(index).or_default().push_str(piece);
        Ok(())
    }

    fn append_citation_delta(
        &mut self,
        index: u64,
        delta: &JsonValue,
    ) -> Result<(), &'static str> {
        let citation = delta.get("citation").cloned().ok_or("KeyError")?;
        let block = self.block(index)?.as_object_mut().ok_or("TypeError")?;
        if !block.contains_key("citations") {
            block.insert("citations".into(), JsonValue::Array(Vec::new()));
        }
        block
            .get_mut("citations")
            .and_then(JsonValue::as_array_mut)
            .ok_or("AttributeError")?
            .push(citation);
        Ok(())
    }

    fn on_content_block_delta(&mut self, event: &JsonValue) -> Result<(), &'static str> {
        let delta = event.get("delta").ok_or("KeyError")?;
        let index = event
            .get("index")
            .and_then(JsonValue::as_u64)
            .ok_or("KeyError")?;
        match delta
            .get("type")
            .and_then(JsonValue::as_str)
            .ok_or("KeyError")?
        {
            "text_delta" => self.append_delta_field(index, delta, "text"),
            "thinking_delta" => self.append_delta_field(index, delta, "thinking"),
            "signature_delta" => self.append_delta_field(index, delta, "signature"),
            "input_json_delta" => self.append_input_json_delta(index, delta),
            "citations_delta" => self.append_citation_delta(index, delta),
            _ => Ok(()),
        }
    }

    fn on_content_block_stop(&mut self, event: &JsonValue) -> Result<(), &'static str> {
        let index = event
            .get("index")
            .and_then(JsonValue::as_u64)
            .ok_or("KeyError")?;
        let Some(raw) = self.arguments.remove(&index) else {
            return Ok(());
        };
        let input = if raw.trim().is_empty() {
            JsonValue::Object(JsonMap::new())
        } else {
            ultron_json::parse(&raw).map_err(|_| "ValueError")?
        };
        set_field(self.block(index)?, "input", input);
        Ok(())
    }

    fn on_message_delta(&mut self, event: &JsonValue) -> Result<(), &'static str> {
        let message = self.message.as_mut().ok_or("TypeError")?;
        let map = message.as_object_mut().ok_or("TypeError")?;
        if let Some(delta) = event.get("delta").and_then(JsonValue::as_object) {
            for (key, value) in delta {
                map.insert(key.clone(), value.clone());
            }
        }
        if !map.contains_key("usage") {
            map.insert("usage".into(), JsonValue::Object(JsonMap::new()));
        }
        let usage = map
            .get_mut("usage")
            .and_then(JsonValue::as_object_mut)
            .ok_or("AttributeError")?;
        if let Some(delta) = event.get("usage").and_then(JsonValue::as_object) {
            for (key, value) in delta {
                usage.insert(key.clone(), value.clone());
            }
        }
        Ok(())
    }

    fn content(&mut self) -> Result<&mut Vec<JsonValue>, &'static str> {
        self.message
            .as_mut()
            .ok_or("TypeError")?
            .get_mut("content")
            .and_then(JsonValue::as_array_mut)
            .ok_or("KeyError")
    }

    fn block(&mut self, index: u64) -> Result<&mut JsonValue, &'static str> {
        self.content()?.get_mut(index as usize).ok_or("IndexError")
    }
}

fn frame_break(text: &str) -> Option<(usize, usize)> {
    let bytes = text.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        let mut cursor = index;
        if bytes[cursor] == b'\r' {
            cursor += 1;
        }
        if bytes.get(cursor) == Some(&b'\n') {
            let mut end = cursor + 1;
            if bytes.get(end) == Some(&b'\r') {
                end += 1;
            }
            if bytes.get(end) == Some(&b'\n') {
                return Some((index, end + 1));
            }
        }
        index += 1;
    }
    None
}

/// HTTP CONNECT proxy route for the upstream hop.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProxyRoute {
    pub host: String,
    pub port: u16,
    pub authorization: Option<String>,
    raw_url: String,
}

fn proxies(env: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    let mut found = BTreeMap::new();
    for lowercase_only in [false, true] {
        for (name, value) in env {
            let lower = name.to_ascii_lowercase();
            if value.is_empty() || !lower.ends_with("_proxy") || (lowercase_only && *name != lower)
            {
                continue;
            }
            found.insert(lower[..lower.len() - 6].to_string(), value.clone());
        }
    }
    if env.contains_key("REQUEST_METHOD") {
        found.remove("http");
    }
    found
}

fn bypassed(host: &str, port: u16, no_proxy: &str) -> bool {
    if no_proxy == "*" {
        return true;
    }
    let hostonly = host.to_ascii_lowercase();
    let full = format!("{hostonly}:{port}");
    no_proxy.replace(' ', ",").split(',').any(|entry| {
        let name = entry.trim().trim_start_matches('.').to_ascii_lowercase();
        if name.is_empty() {
            return false;
        }
        let dotted = format!(".{name}");
        hostonly == name
            || full == name
            || hostonly.ends_with(&dotted)
            || full.ends_with(&dotted)
    })
}

struct ParsedProxy {
    host: String,
    port: u16,
    username: String,
    password: Option<String>,
    raw_url: String,
}

fn split_host_port(authority: &str) -> Option<(String, Option<u16>)> {
    if let Some(rest) = authority.strip_prefix('[') {
        let close = rest.find(']')?;
        let host = &rest[..close];
        if host.is_empty() {
            return None;
        }
        let after = &rest[close + 1..];
        if after.is_empty() {
            return Some((format!("[{host}]"), None));
        }
        let port = after.strip_prefix(':')?.parse::<u16>().ok()?;
        return Some((format!("[{host}]"), Some(port)));
    }
    if let Some((host, port_str)) = authority.rsplit_once(':') {
        if host.is_empty() {
            return None;
        }
        let port = port_str.parse::<u16>().ok()?;
        return Some((host.to_string(), Some(port)));
    }
    if authority.is_empty() {
        return None;
    }
    Some((authority.to_string(), None))
}

fn parse_connect_proxy(raw: &str) -> Option<ParsedProxy> {
    let normalized = if raw.contains("://") {
        raw.to_string()
    } else {
        format!("http://{raw}")
    };
    let (scheme, rest) = normalized.split_once("://")?;
    if !scheme.eq_ignore_ascii_case("http") {
        return None;
    }
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    let (userinfo, host_port) = match authority.rsplit_once('@') {
        Some((info, tail)) => (Some(info), tail),
        None => (None, authority),
    };
    let (host, port) = split_host_port(host_port)?;
    let (username, password) = match userinfo {
        Some(info) => match info.split_once(':') {
            Some((user, pass)) => (user.to_string(), Some(pass.to_string())),
            None => (info.to_string(), None),
        },
        None => (String::new(), None),
    };
    Some(ParsedProxy {
        host,
        port: port.unwrap_or(80),
        username,
        password,
        raw_url: normalized,
    })
}

fn proxy_authorization(parsed: &ParsedProxy) -> Option<String> {
    if parsed.username.is_empty() && parsed.password.is_none() {
        return None;
    }
    let credentials = format!(
        "{}:{}",
        jsrt::uri::decode(&parsed.username),
        jsrt::uri::decode(parsed.password.as_deref().unwrap_or_default())
    );
    Some(format!("Basic {}", jsrt::base64::encode(credentials)))
}

/// Resolves the HTTP CONNECT proxy for `upstream` from `env` (`https_proxy`/`http_proxy` +
/// `no_proxy`). Unusable proxies emit a warning without quoting the URL.
pub fn upstream_proxy(
    upstream: &UpstreamUrl,
    env: &BTreeMap<String, String>,
    warnings: &mut Vec<String>,
) -> Option<ProxyRoute> {
    if upstream.scheme() != "https" {
        return None;
    }
    let found = proxies(env);
    let host = upstream.host_str()?;
    let port = upstream.port_or_known_default().unwrap_or(443);
    if let Some(no_proxy) = found.get("no")
        && bypassed(host, port, no_proxy)
    {
        return None;
    }
    let raw = found.get("https").or_else(|| found.get("http"))?;
    let Some(parsed) = parse_connect_proxy(raw) else {
        warnings.push(
            concat!(
                "ignoring HTTPS_PROXY for the relay: only an http://host[:port] CONNECT proxy ",
                "is supported (SOCKS and TLS-to-proxy are not); connecting directly",
            )
            .into(),
        );
        return None;
    };
    Some(ProxyRoute {
        host: parsed.host.trim_matches(['[', ']']).to_string(),
        port: parsed.port,
        authorization: proxy_authorization(&parsed),
        raw_url: parsed.raw_url,
    })
}

/// Result of the single admitted upstream request, inspected after native exits.
#[derive(Debug, Default)]
pub struct Outcome {
    pub used: bool,
    pub denied: u64,
    pub request_id: Option<String>,
    pub status: Option<u16>,
    pub failure: Option<String>,
    pub unrestored: Option<String>,
    pub capture: Capture,
    pub error_body: Vec<u8>,
    pub unified_status: Option<String>,
    pub unified_reset: Option<String>,
}

impl Outcome {
    /// Upstream error message for a non-200 answer, or `""` when none was captured.
    pub fn error_text(&self) -> String {
        let text = String::from_utf8_lossy(&self.error_body).into_owned();
        ultron_json::parse(&text)
            .ok()
            .and_then(|val| {
                val.get("error")?
                    .get("message")?
                    .as_str()
                    .map(str::to_string)
            })
            .unwrap_or(text)
    }
}

struct Gate {
    upstream: UpstreamUrl,
    queried: Option<Vec<JsonValue>>,
    timeout: Duration,
    idle: Duration,
    proxy: Option<ProxyRoute>,
    prefix: String,
    one_shot: AtomicBool,
    eager: AtomicBool,
    cancelled: AtomicBool,
    abort: AbortSignal,
    outcome: Mutex<Outcome>,
    sockets: Mutex<Vec<TcpStream>>,
}

/// One request's loopback relay. Dropping closes the listener and aborts active exchanges.
pub struct Admission {
    gate: Arc<Gate>,
    pub url: String,
    pub prefix: String,
    pub port: u16,
    pub warnings: Vec<String>,
    stop: Arc<AtomicBool>,
    listener: Option<JoinHandle<()>>,
    handlers: Arc<Mutex<Vec<JoinHandle<()>>>>,
}

fn is_loopback_host(host: &str) -> bool {
    let bare = host.trim_matches(['[', ']']);
    bare == "localhost" || bare.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

/// Validates that `upstream` is HTTPS or a loopback HTTP fixture with no userinfo, query, or
/// fragment.
pub fn check_upstream(upstream: &str) -> Result<UpstreamUrl, String> {
    let (scheme_raw, rest) = upstream
        .split_once("://")
        .ok_or_else(|| UPSTREAM_ERR.to_string())?;
    let scheme = scheme_raw.to_ascii_lowercase();
    if rest.contains('?') || rest.contains('#') {
        return Err(UPSTREAM_ERR.into());
    }
    let (authority, path) = match rest.find('/') {
        Some(slash) => (&rest[..slash], &rest[slash..]),
        None => (rest, "/"),
    };
    if authority.contains('@') {
        return Err(UPSTREAM_ERR.into());
    }
    let (host, port) = split_host_port(authority).ok_or_else(|| UPSTREAM_ERR.to_string())?;
    let scheme_ok = scheme == "https" || (scheme == "http" && is_loopback_host(&host));
    if !scheme_ok {
        return Err(UPSTREAM_ERR.into());
    }
    Ok(UpstreamUrl {
        scheme,
        host,
        port,
        path: path.to_string(),
    })
}

impl Admission {
    pub fn new(
        upstream: &str,
        timeout: Duration,
        queried: Option<Vec<JsonValue>>,
        idle: Duration,
        env: &BTreeMap<String, String>,
    ) -> Result<Admission, String> {
        let upstream = check_upstream(upstream)?;
        let mut warnings = Vec::new();
        let proxy = upstream_proxy(&upstream, env, &mut warnings);
        let listener = TcpListener::bind("127.0.0.1:0").map_err(|err| err.to_string())?;
        let port = listener
            .local_addr()
            .map_err(|err| err.to_string())?
            .port();
        let prefix = format!("/admit/{}", jsrt::random::random_hex(32));

        let gate = Arc::new(Gate {
            upstream,
            queried,
            timeout,
            idle,
            proxy,
            prefix: prefix.clone(),
            one_shot: AtomicBool::new(false),
            eager: AtomicBool::new(true),
            cancelled: AtomicBool::new(false),
            abort: AbortSignal::new(),
            outcome: Mutex::new(Outcome::default()),
            sockets: Mutex::new(Vec::new()),
        });
        let stop = Arc::new(AtomicBool::new(false));
        let handlers: Arc<Mutex<Vec<JoinHandle<()>>>> = Arc::default();
        let listener = spawn_listener(listener, gate.clone(), stop.clone(), handlers.clone());

        Ok(Admission {
            url: format!("http://127.0.0.1:{port}{prefix}"),
            gate,
            prefix,
            port,
            warnings,
            stop,
            listener: Some(listener),
            handlers,
        })
    }

    pub fn proxy(&self) -> Option<&ProxyRoute> {
        self.gate.proxy.as_ref()
    }

    pub fn abort(&self) {
        self.gate.abort_all();
    }

    pub fn abort_handle(&self) -> AbortHandle {
        AbortHandle(self.gate.clone())
    }

    pub fn outcome(&self) -> MutexGuard<'_, Outcome> {
        jsrt::sync::lock(&self.gate.outcome)
    }

    pub fn close(&mut self) {
        if let Some(listener) = self.listener.take() {
            self.stop.store(true, Ordering::SeqCst);
            let _ = TcpStream::connect(("127.0.0.1", self.port));
            let _ = listener.join();
        }
        self.abort();
        let handles: Vec<JoinHandle<()>> = jsrt::sync::lock(&self.handlers).drain(..).collect();
        for handler in handles {
            let _ = handler.join();
        }
    }
}

impl Drop for Admission {
    fn drop(&mut self) {
        self.close();
    }
}

impl Gate {
    fn abort_all(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
        self.abort.abort();
        for socket in jsrt::sync::lock(&self.sockets).iter() {
            let _ = socket.shutdown(Shutdown::Both);
        }
    }
}

/// Aborts one relay from any thread.
#[derive(Clone)]
pub struct AbortHandle(Arc<Gate>);

impl AbortHandle {
    pub fn abort(&self) {
        self.0.abort_all();
    }
}

struct Head {
    method: String,
    target: String,
    headers: Vec<(String, String)>,
}

fn read_head(reader: &mut BufReader<TcpStream>) -> Option<Head> {
    let mut line = String::new();
    reader.read_line(&mut line).ok()?;
    let mut parts = line.split_whitespace();
    let method = parts.next()?.to_string();
    let target = parts.next()?.to_string();

    let mut headers = Vec::new();
    let mut size = line.len();
    loop {
        let mut header = String::new();
        if reader.read_line(&mut header).ok()? == 0 {
            return None;
        }
        size += header.len();
        if size > HEAD_LIMIT {
            return None;
        }
        let trimmed = header.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            break;
        }
        let (name, value) = trimmed.split_once(':')?;
        headers.push((name.trim().to_string(), value.trim().to_string()));
    }

    Some(Head {
        method,
        target,
        headers,
    })
}

fn find_header<'h>(head: &'h Head, name: &str) -> Option<&'h str> {
    head.headers
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, val)| val.as_str())
}

fn read_chunked_body(reader: &mut BufReader<TcpStream>) -> Option<Vec<u8>> {
    let mut body = Vec::new();
    loop {
        let mut size_line = String::new();
        reader.read_line(&mut size_line).ok()?;
        let size = usize::from_str_radix(size_line.trim().split(';').next()?, 16).ok()?;
        if size == 0 {
            let mut trailer = String::new();
            while reader.read_line(&mut trailer).ok()? > 2 {
                trailer.clear();
            }
            return Some(body);
        }
        let start = body.len();
        body.resize(start + size, 0);
        reader.read_exact(&mut body[start..]).ok()?;
        let mut crlf = [0u8; 2];
        reader.read_exact(&mut crlf).ok()?;
    }
}

fn read_body(reader: &mut BufReader<TcpStream>, head: &Head) -> Option<Vec<u8>> {
    if find_header(head, "transfer-encoding")
        .is_some_and(|val| val.eq_ignore_ascii_case("chunked"))
    {
        return read_chunked_body(reader);
    }
    let length: usize = find_header(head, "content-length")?.parse().ok()?;
    let mut body = vec![0; length];
    reader.read_exact(&mut body).ok()?;
    Some(body)
}

fn respond(stream: &mut TcpStream, status: &str, body: &[u8]) {
    let len = body.len();
    let head = concat!(
        "HTTP/1.1 ",
        "{status}\r\n",
        "Content-Type: application/json\r\n",
        "Content-Length: {len}\r\n",
        "Connection: close\r\n\r\n",
    );
    let formatted = head
        .replace("{status}", status)
        .replace("{len}", &len.to_string());
    let _ = stream.write_all(formatted.as_bytes());
    let _ = stream.write_all(body);
}

fn spawn_listener(
    listener: TcpListener,
    gate: Arc<Gate>,
    stop: Arc<AtomicBool>,
    handlers: Arc<Mutex<Vec<JoinHandle<()>>>>,
) -> JoinHandle<()> {
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            if stop.load(Ordering::SeqCst) {
                break;
            }
            let Ok(stream) = stream else { continue };
            let gate_conn = gate.clone();
            let handle_thread = std::thread::spawn(move || handle(&gate_conn, stream));
            jsrt::sync::lock(&handlers).push(handle_thread);
        }
    })
}

fn handle(gate: &Gate, stream: TcpStream) {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(gate.timeout));
    let Ok(read_half) = stream.try_clone() else {
        return;
    };
    let mut reader = BufReader::new(read_half);
    let mut writer = stream;
    let Some(head) = read_head(&mut reader) else {
        return;
    };

    let (path, query) = match head.target.split_once('?') {
        Some((path, query)) => (path.to_string(), Some(query.to_string())),
        None => (head.target.clone(), None),
    };
    let allowed_path = format!("{}/v1/messages", gate.prefix);
    if head.method != "POST" || path != allowed_path || find_header(&head, "origin").is_some() {
        respond(&mut writer, "404 Not Found", b"");
        return;
    }

    {
        let mut outcome = jsrt::sync::lock(&gate.outcome);
        if gate.cancelled.load(Ordering::SeqCst) || outcome.used {
            outcome.denied += 1;
            drop(outcome);
            respond(&mut writer, "400 Bad Request", CONSUMED.as_bytes());
            return;
        }
        outcome.used = true;
    }

    if let Ok(clone) = writer.try_clone() {
        jsrt::sync::lock(&gate.sockets).push(clone);
    }
    if let Err(failure) = forward(gate, &head, query.as_deref(), &mut reader, &mut writer) {
        jsrt::sync::lock(&gate.outcome).failure = Some(failure);
    }
    let _ = writer.shutdown(Shutdown::Both);
}

fn forward(
    gate: &Gate,
    head: &Head,
    query: Option<&str>,
    reader: &mut BufReader<TcpStream>,
    writer: &mut TcpStream,
) -> Result<(), String> {
    let payload = read_body(reader, head).ok_or("ValueError")?;
    let queried = gate.queried.as_deref();
    let payload = match restore_queried_turn(&payload, queried) {
        Ok(restored) => restored,
        Err(mismatch) => {
            jsrt::sync::lock(&gate.outcome).unrestored = Some(mismatch.to_string());
            payload
        }
    };
    let payload = if gate.one_shot.load(Ordering::SeqCst) {
        drop_message_breakpoints(&payload)
    } else {
        pin_message_breakpoint(&payload, queried)
    };
    let payload = if gate.eager.load(Ordering::SeqCst) {
        stream_tool_input(&payload)
    } else {
        payload
    };

    ultron_async::block_on(async {
        match select2(
            exchange(gate, head, query, payload, writer),
            gate.abort.cancelled(),
        )
        .await
        {
            Either::First(result) => result,
            Either::Second(()) => Err("Cancelled".into()),
        }
    })
}

fn build_upstream_transport(gate: &Gate) -> Result<ReqwestTransport, String> {
    let proxy_env = match &gate.proxy {
        Some(proxy) => ProxyEnv {
            http: Some(proxy.raw_url.clone()),
            https: Some(proxy.raw_url.clone()),
            no_proxy: String::new(),
        },
        None => ProxyEnv::default(),
    };
    let config = ClientConfig {
        proxy: Some(proxy_env),
        extra_roots: Vec::new(),
    };
    let transport =
        ReqwestTransport::configured(config, Some(gate.timeout)).map_err(|_| "OSError")?;
    Ok(transport.with_idle_timeout(Some(gate.timeout.min(gate.idle))))
}

fn build_upstream_request(
    gate: &Gate,
    head: &Head,
    query: Option<&str>,
    payload: Vec<u8>,
) -> Result<HttpRequest, String> {
    const DROPPED: &[&str] = &[
        "host",
        "connection",
        "content-length",
        "transfer-encoding",
        "proxy-authorization",
        "proxy-connection",
        "accept-encoding",
    ];
    let mut headers = HeaderMap::new();
    for (name, value) in &head.headers {
        let lower = name.to_ascii_lowercase();
        if !DROPPED.contains(&lower.as_str()) {
            headers.insert(lower, value.clone());
        }
    }
    headers.insert("accept-encoding".into(), "identity".into());
    let body = String::from_utf8(payload).map_err(|_| "UnicodeDecodeError".to_string())?;
    Ok(HttpRequest {
        method: "POST".into(),
        url: gate.upstream.messages_url(query),
        headers,
        body,
    })
}

fn record_response_headers(gate: &Gate, status: u16, headers: &HeaderMap) {
    let mut outcome = jsrt::sync::lock(&gate.outcome);
    let get = |name: &str| headers.get(name).cloned();
    outcome.request_id = get("request-id").or_else(|| get("x-request-id"));
    outcome.unified_status = get("anthropic-ratelimit-unified-status");
    outcome.unified_reset = get("anthropic-ratelimit-unified-reset");
    outcome.status = Some(status);
}

fn status_reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        402 => "Payment Required",
        403 => "Forbidden",
        404 => "Not Found",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        529 => "Overloaded",
        _ => "Unknown",
    }
}

fn write_response_head(
    status: u16,
    headers: &HeaderMap,
    writer: &mut TcpStream,
) -> Result<(), String> {
    let mut out = format!("HTTP/1.1 {status} {}\r\n", status_reason(status));
    for (name, value) in headers {
        if !matches!(
            name.as_str(),
            "connection" | "transfer-encoding" | "server" | "date"
        ) {
            out.push_str(&format!("{name}: {value}\r\n"));
        }
    }
    out.push_str("Connection: close\r\n\r\n");
    writer
        .write_all(out.as_bytes())
        .map_err(|_| "BrokenPipeError".into())
}

async fn relay_response_body(
    gate: &Gate,
    status: u16,
    body: &mut dyn ai_types::http::Body,
    writer: &mut TcpStream,
) -> Result<(), String> {
    let idle = gate.timeout.min(gate.idle);
    loop {
        let chunk = match ultron_async::timeout(idle, body.next_chunk()).await {
            Err(_) => return Err("UpstreamIdle".into()),
            Ok(Err(_)) => return Err("IncompleteRead".into()),
            Ok(Ok(None)) => return Ok(()),
            Ok(Ok(Some(chunk))) => chunk,
        };
        {
            let mut outcome = jsrt::sync::lock(&gate.outcome);
            if status == 200 {
                outcome.capture.feed(&chunk)?;
            } else if outcome.error_body.len() < ERROR_BODY_LIMIT {
                outcome.error_body.extend_from_slice(&chunk);
            }
        }
        writer.write_all(&chunk).map_err(|_| "BrokenPipeError")?;
        writer.flush().map_err(|_| "BrokenPipeError")?;
    }
}

async fn exchange(
    gate: &Gate,
    head: &Head,
    query: Option<&str>,
    payload: Vec<u8>,
    writer: &mut TcpStream,
) -> Result<(), String> {
    let transport = build_upstream_transport(gate)?;
    let request = build_upstream_request(gate, head, query, payload)?;
    let mut response = match ultron_async::timeout(gate.timeout, transport.send(request)).await {
        Err(_) => return Err("TimeoutError".into()),
        Ok(Err(error)) => {
            if error.to_ascii_lowercase().contains("connect") {
                return Err("ConnectionError".into());
            }
            return Err("OSError".into());
        }
        Ok(Ok(response)) => response,
    };

    record_response_headers(gate, response.status, &response.headers);
    write_response_head(response.status, &response.headers, writer)?;
    relay_response_body(gate, response.status, response.body.as_mut(), writer).await
}
