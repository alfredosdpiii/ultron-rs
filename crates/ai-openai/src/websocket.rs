//! A WebSocket client matching Node's `WebSocket` (undici) behavior for OpenAI providers: an
//! HTTP/1.1 upgrade (`ws:`/`wss:`) carrying the request's headers over `ultron_http` +
//! `tls_crypto_shim`, then RFC 6455 messages ([`websocket`]). Every handshake failure is an
//! `error` event without details; a connection lost without a close frame produces an `error`,
//! then a 1006 closure; close frames are echoed; pings are answered.

use std::io::{ErrorKind, Read, Write};
use std::net::{Shutdown, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::Duration;

use ai_types::http::{BoxFuture, HeaderMap};
use tls_crypto_shim::{TlsContext, TlsMode, TlsStream, min_version};
use ultron_async::channel::{
    OneshotSender, Receiver, Sender, oneshot_channel, unbounded_channel,
};
use ultron_http::{Request, Url, codec};
use websocket::{ClientHandshake, Message, MessageDecoder, encode_message};

pub use ai_types::http::{NO_WEBSOCKET, WebSocketConnection, WsEvent};

/// The message of undici's detail-less `error` event, as the providers report it
/// (`extractWebSocketError`).
pub const WEBSOCKET_ERROR: &str = "WebSocket error";

const MAX_MESSAGE: usize = 64 * 1024 * 1024;
const READ_BUFFER_BYTES: usize = 64 * 1024;
const MAX_HANDSHAKE_HEAD_BYTES: usize = 64 * 1024;
const TLS_POLL_TIMEOUT: Duration = Duration::from_millis(5);
const CLOSE_FLUSH_TIMEOUT: Duration = Duration::from_secs(5);
const CLOSE_CODE_NORMAL: u16 = 1000;
const CLOSE_CODE_PROTOCOL_ERROR: u16 = 1002;
const CLOSE_CODE_NO_STATUS: u16 = 1005;
const CLOSE_CODE_ABNORMAL: u16 = 1006;

enum Outbound {
    Text(String),
    Control(Message),
    Close(u16, String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SocketState {
    Open,
    Failed,
    Closed,
}

struct Socket {
    outbound: mpsc::Sender<Outbound>,
    events: Receiver<WsEvent>,
    closed: Arc<AtomicBool>,
    state: SocketState,
}

impl Socket {
    fn abnormal_close() -> WsEvent {
        WsEvent::Closed {
            code: CLOSE_CODE_ABNORMAL,
            reason: String::new(),
            was_clean: false,
        }
    }

    async fn read_event(&mut self) -> WsEvent {
        match self.state {
            SocketState::Open => {}
            SocketState::Failed => {
                self.state = SocketState::Closed;
                return Self::abnormal_close();
            }
            SocketState::Closed => return Self::abnormal_close(),
        }
        match self.events.recv().await {
            Some(event @ WsEvent::Closed { .. }) => {
                self.state = SocketState::Closed;
                event
            }
            Some(event @ WsEvent::Error(_)) => {
                self.state = SocketState::Failed;
                event
            }
            Some(event) => event,
            None => {
                self.state = SocketState::Closed;
                Self::abnormal_close()
            }
        }
    }

    fn try_recv_event(&mut self) -> Option<Option<WsEvent>> {
        let mut fut = std::pin::pin!(self.events.recv());
        let waker = std::task::Waker::noop();
        let mut context = std::task::Context::from_waker(waker);
        match std::future::Future::poll(fut.as_mut(), &mut context) {
            std::task::Poll::Ready(event) => Some(event),
            std::task::Poll::Pending => None,
        }
    }

    fn check_open(&mut self) -> bool {
        if self.state != SocketState::Open || self.closed.load(Ordering::SeqCst) {
            self.state = SocketState::Closed;
            return false;
        }
        while let Some(received) = self.try_recv_event() {
            let is_closed = matches!(
                received,
                None | Some(WsEvent::Closed { .. }) | Some(WsEvent::Error(_))
            );
            if is_closed {
                self.state = SocketState::Closed;
                return false;
            }
        }
        !self.closed.load(Ordering::SeqCst)
    }
}

impl WebSocketConnection for Socket {
    fn send_text<'a>(&'a mut self, text: &'a str) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            if self.state != SocketState::Open || self.closed.load(Ordering::SeqCst) {
                return;
            }
            if self.outbound.send(Outbound::Text(text.to_string())).is_err() {
                self.state = SocketState::Failed;
            }
        })
    }

    fn next_event(&mut self) -> BoxFuture<'_, WsEvent> {
        Box::pin(self.read_event())
    }

    fn close<'a>(&'a mut self, code: u16, reason: &'a str) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            if self.state == SocketState::Open && !self.closed.swap(true, Ordering::SeqCst) {
                let _ = self
                    .outbound
                    .send(Outbound::Close(code, reason.to_string()));
            }
            self.state = SocketState::Closed;
        })
    }

    fn is_open(&mut self) -> BoxFuture<'_, bool> {
        Box::pin(async move { self.check_open() })
    }
}

fn parse_websocket_http_url(url: &str) -> Result<String, String> {
    let parsed = ultron_encoding::Url::parse(url)
        .map_err(|err| format!("Failed to construct 'WebSocket': {err}"))?;
    let scheme = match parsed.scheme() {
        "ws" | "http" => "http",
        "wss" | "https" => "https",
        other => {
            let prefix = "Failed to construct 'WebSocket': The URL's scheme must be either";
            return Err(format!(
                "{prefix} 'http', 'https', 'ws', or 'wss'. '{other}:' is not allowed."
            ));
        }
    };
    let rendered = parsed.to_string();
    let (_, rest) = rendered
        .split_once(':')
        .ok_or_else(|| WEBSOCKET_ERROR.to_string())?;
    Ok(format!("{scheme}:{rest}"))
}

fn build_upgrade_request(
    http_url: &str,
    headers: &HeaderMap,
    handshake: &ClientHandshake,
) -> Result<Vec<u8>, String> {
    let mut request = Request::get(http_url).map_err(|_| WEBSOCKET_ERROR.to_string())?;
    for (name, value) in headers {
        request.headers.insert(name, value);
    }
    for (name, value) in handshake.request_headers() {
        request.headers.insert(name, &value);
    }
    Ok(codec::write_request(&request))
}

fn perform_handshake<S: Read + Write>(
    stream: &mut S,
    wire: &[u8],
    handshake: &ClientHandshake,
) -> Result<Vec<u8>, String> {
    stream
        .write_all(wire)
        .and_then(|()| stream.flush())
        .map_err(|_| WEBSOCKET_ERROR.to_string())?;

    let mut head_bytes = Vec::new();
    let mut chunk = [0u8; 4096];
    let (head_block, leftover) = loop {
        if let Some((block, rest)) = codec::take_header_block(&head_bytes) {
            break (block.to_vec(), rest.to_vec());
        }
        if head_bytes.len() > MAX_HANDSHAKE_HEAD_BYTES {
            return Err(WEBSOCKET_ERROR.into());
        }
        let read = match stream.read(&mut chunk) {
            Ok(0) => return Err(WEBSOCKET_ERROR.into()),
            Ok(count) => count,
            Err(error) if error.kind() == ErrorKind::Interrupted => continue,
            Err(_) => return Err(WEBSOCKET_ERROR.into()),
        };
        head_bytes.extend_from_slice(&chunk[..read]);
    };

    let (_, status, headers) =
        codec::parse_head(&head_block).map_err(|_| WEBSOCKET_ERROR.to_string())?;
    let header = |name: &str| headers.get(name).map(str::to_string);
    if !handshake.accepted(status.0, &header) {
        return Err(WEBSOCKET_ERROR.into());
    }
    Ok(leftover)
}

fn write_outbound<S: Write>(stream: &mut S, item: Outbound) -> bool {
    match item {
        Outbound::Text(text) => {
            let frame = encode_message(&Message::Text(text), Some(jsrt::random::bytes::<4>()));
            stream.write_all(&frame).and_then(|()| stream.flush()).is_ok()
        }
        Outbound::Control(message) => {
            let frame = encode_message(&message, Some(jsrt::random::bytes::<4>()));
            stream.write_all(&frame).and_then(|()| stream.flush()).is_ok()
        }
        Outbound::Close(code, reason) => {
            let close = Message::Close(Some(code), reason);
            let frame = encode_message(&close, Some(jsrt::random::bytes::<4>()));
            let _ = stream.write_all(&frame);
            let _ = stream.flush();
            false
        }
    }
}

fn handle_decoded_message(
    message: Message,
    outbound: &mpsc::Sender<Outbound>,
    closed: &AtomicBool,
    events: &Sender<WsEvent>,
) -> bool {
    match message {
        Message::Text(text) => events.send(WsEvent::Text(text)).is_ok(),
        Message::Binary(bytes) => events.send(WsEvent::Binary(bytes)).is_ok(),
        Message::Ping(payload) => {
            let _ = outbound.send(Outbound::Control(Message::Pong(payload)));
            true
        }
        Message::Pong(_) => true,
        Message::Close(code, reason) => {
            if !closed.swap(true, Ordering::SeqCst) {
                let _ = outbound.send(Outbound::Close(
                    code.unwrap_or(CLOSE_CODE_NORMAL),
                    String::new(),
                ));
            }
            let _ = events.send(WsEvent::Closed {
                code: code.unwrap_or(CLOSE_CODE_NO_STATUS),
                reason,
                was_clean: true,
            });
            false
        }
    }
}

fn feed_chunk(
    decoder: &mut MessageDecoder,
    chunk: &[u8],
    outbound: &mpsc::Sender<Outbound>,
    closed: &AtomicBool,
    events: &Sender<WsEvent>,
) -> bool {
    let Ok(messages) = decoder.push(chunk) else {
        if !closed.swap(true, Ordering::SeqCst) {
            let _ = outbound.send(Outbound::Close(CLOSE_CODE_PROTOCOL_ERROR, String::new()));
        }
        let _ = events.send(WsEvent::Error(WEBSOCKET_ERROR.into()));
        return false;
    };
    for message in messages {
        if !handle_decoded_message(message, outbound, closed, events) {
            return false;
        }
    }
    true
}

fn plain_write_loop(mut stream: TcpStream, rx: mpsc::Receiver<Outbound>, closed: Arc<AtomicBool>) {
    let _ = stream.set_write_timeout(Some(CLOSE_FLUSH_TIMEOUT));
    while let Ok(item) = rx.recv() {
        if !write_outbound(&mut stream, item) {
            break;
        }
    }
    closed.store(true, Ordering::SeqCst);
    let _ = stream.shutdown(Shutdown::Write);
}

fn plain_read_loop(
    mut stream: TcpStream,
    leftover: Vec<u8>,
    outbound: mpsc::Sender<Outbound>,
    closed: Arc<AtomicBool>,
    events: Sender<WsEvent>,
) {
    let mut decoder = MessageDecoder::client(MAX_MESSAGE);
    if !leftover.is_empty() && !feed_chunk(&mut decoder, &leftover, &outbound, &closed, &events) {
        return;
    }
    let mut buffer = vec![0u8; READ_BUFFER_BYTES];
    loop {
        match stream.read(&mut buffer) {
            Ok(0) => {
                closed.store(true, Ordering::SeqCst);
                let _ = events.send(WsEvent::Error(WEBSOCKET_ERROR.into()));
                break;
            }
            Ok(count) => {
                if !feed_chunk(&mut decoder, &buffer[..count], &outbound, &closed, &events) {
                    break;
                }
            }
            Err(error) if error.kind() == ErrorKind::Interrupted => {}
            Err(_) => {
                closed.store(true, Ordering::SeqCst);
                let _ = events.send(WsEvent::Error(WEBSOCKET_ERROR.into()));
                break;
            }
        }
    }
}

fn connect_plain(
    mut stream: TcpStream,
    wire: &[u8],
    handshake: &ClientHandshake,
) -> Result<Box<dyn WebSocketConnection>, String> {
    let leftover = perform_handshake(&mut stream, wire, handshake)?;
    let write_stream = stream.try_clone().map_err(|_| WEBSOCKET_ERROR.to_string())?;
    let (out_tx, out_rx) = mpsc::channel();
    let (event_tx, event_rx) = unbounded_channel();
    let closed = Arc::new(AtomicBool::new(false));

    let write_closed = Arc::clone(&closed);
    std::thread::Builder::new()
        .name("ai-ws-writer".into())
        .spawn(move || plain_write_loop(write_stream, out_rx, write_closed))
        .map_err(|_| WEBSOCKET_ERROR.to_string())?;

    let read_out = out_tx.clone();
    let read_closed = Arc::clone(&closed);
    std::thread::Builder::new()
        .name("ai-ws-reader".into())
        .spawn(move || plain_read_loop(stream, leftover, read_out, read_closed, event_tx))
        .map_err(|_| WEBSOCKET_ERROR.to_string())?;

    Ok(Box::new(Socket {
        outbound: out_tx,
        events: event_rx,
        closed,
        state: SocketState::Open,
    }))
}

fn open_tls_stream(
    tcp: TcpStream,
    wire: &[u8],
    handshake: &ClientHandshake,
) -> Result<(TlsStream<TcpStream>, Vec<u8>), String> {
    let mut context =
        TlsContext::new(TlsMode::Client, min_version()).map_err(|_| WEBSOCKET_ERROR.to_string())?;
    context
        .verify_server_certificates()
        .map_err(|_| WEBSOCKET_ERROR.to_string())?;

    let tcp_ctrl = tcp.try_clone().map_err(|_| WEBSOCKET_ERROR.to_string())?;
    let mut tls =
        TlsStream::client_connect(&context, tcp).map_err(|_| WEBSOCKET_ERROR.to_string())?;
    let leftover = perform_handshake(&mut tls, wire, handshake)?;
    let _ = tcp_ctrl.set_read_timeout(Some(TLS_POLL_TIMEOUT));
    Ok((tls, leftover))
}

fn drain_tls_writes(tls: &mut TlsStream<TcpStream>, rx: &mpsc::Receiver<Outbound>) -> bool {
    loop {
        match rx.try_recv() {
            Ok(item) => {
                if !write_outbound(tls, item) {
                    return false;
                }
            }
            Err(mpsc::TryRecvError::Empty) => return true,
            Err(mpsc::TryRecvError::Disconnected) => return false,
        }
    }
}

fn tls_io_loop(
    mut tls: TlsStream<TcpStream>,
    leftover: Vec<u8>,
    outbound: mpsc::Sender<Outbound>,
    out_rx: mpsc::Receiver<Outbound>,
    closed: Arc<AtomicBool>,
    events: Sender<WsEvent>,
) {
    let mut decoder = MessageDecoder::client(MAX_MESSAGE);
    let mut open =
        leftover.is_empty() || feed_chunk(&mut decoder, &leftover, &outbound, &closed, &events);
    let mut buffer = vec![0u8; READ_BUFFER_BYTES];
    while open {
        if !drain_tls_writes(&mut tls, &out_rx) {
            break;
        }
        match tls.read(&mut buffer) {
            Ok(0) => {
                closed.store(true, Ordering::SeqCst);
                let _ = events.send(WsEvent::Error(WEBSOCKET_ERROR.into()));
                open = false;
            }
            Ok(count) => {
                open = feed_chunk(&mut decoder, &buffer[..count], &outbound, &closed, &events);
            }
            Err(error)
                if matches!(
                    error.kind(),
                    ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted
                ) => {}
            Err(_) => {
                closed.store(true, Ordering::SeqCst);
                let _ = events.send(WsEvent::Error(WEBSOCKET_ERROR.into()));
                open = false;
            }
        }
    }
    let _ = drain_tls_writes(&mut tls, &out_rx);
    closed.store(true, Ordering::SeqCst);
    let _ = tls.shutdown();
}

fn connect_tls(
    tcp: TcpStream,
    wire: &[u8],
    handshake: &ClientHandshake,
    ready_tx: OneshotSender<Result<Box<dyn WebSocketConnection>, String>>,
) {
    let (tls, leftover) = match open_tls_stream(tcp, wire, handshake) {
        Ok(opened) => opened,
        Err(error) => {
            let _ = ready_tx.send(Err(error));
            return;
        }
    };
    let (out_tx, out_rx) = mpsc::channel();
    let (event_tx, event_rx) = unbounded_channel();
    let closed = Arc::new(AtomicBool::new(false));
    let socket: Box<dyn WebSocketConnection> = Box::new(Socket {
        outbound: out_tx.clone(),
        events: event_rx,
        closed: Arc::clone(&closed),
        state: SocketState::Open,
    });
    if ready_tx.send(Ok(socket)).is_err() {
        return;
    }
    tls_io_loop(tls, leftover, out_tx, out_rx, closed, event_tx);
}

fn run_connect(
    url: Url,
    wire: Vec<u8>,
    handshake: ClientHandshake,
    ready_tx: OneshotSender<Result<Box<dyn WebSocketConnection>, String>>,
) {
    let Ok(tcp) = TcpStream::connect((url.host.as_str(), url.port)) else {
        let _ = ready_tx.send(Err(WEBSOCKET_ERROR.into()));
        return;
    };
    if url.is_tls() {
        connect_tls(tcp, &wire, &handshake, ready_tx);
    } else {
        let result = connect_plain(tcp, &wire, &handshake);
        let _ = ready_tx.send(result);
    }
}

/// Open `url` (`ws:` or `wss:`) over HTTP/1.1 with `headers`; any handshake failure is
/// [`WEBSOCKET_ERROR`].
pub async fn connect(
    url: &str,
    headers: &HeaderMap,
) -> Result<Box<dyn WebSocketConnection>, String> {
    let http_url = parse_websocket_http_url(url)?;
    let parsed = Url::parse(&http_url).map_err(|_| WEBSOCKET_ERROR.to_string())?;
    let handshake = ClientHandshake::new(None);
    let wire = build_upgrade_request(&http_url, headers, &handshake)?;

    let (ready_tx, ready_rx) = oneshot_channel();
    std::thread::Builder::new()
        .name("ai-ws-connect".into())
        .spawn(move || run_connect(parsed, wire, handshake, ready_tx))
        .map_err(|_| WEBSOCKET_ERROR.to_string())?;

    ready_rx
        .await
        .unwrap_or_else(|| Err(WEBSOCKET_ERROR.into()))
}
