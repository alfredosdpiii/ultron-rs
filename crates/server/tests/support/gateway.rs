//! A fake Radius gateway on 127.0.0.1 for the relay tests: it accepts one WebSocket upgrade at a time (or refuses it
//! with 403), records the request's path, offered subprotocol and authorization, and every message the relay sends
//! on it (and the close frame the relay sends before the gateway closed), and lets a test send text, binary and close
//! frames or drop the connection. Waits are on channels with a 120 s hang guard; nothing sleeps.

#![allow(dead_code, reason = "shared test helper used across integration test binaries")]

use std::io::{Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use ultron_json::{JsonMap, JsonValue};
use websocket::{Message, MessageDecoder, accept_key, encode_message};

pub const HANG_GUARD: Duration = Duration::from_secs(120);
pub const PONG: &str = r#"{"version":1,"type":"pong"}"#;
pub const PING: &str = r#"{"version":1,"type":"ping"}"#;
const MAX_DECODER_MESSAGE: usize = 64 * 1024 * 1024;
const READ_BUFFER_BYTES: usize = 64 * 1024;
const CLOSE_CODE_NO_STATUS: u16 = 1005;

#[derive(Default)]
pub struct SocketRecord {
    pub path: String,
    pub protocol: String,
    pub authorization: String,
    pub sent: Vec<JsonValue>,
    pub closed: Option<JsonValue>,
}

pub struct Gateway {
    pub port: u16,
    streams: Receiver<TcpStream>,
}

pub struct GatewaySocket {
    stream: TcpStream,
    pub record: Arc<Mutex<SocketRecord>>,
    gateway_closed: Arc<AtomicBool>,
    pongs: Receiver<()>,
    /// Pongs to drop from the record (the replay's own synchronization pings).
    hidden: Arc<Mutex<usize>>,
    /// One message per entry recorded in `sent`.
    recorded: Receiver<()>,
    done: Receiver<()>,
}

fn json_object(entries: &[(&str, JsonValue)]) -> JsonValue {
    let mut map = JsonMap::with_capacity(entries.len());
    for (key, value) in entries {
        map.insert((*key).to_string(), value.clone());
    }
    JsonValue::Object(map)
}

impl Gateway {
    pub fn start() -> Gateway {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let port = listener.local_addr().unwrap().port();
        let (tx, streams) = channel();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { break };
                if tx.send(stream).is_err() {
                    break;
                }
            }
        });
        Gateway { port, streams }
    }

    pub fn origin(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    /// The next upgrade request: answered with 101 (selecting the offered subprotocol) or 403 when `refuse`.
    pub fn accept(&self, refuse: bool) -> GatewaySocket {
        let mut stream = self
            .streams
            .recv_timeout(HANG_GUARD)
            .expect("the relay opened a connection");
        let head = read_http_head(&mut stream);
        let path = request_path(&head);
        let protocol = header_value(&head, "sec-websocket-protocol");
        let authorization = header_value(&head, "authorization");
        let record = Arc::new(Mutex::new(SocketRecord {
            path,
            protocol: protocol.clone(),
            authorization,
            ..Default::default()
        }));
        let gateway_closed = Arc::new(AtomicBool::new(false));
        let hidden = Arc::new(Mutex::new(0));
        let (pong_tx, pongs) = channel();
        let (recorded_tx, recorded) = channel();
        let (done_tx, done) = channel();
        if refuse {
            let forbidden = concat!(
                "HTTP/1.1 403 Forbidden\r\n",
                "content-length: 0\r\n",
                "connection: close\r\n\r\n",
            );
            let _ = stream.write_all(forbidden.as_bytes());
            let _ = stream.shutdown(Shutdown::Both);
            gateway_closed.store(true, Ordering::SeqCst);
            let _ = done_tx.send(());
        } else {
            let accept = accept_key(&header_value(&head, "sec-websocket-key"));
            let response = upgrade_response(&accept, &protocol);
            stream.write_all(response.as_bytes()).expect("upgrade response");
            let reader = stream.try_clone().unwrap();
            spawn_reader(ReaderContext {
                stream: reader,
                record: record.clone(),
                gateway_closed: gateway_closed.clone(),
                hidden: hidden.clone(),
                pongs: pong_tx,
                recorded: recorded_tx,
                done: done_tx,
            });
        }
        GatewaySocket {
            stream,
            record,
            gateway_closed,
            pongs,
            hidden,
            recorded,
            done,
        }
    }
}

fn upgrade_response(accept: &str, protocol: &str) -> String {
    format!(
        concat!(
            "HTTP/1.1 101 Switching Protocols\r\n",
            "upgrade: websocket\r\n",
            "connection: Upgrade\r\n",
            "sec-websocket-accept: {}\r\n",
            "sec-websocket-protocol: {}\r\n\r\n",
        ),
        accept, protocol,
    )
}

fn read_http_head(stream: &mut TcpStream) -> String {
    let mut head = Vec::new();
    let mut byte = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        stream.read_exact(&mut byte).expect("request head");
        head.push(byte[0]);
    }
    String::from_utf8_lossy(&head).into_owned()
}

fn request_path(head: &str) -> String {
    head.split("\r\n")
        .next()
        .unwrap_or_default()
        .split(' ')
        .nth(1)
        .unwrap_or_default()
        .to_string()
}

fn header_value(head: &str, name: &str) -> String {
    head.split("\r\n")
        .filter_map(|line| line.split_once(':'))
        .find(|(key, _)| key.trim().eq_ignore_ascii_case(name))
        .map_or_default(|(_, value)| value.trim().to_string())
}

struct ReaderContext {
    stream: TcpStream,
    record: Arc<Mutex<SocketRecord>>,
    gateway_closed: Arc<AtomicBool>,
    hidden: Arc<Mutex<usize>>,
    pongs: Sender<()>,
    recorded: Sender<()>,
    done: Sender<()>,
}

fn handle_client_message(context: &mut ReaderContext, message: Message) -> bool {
    let mut record = context.record.lock().unwrap();
    match message {
        Message::Text(text) => {
            let is_pong = text == PONG;
            let mut hidden = context.hidden.lock().unwrap();
            if is_pong && *hidden > 0 {
                *hidden -= 1;
            } else {
                record.sent.push(json_object(&[("text", JsonValue::from(text))]));
                let _ = context.recorded.send(());
            }
            if is_pong {
                let _ = context.pongs.send(());
            }
            true
        }
        Message::Binary(bytes) => {
            record.sent.push(json_object(&[("binary", JsonValue::from(hex(&bytes)))]));
            let _ = context.recorded.send(());
            true
        }
        Message::Close(code, reason) => {
            if !context.gateway_closed.swap(true, Ordering::SeqCst) {
                let close_code = u64::from(code.unwrap_or(CLOSE_CODE_NO_STATUS));
                record.closed = Some(json_object(&[
                    ("code", JsonValue::from(close_code)),
                    ("reason", JsonValue::from(reason)),
                ]));
                // Answer the close, as a gateway does.
                let _ = context
                    .stream
                    .write_all(&encode_message(&Message::Close(code, String::new()), None));
            }
            drop(record);
            let _ = context.stream.shutdown(Shutdown::Both);
            false
        }
        Message::Ping(_) | Message::Pong(_) => true,
    }
}

fn spawn_reader(mut context: ReaderContext) {
    std::thread::spawn(move || {
        let mut decoder = MessageDecoder::server(MAX_DECODER_MESSAGE);
        let mut buffer = vec![0u8; READ_BUFFER_BYTES];
        'read: loop {
            let count = match context.stream.read(&mut buffer) {
                Ok(0) | Err(_) => break,
                Ok(count) => count,
            };
            let Ok(messages) = decoder.push(&buffer[..count]) else {
                break;
            };
            for message in messages {
                if !handle_client_message(&mut context, message) {
                    break 'read;
                }
            }
        }
        let _ = context.done.send(());
    });
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

pub fn unhex(text: &str) -> Vec<u8> {
    (0..text.len())
        .step_by(2)
        .map(|index| u8::from_str_radix(&text[index..index + 2], 16).unwrap())
        .collect()
}

impl GatewaySocket {
    pub fn send(&mut self, message: Message) {
        // A write to a socket the relay already closed fails; the relay is gone, which the record shows.
        let _ = self.stream.write_all(&encode_message(&message, None));
    }

    pub fn close(&mut self, code: u16, reason: &str) {
        self.gateway_closed.store(true, Ordering::SeqCst);
        self.send(Message::Close(Some(code), reason.to_string()));
    }

    pub fn drop_connection(&mut self) {
        self.gateway_closed.store(true, Ordering::SeqCst);
        let _ = self.stream.shutdown(Shutdown::Both);
    }

    /// Ping (the relay's control ping) and wait for the pong, which proves everything sent before was handled.
    pub fn sync(&mut self, recorded: bool) {
        if !recorded {
            *self.hidden.lock().unwrap() += 1;
        }
        self.send(Message::Text(PING.into()));
        self.pongs
            .recv_timeout(HANG_GUARD)
            .expect("the relay answered the ping");
    }

    /// Wait until the relay's side of the connection ended (its close frame, or the connection dropped).
    pub fn wait_done(&self) {
        self.done
            .recv_timeout(HANG_GUARD)
            .expect("the relay closed the connection");
    }

    /// The snapshot once at least `count` messages from the relay are recorded: a call can end (its answer arrive)
    /// before this reader has recorded the request.
    pub fn wait_sent(&self, count: usize) -> JsonValue {
        while self.record.lock().unwrap().sent.len() < count {
            self.recorded
                .recv_timeout(HANG_GUARD)
                .unwrap_or_else(|_| panic!("the relay never sent {count} recorded messages"));
        }
        self.snapshot()
    }

    pub fn is_gateway_closed(&self) -> bool {
        self.gateway_closed.load(Ordering::SeqCst)
    }

    pub fn snapshot(&self) -> JsonValue {
        let record = self.record.lock().unwrap();
        json_object(&[
            ("path", JsonValue::from(record.path.clone())),
            ("protocol", JsonValue::from(record.protocol.clone())),
            ("authorization", JsonValue::from(record.authorization.clone())),
            ("sent", JsonValue::Array(record.sent.clone())),
            ("closed", record.closed.clone().unwrap_or(JsonValue::Null)),
        ])
    }
}
