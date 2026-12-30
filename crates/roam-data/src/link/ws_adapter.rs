//! Loopback `/chord` RFC 6455 WebSocket adapter built on `ultron-websocket` and `tokio::net`.

use super::{Link, LinkError};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::sync::{Notify, mpsc};
use websocket::{ClientHandshake, Message, MessageDecoder, accept_key, encode_message};

/// Default WebSocket frame cap matching upstream `DEFAULT_LINK_PAYLOAD` (1 MiB).
pub const DEFAULT_WS_MAX_PAYLOAD: usize = 1024 * 1024;
/// WebSocket subprotocol identifier for Chord Link Wire v6.
pub const CHORD_SUBPROTOCOL: &str = "pi.chord.v6";
const MAX_HTTP_HEADER_BYTES: usize = 16 * 1024;
const CLOSE_PROTOCOL_ERROR: u16 = 1002;
const CLOSE_UNSUPPORTED_DATA: u16 = 1003;
const CLOSE_MESSAGE_TOO_BIG: u16 = 1009;

/// Configuration for `/chord` WebSocket server and client endpoints.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WsConfig {
    pub path: String,
    pub max_payload: usize,
    pub channel_capacity: usize,
}

impl WsConfig {
    pub fn chord() -> Self {
        Self {
            path: "/chord".to_owned(),
            max_payload: DEFAULT_WS_MAX_PAYLOAD,
            channel_capacity: 256,
        }
    }

    pub fn with_max_payload(mut self, max_payload: usize) -> Self {
        self.max_payload = max_payload;
        self
    }

    pub fn with_path(mut self, path: impl Into<String>) -> Self {
        self.path = path.into();
        self
    }
}

/// Accept an incoming TCP stream as a `/chord` WebSocket [`Link`], rejecting non-upgrade requests,
/// text frames (close 1003), and payloads exceeding `config.max_payload` (close 1009).
pub async fn accept_ws_stream(mut stream: TcpStream, config: &WsConfig) -> Result<Link, LinkError> {
    drop(stream.set_nodelay(true));
    let (raw_head, leftover) = read_http_head(&mut stream).await?;
    let key = validate_server_upgrade(&raw_head, &config.path, &mut stream).await?;
    let accept = accept_key(&key);
    let response = format!(
        "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
    );
    stream
        .write_all(response.as_bytes())
        .await
        .map_err(|err| LinkError::Io(err.to_string()))?;

    Ok(spawn_ws_link(stream, leftover, true, config))
}

/// Complete a `/chord` WebSocket upgrade on a TCP stream whose HTTP/1.1 request head was already
/// parsed and admitted by the server's `HostPolicy`.
pub async fn upgrade_admitted_ws_stream(
    stream: TcpStream,
    key: &str,
    leftover: Vec<u8>,
    config: &WsConfig,
) -> Result<Link, LinkError> {
    upgrade_admitted_ws_stream_with_protocol(stream, key, None, leftover, config).await
}

/// Complete an admitted `/chord` WebSocket upgrade, echoing `protocol` in `Sec-WebSocket-Protocol` when negotiated.
pub async fn upgrade_admitted_ws_stream_with_protocol(
    mut stream: TcpStream,
    key: &str,
    protocol: Option<&str>,
    leftover: Vec<u8>,
    config: &WsConfig,
) -> Result<Link, LinkError> {
    drop(stream.set_nodelay(true));
    let accept = accept_key(key);
    let response = match protocol {
        Some(proto) => format!(
            "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\nSec-WebSocket-Protocol: {proto}\r\n\r\n"
        ),
        None => format!(
            "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
        ),
    };
    stream
        .write_all(response.as_bytes())
        .await
        .map_err(|err| LinkError::Io(err.to_string()))?;

    Ok(spawn_ws_link(stream, leftover, true, config))
}

/// Connect to a `/chord` WebSocket server on `addr` and return a binary-frame [`Link`].
pub async fn connect_ws(addr: SocketAddr, config: &WsConfig) -> Result<Link, LinkError> {
    let mut stream = TcpStream::connect(addr)
        .await
        .map_err(|err| LinkError::Io(err.to_string()))?;
    drop(stream.set_nodelay(true));

    let handshake = ClientHandshake::new(None);
    let mut request = format!("GET {} HTTP/1.1\r\nHost: {addr}\r\n", config.path);
    for (name, value) in handshake.request_headers() {
        request.push_str(&format!("{name}: {value}\r\n"));
    }
    request.push_str("\r\n");
    stream
        .write_all(request.as_bytes())
        .await
        .map_err(|err| LinkError::Io(err.to_string()))?;

    let (raw_head, leftover) = read_http_head(&mut stream).await?;
    let (first_line, headers) = split_http_head(&raw_head)?;
    let status = first_line
        .split_whitespace()
        .nth(1)
        .and_then(|code| code.parse::<u16>().ok())
        .ok_or_else(|| LinkError::Protocol(format!("invalid HTTP status line: {first_line}")))?;
    if !handshake.accepted(status, &|name| headers.get(name).cloned()) {
        return Err(LinkError::Protocol(format!(
            "WebSocket upgrade rejected with status {status}"
        )));
    }

    Ok(spawn_ws_link(stream, leftover, false, config))
}

async fn read_http_head(stream: &mut TcpStream) -> Result<(String, Vec<u8>), LinkError> {
    let mut buf = Vec::with_capacity(512);
    let mut chunk = [0u8; 1024];
    loop {
        if let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = std::str::from_utf8(&buf[..end])
                .map_err(|err| LinkError::Protocol(format!("invalid UTF-8 in HTTP headers: {err}")))?
                .to_owned();
            return Ok((head, buf[end + 4..].to_vec()));
        }
        if buf.len() >= MAX_HTTP_HEADER_BYTES {
            return Err(LinkError::Protocol("HTTP upgrade header exceeded 16 KiB".to_owned()));
        }
        let n = stream
            .read(&mut chunk)
            .await
            .map_err(|err| LinkError::Io(err.to_string()))?;
        if n == 0 {
            return Err(LinkError::Closed);
        }
        buf.extend_from_slice(&chunk[..n]);
    }
}

fn split_http_head(head: &str) -> Result<(&str, HashMap<String, String>), LinkError> {
    let mut lines = head.split("\r\n");
    let first = lines
        .next()
        .ok_or_else(|| LinkError::Protocol("empty HTTP head".to_owned()))?;
    let mut headers = HashMap::new();
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_owned());
        }
    }
    Ok((first, headers))
}

async fn validate_server_upgrade(
    raw_head: &str,
    expected_path: &str,
    stream: &mut TcpStream,
) -> Result<String, LinkError> {
    let (first_line, headers) = split_http_head(raw_head)?;
    let mut parts = first_line.split_whitespace();
    let method = parts.next().unwrap_or_default();
    let target = parts.next().unwrap_or_default();
    if method != "GET" || target.split('?').next().unwrap_or(target) != expected_path {
        drop(
            stream
                .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                .await,
        );
        return Err(LinkError::Protocol(format!(
            "unexpected WebSocket target {method} {target}, expected GET {expected_path}"
        )));
    }
    let upgrade_ok = headers
        .get("upgrade")
        .is_some_and(|v| v.eq_ignore_ascii_case("websocket"))
        && headers.get("sec-websocket-version").is_some_and(|v| v == "13");
    let key = headers.get("sec-websocket-key").filter(|v| !v.is_empty()).cloned();
    match (upgrade_ok, key) {
        (true, Some(sec_key)) => Ok(sec_key),
        _ => {
            drop(
                stream
                    .write_all(b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                    .await,
            );
            Err(LinkError::Protocol("invalid WebSocket upgrade headers".to_owned()))
        }
    }
}

struct WsWriterTask {
    writer: OwnedWriteHalf,
    out_rx: mpsc::Receiver<Vec<u8>>,
    ctrl_rx: mpsc::Receiver<Message>,
    closed: Arc<AtomicBool>,
    close_notify: Arc<Notify>,
    is_server: bool,
    mask_seq: u32,
}

impl WsWriterTask {
    async fn run(mut self) {
        loop {
            let next_msg = if let Ok(ctrl) = self.ctrl_rx.try_recv() {
                Some(ctrl)
            } else if self.closed.load(Ordering::Acquire) {
                Some(Message::Close(Some(1000), "revoked".to_owned()))
            } else {
                tokio::select! {
                    biased;
                    ctrl = self.ctrl_rx.recv() => ctrl,
                    () = self.close_notify.notified() => {
                        Some(
                            self.ctrl_rx
                                .try_recv()
                                .unwrap_or_else(|_| Message::Close(Some(1000), "revoked".to_owned())),
                        )
                    }
                    data = self.out_rx.recv() => data.map(Message::Binary),
                }
            };
            let Some(msg) = next_msg else {
                break;
            };
            let is_close = matches!(msg, Message::Close(_, _));
            let mask = if self.is_server {
                None
            } else {
                self.mask_seq = self.mask_seq.wrapping_add(1);
                Some((self.mask_seq.wrapping_mul(0x9e37_79b9) ^ 0x51a7_3c1d).to_be_bytes())
            };
            let encoded = encode_message(&msg, mask);
            if self.writer.write_all(&encoded).await.is_err() || is_close {
                break;
            }
        }
        self.closed.store(true, Ordering::Release);
        drop(self.writer.shutdown().await);
    }
}

struct WsReaderTask {
    reader: OwnedReadHalf,
    decoder: MessageDecoder,
    in_tx: mpsc::Sender<Vec<u8>>,
    ctrl_tx: mpsc::Sender<Message>,
    closed: Arc<AtomicBool>,
    close_notify: Arc<Notify>,
}

impl WsReaderTask {
    async fn run(mut self, leftover: Vec<u8>) {
        if !leftover.is_empty() && !self.feed(&leftover).await {
            self.closed.store(true, Ordering::Release);
            self.close_notify.notify_waiters();
            return;
        }
        let mut buf = vec![0u8; 16 * 1024];
        while !self.closed.load(Ordering::Acquire) {
            let read_res = tokio::select! {
                biased;
                () = self.close_notify.notified() => break,
                res = self.reader.read(&mut buf) => res,
            };
            match read_res {
                Ok(n) if n > 0 => {
                    if !self.feed(&buf[..n]).await {
                        break;
                    }
                }
                _ => break,
            }
        }
        self.closed.store(true, Ordering::Release);
        self.close_notify.notify_waiters();
    }

    async fn feed(&mut self, chunk: &[u8]) -> bool {
        let messages = match self.decoder.push(chunk) {
            Ok(messages) => messages,
            Err(err) => {
                let code = if err.contains("Message too large") {
                    CLOSE_MESSAGE_TOO_BIG
                } else {
                    CLOSE_PROTOCOL_ERROR
                };
                drop(self.ctrl_tx.send(Message::Close(Some(code), err)).await);
                return false;
            }
        };
        for msg in messages {
            match msg {
                Message::Binary(payload) => {
                    if self.in_tx.send(payload).await.is_err() {
                        return false;
                    }
                }
                Message::Text(_) => {
                    let close = Message::Close(
                        Some(CLOSE_UNSUPPORTED_DATA),
                        "Chord links require binary frames".to_owned(),
                    );
                    drop(self.ctrl_tx.send(close).await);
                    return false;
                }
                Message::Ping(data) => {
                    drop(self.ctrl_tx.try_send(Message::Pong(data)));
                }
                Message::Pong(_) => {}
                Message::Close(code, reason) => {
                    drop(self.ctrl_tx.try_send(Message::Close(code, reason)));
                    return false;
                }
            }
        }
        true
    }
}

fn spawn_ws_link(stream: TcpStream, leftover: Vec<u8>, is_server: bool, config: &WsConfig) -> Link {
    let cap = config.channel_capacity.max(1);
    let (out_tx, out_rx) = mpsc::channel::<Vec<u8>>(cap);
    let (in_tx, in_rx) = mpsc::channel::<Vec<u8>>(cap);
    let (ctrl_tx, ctrl_rx) = mpsc::channel::<Message>(16);
    let closed = Arc::new(AtomicBool::new(false));
    let close_notify = Arc::new(Notify::new());
    let (reader, writer) = stream.into_split();

    tokio::spawn(
        WsWriterTask {
            writer,
            out_rx,
            ctrl_rx,
            closed: closed.clone(),
            close_notify: close_notify.clone(),
            is_server,
            mask_seq: 0,
        }
        .run(),
    );
    let decoder = if is_server {
        MessageDecoder::server(config.max_payload)
    } else {
        MessageDecoder::client(config.max_payload)
    };
    tokio::spawn(
        WsReaderTask {
            reader,
            decoder,
            in_tx,
            ctrl_tx,
            closed: closed.clone(),
            close_notify: close_notify.clone(),
        }
        .run(leftover),
    );

    Link::from_channels(out_tx, in_rx, closed, close_notify, config.max_payload)
}
