//! The Radius relay's WebSocket client: an HTTP/1.1 upgrade (`ws:`/`wss:` over `ultron_http`, no proxy, no
//! extensions) offering one subprotocol and an `authorization` header, then RFC 6455 messages ([`websocket`]). Every
//! handshake failure (refused, a status other than 101, a wrong `Sec-WebSocket-Accept`, a missing or different
//! subprotocol) is reported as `Radius WebSocket connection failed`. A connection lost without a close frame produces
//! an error event followed by a 1006 closure. Pings are answered; sends go through one ordered writer with the
//! relay's pending-byte limit (`OrderedWebSocketWriter`).

use std::io::{ErrorKind, Read, Write};
use std::net::{Shutdown, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc;
use std::time::Duration;

use tls_crypto_shim::{TlsContext, TlsMode, TlsStream, min_version};
use ultron_async::channel::{OneshotReceiver, OneshotSender, Receiver, Sender, oneshot_channel, unbounded_channel};
use ultron_http::{Request, Url, codec};
use websocket::{ClientHandshake, Message, MessageDecoder, encode_message};

/// Error message for a failed or dropped WebSocket connection without details.
pub const CONNECTION_FAILED: &str = "Radius WebSocket connection failed";
/// The largest message the relay reads (a protocol frame plus the data envelope, generously).
const MAX_MESSAGE: usize = protocol::DEFAULT_MAX_FRAME_LENGTH * 4;
/// How long the writer has to put a close frame on the wire after the socket is closed.
const CLOSE_FLUSH_TIMEOUT: Duration = Duration::from_secs(5);
const READ_BUFFER_BYTES: usize = 64 * 1024;
const TLS_POLL_TIMEOUT: Duration = Duration::from_millis(5);
const MAX_HANDSHAKE_HEAD_BYTES: usize = 64 * 1024;
const CLOSE_CODE_NORMAL: u16 = 1000;
const CLOSE_CODE_PROTOCOL_ERROR: u16 = 1002;
const CLOSE_CODE_NO_STATUS: u16 = 1005;
const CLOSE_CODE_ABNORMAL: u16 = 1006;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WsEvent {
    Text(String),
    Binary(Vec<u8>),
    /// The `close` event: the peer's code (1005 without one, 1006 without a close frame) and reason.
    Closed {
        code: u16,
        reason: String,
    },
    /// The `error` event.
    Error(String),
}

enum Out {
    Message(Message, usize),
    Close(u16, String),
}

/// The ordered writer (`OrderedWebSocketWriter`): sends are queued in order and rejected once the socket is closed
/// or `max_pending` bytes are waiting.
#[derive(Clone)]
pub struct WsWriter {
    tx: mpsc::Sender<Out>,
    closed: Arc<AtomicBool>,
    pending: Arc<AtomicUsize>,
    max_pending: usize,
}

impl WsWriter {
    pub fn send(&self, message: Message) -> Result<(), String> {
        if self.closed.load(Ordering::SeqCst) {
            return Err("Radius relay WebSocket is closed".into());
        }
        let bytes = match &message {
            Message::Text(text) => text.len(),
            Message::Binary(bytes) => bytes.len(),
            _ => 0,
        };
        if self.pending.load(Ordering::SeqCst) + bytes > self.max_pending {
            return Err("Radius relay exceeded its pending byte limit".into());
        }
        self.pending.fetch_add(bytes, Ordering::SeqCst);
        self.tx.send(Out::Message(message, bytes)).map_err(|_| {
            self.pending.fetch_sub(bytes, Ordering::SeqCst);
            "Radius relay WebSocket is closed".to_string()
        })
    }

    /// Stop accepting sends (`writer.close()`); the socket stays open.
    pub fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
    }

    /// `socket.close(code, reason)`: no more sends; the close frame follows what is queued.
    pub fn close_socket(&self, code: u16, reason: &str) {
        self.closed.store(true, Ordering::SeqCst);
        let _ = self.tx.send(Out::Close(code, reason.to_string()));
    }

    fn control(&self, message: Message) {
        let _ = self.tx.send(Out::Message(message, 0));
    }
}

/// An open socket: its writer, its event reader, and a signal that fires once the writer finishes flushing.
pub struct WsConnection {
    pub writer: WsWriter,
    pub reader: WsReader,
    writer_done: OneshotReceiver<()>,
}

impl WsConnection {
    /// Wait (bounded) for the writer to put everything queued, a close frame included, on the wire.
    pub async fn finish(self) {
        let WsConnection {
            writer,
            reader,
            writer_done,
        } = self;
        drop(reader);
        drop(writer);
        let _ = writer_done.await;
    }
}

pub struct WsReader {
    events: Receiver<WsEvent>,
    done: bool,
}

impl WsReader {
    /// The next event; after the close event, it repeats.
    pub async fn next(&mut self) -> WsEvent {
        if self.done {
            return abnormal_close();
        }
        match self.events.recv().await {
            Some(event @ WsEvent::Closed { .. }) => {
                self.done = true;
                event
            }
            Some(event) => event,
            None => {
                self.done = true;
                abnormal_close()
            }
        }
    }
}

fn abnormal_close() -> WsEvent {
    WsEvent::Closed {
        code: CLOSE_CODE_ABNORMAL,
        reason: String::new(),
    }
}

/// Open `url` (`ws:` or `wss:`) offering `protocol`, with `authorization`; every failure is [`CONNECTION_FAILED`].
pub async fn connect(
    url: &str,
    protocol: &str,
    authorization: &str,
    max_pending: usize,
) -> Result<WsConnection, String> {
    let http_url = to_http_url(url)?;
    let parsed = Url::parse(&http_url).map_err(|_| CONNECTION_FAILED.to_string())?;
    let handshake = ClientHandshake::new(Some(protocol));
    let wire = build_upgrade_request(&http_url, authorization, &handshake)?;

    let (ready_tx, ready_rx) = oneshot_channel();
    let spawned = std::thread::Builder::new()
        .name("radius-ws-connect".into())
        .spawn(move || run_connect(parsed, wire, handshake, max_pending, ready_tx));
    if spawned.is_err() {
        return Err(CONNECTION_FAILED.into());
    }
    ready_rx
        .await
        .unwrap_or_else(|| Err(CONNECTION_FAILED.into()))
}

fn to_http_url(url: &str) -> Result<String, String> {
    let (scheme, rest) = url.split_once("://").ok_or_else(|| CONNECTION_FAILED.to_string())?;
    let mapped = match scheme.to_ascii_lowercase().as_str() {
        "ws" => "http",
        "wss" => "https",
        _ => return Err(CONNECTION_FAILED.into()),
    };
    Ok(format!("{mapped}://{rest}"))
}

fn build_upgrade_request(
    http_url: &str,
    authorization: &str,
    handshake: &ClientHandshake,
) -> Result<Vec<u8>, String> {
    let mut request = Request::get(http_url).map_err(|_| CONNECTION_FAILED.to_string())?;
    request.headers.insert("authorization", authorization);
    for (name, value) in handshake.request_headers() {
        request.headers.insert(name, &value);
    }
    Ok(codec::write_request(&request))
}

fn run_connect(
    url: Url,
    wire: Vec<u8>,
    handshake: ClientHandshake,
    max_pending: usize,
    ready_tx: OneshotSender<Result<WsConnection, String>>,
) {
    let Ok(tcp) = TcpStream::connect((url.host.as_str(), url.port)) else {
        let _ = ready_tx.send(Err(CONNECTION_FAILED.into()));
        return;
    };
    if url.is_tls() {
        connect_tls(tcp, &wire, &handshake, max_pending, ready_tx);
    } else {
        let result = connect_plain(tcp, &wire, &handshake, max_pending);
        let _ = ready_tx.send(result);
    }
}

fn perform_handshake<S: Read + Write>(
    stream: &mut S,
    wire: &[u8],
    handshake: &ClientHandshake,
) -> Result<Vec<u8>, String> {
    stream.write_all(wire).map_err(|_| CONNECTION_FAILED.to_string())?;
    stream.flush().map_err(|_| CONNECTION_FAILED.to_string())?;

    let mut head_bytes = Vec::new();
    let mut chunk = [0u8; 4096];
    let (head_block, leftover) = loop {
        if let Some((block, rest)) = codec::take_header_block(&head_bytes) {
            break (block.to_vec(), rest.to_vec());
        }
        if head_bytes.len() > MAX_HANDSHAKE_HEAD_BYTES {
            return Err(CONNECTION_FAILED.into());
        }
        let read = match stream.read(&mut chunk) {
            Ok(0) => return Err(CONNECTION_FAILED.into()),
            Ok(count) => count,
            Err(error) if error.kind() == ErrorKind::Interrupted => continue,
            Err(_) => return Err(CONNECTION_FAILED.into()),
        };
        head_bytes.extend_from_slice(&chunk[..read]);
    };

    let (_, status, headers) = codec::parse_head(&head_block).map_err(|_| CONNECTION_FAILED.to_string())?;
    let header = |name: &str| headers.get(name).map(str::to_string);
    if !handshake.accepted(status.0, &header) {
        return Err(CONNECTION_FAILED.into());
    }
    Ok(leftover)
}

fn connect_plain(
    mut stream: TcpStream,
    wire: &[u8],
    handshake: &ClientHandshake,
    max_pending: usize,
) -> Result<WsConnection, String> {
    let leftover = perform_handshake(&mut stream, wire, handshake)?;
    let write_stream = stream.try_clone().map_err(|_| CONNECTION_FAILED.to_string())?;
    let (writer, out_rx) = make_writer(max_pending);
    let (event_tx, event_rx) = unbounded_channel();
    let (done_tx, done_rx) = oneshot_channel();

    let writer_pending = writer.pending.clone();
    std::thread::Builder::new()
        .name("radius-ws-writer".into())
        .spawn(move || plain_write_loop(write_stream, out_rx, writer_pending, done_tx))
        .map_err(|_| CONNECTION_FAILED.to_string())?;

    let reader_writer = writer.clone();
    std::thread::Builder::new()
        .name("radius-ws-reader".into())
        .spawn(move || plain_read_loop(stream, leftover, reader_writer, event_tx))
        .map_err(|_| CONNECTION_FAILED.to_string())?;

    Ok(WsConnection {
        writer,
        reader: WsReader {
            events: event_rx,
            done: false,
        },
        writer_done: done_rx,
    })
}

fn open_tls_stream(
    tcp: TcpStream,
    wire: &[u8],
    handshake: &ClientHandshake,
) -> Result<(TlsStream<TcpStream>, Vec<u8>), String> {
    let mut context = TlsContext::new(TlsMode::Client, min_version())
        .map_err(|_| CONNECTION_FAILED.to_string())?;
    context
        .verify_server_certificates()
        .map_err(|_| CONNECTION_FAILED.to_string())?;

    let tcp_ctrl = tcp.try_clone().map_err(|_| CONNECTION_FAILED.to_string())?;
    let mut tls = TlsStream::client_connect(&context, tcp)
        .map_err(|_| CONNECTION_FAILED.to_string())?;
    let leftover = perform_handshake(&mut tls, wire, handshake)?;
    let _ = tcp_ctrl.set_read_timeout(Some(TLS_POLL_TIMEOUT));

    Ok((tls, leftover))
}

fn connect_tls(
    tcp: TcpStream,
    wire: &[u8],
    handshake: &ClientHandshake,
    max_pending: usize,
    ready_tx: OneshotSender<Result<WsConnection, String>>,
) {
    let (tls, leftover) = match open_tls_stream(tcp, wire, handshake) {
        Ok(opened) => opened,
        Err(error) => {
            let _ = ready_tx.send(Err(error));
            return;
        }
    };

    let (writer, out_rx) = make_writer(max_pending);
    let (event_tx, event_rx) = unbounded_channel();
    let (done_tx, done_rx) = oneshot_channel();
    let connection = WsConnection {
        writer: writer.clone(),
        reader: WsReader {
            events: event_rx,
            done: false,
        },
        writer_done: done_rx,
    };
    if ready_tx.send(Ok(connection)).is_err() {
        return;
    }
    tls_io_loop(tls, leftover, writer, out_rx, event_tx, done_tx);
}

fn make_writer(max_pending: usize) -> (WsWriter, mpsc::Receiver<Out>) {
    let (tx, rx) = mpsc::channel();
    let writer = WsWriter {
        tx,
        closed: Arc::new(AtomicBool::new(false)),
        pending: Arc::new(AtomicUsize::new(0)),
        max_pending,
    };
    (writer, rx)
}

fn write_outbound<S: Write>(stream: &mut S, out: Out, pending: &AtomicUsize) -> bool {
    match out {
        Out::Message(message, bytes) => {
            let frame = encode_message(&message, Some(jsrt::random::bytes::<4>()));
            let written = stream.write_all(&frame);
            pending.fetch_sub(bytes, Ordering::SeqCst);
            written.is_ok()
        }
        Out::Close(code, reason) => {
            let close = Message::Close(Some(code), reason);
            let frame = encode_message(&close, Some(jsrt::random::bytes::<4>()));
            let _ = stream.write_all(&frame);
            let _ = stream.flush();
            false
        }
    }
}

fn plain_write_loop(
    mut stream: TcpStream,
    rx: mpsc::Receiver<Out>,
    pending: Arc<AtomicUsize>,
    done_tx: OneshotSender<()>,
) {
    let _ = stream.set_write_timeout(Some(CLOSE_FLUSH_TIMEOUT));
    while let Ok(out) = rx.recv() {
        if !write_outbound(&mut stream, out, &pending) {
            break;
        }
    }
    let _ = stream.shutdown(Shutdown::Write);
    let _ = done_tx.send(());
}

fn handle_decoded_message(
    message: Message,
    writer: &WsWriter,
    events: &Sender<WsEvent>,
) -> bool {
    match message {
        Message::Text(text) => events.send(WsEvent::Text(text)).is_ok(),
        Message::Binary(bytes) => events.send(WsEvent::Binary(bytes)).is_ok(),
        Message::Ping(payload) => {
            writer.control(Message::Pong(payload));
            true
        }
        Message::Pong(_) => true,
        Message::Close(code, reason) => {
            if !writer.closed.load(Ordering::SeqCst) {
                writer.close_socket(code.unwrap_or(CLOSE_CODE_NORMAL), "");
            }
            let _ = events.send(WsEvent::Closed {
                code: code.unwrap_or(CLOSE_CODE_NO_STATUS),
                reason,
            });
            false
        }
    }
}

fn handle_decoded_messages(
    messages: Vec<Message>,
    writer: &WsWriter,
    events: &Sender<WsEvent>,
) -> bool {
    for message in messages {
        if !handle_decoded_message(message, writer, events) {
            return false;
        }
    }
    true
}

fn feed_chunk(
    decoder: &mut MessageDecoder,
    chunk: &[u8],
    writer: &WsWriter,
    events: &Sender<WsEvent>,
) -> bool {
    match decoder.push(chunk) {
        Ok(messages) => handle_decoded_messages(messages, writer, events),
        Err(_) => {
            writer.close_socket(CLOSE_CODE_PROTOCOL_ERROR, "");
            writer.close();
            let _ = events.send(WsEvent::Error(CONNECTION_FAILED.into()));
            false
        }
    }
}

fn plain_read_loop(
    mut stream: TcpStream,
    leftover: Vec<u8>,
    writer: WsWriter,
    events: Sender<WsEvent>,
) {
    let mut decoder = MessageDecoder::client(MAX_MESSAGE);
    if !leftover.is_empty() && !feed_chunk(&mut decoder, &leftover, &writer, &events) {
        return;
    }
    let mut buffer = vec![0u8; READ_BUFFER_BYTES];
    loop {
        match stream.read(&mut buffer) {
            Ok(0) => {
                writer.close();
                let _ = events.send(WsEvent::Error(CONNECTION_FAILED.into()));
                break;
            }
            Ok(count) => {
                if !feed_chunk(&mut decoder, &buffer[..count], &writer, &events) {
                    break;
                }
            }
            Err(error) if error.kind() == ErrorKind::Interrupted => {}
            Err(_) => {
                writer.close();
                let _ = events.send(WsEvent::Error(CONNECTION_FAILED.into()));
                break;
            }
        }
    }
}

fn drain_tls_writes(
    tls: &mut TlsStream<TcpStream>,
    rx: &mpsc::Receiver<Out>,
    pending: &AtomicUsize,
) -> bool {
    loop {
        match rx.try_recv() {
            Ok(out) => {
                if !write_outbound(tls, out, pending) {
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
    writer: WsWriter,
    out_rx: mpsc::Receiver<Out>,
    events: Sender<WsEvent>,
    done_tx: OneshotSender<()>,
) {
    let mut decoder = MessageDecoder::client(MAX_MESSAGE);
    let mut open = leftover.is_empty() || feed_chunk(&mut decoder, &leftover, &writer, &events);
    let mut buffer = vec![0u8; READ_BUFFER_BYTES];
    while open {
        if !drain_tls_writes(&mut tls, &out_rx, &writer.pending) {
            break;
        }
        match tls.read(&mut buffer) {
            Ok(0) => {
                writer.close();
                let _ = events.send(WsEvent::Error(CONNECTION_FAILED.into()));
                open = false;
            }
            Ok(count) => {
                open = feed_chunk(&mut decoder, &buffer[..count], &writer, &events);
            }
            Err(error)
                if matches!(
                    error.kind(),
                    ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted
                ) => {}
            Err(_) => {
                writer.close();
                let _ = events.send(WsEvent::Error(CONNECTION_FAILED.into()));
                open = false;
            }
        }
    }
    let _ = drain_tls_writes(&mut tls, &out_rx, &writer.pending);
    let _ = tls.shutdown();
    let _ = done_tx.send(());
}
