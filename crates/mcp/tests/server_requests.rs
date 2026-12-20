//! Server-to-client requests over an in-memory transport (client.ts `handleRequest`).

use crate::common::{json_obj, parse_json};
use mcp::{CancelToken, Client, ClientOptions, Error, Incoming, Sink, Transport};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use ultron_json::{JsonMap, JsonValue};

/// Answers `initialize` and passes everything else the client sends to `received`.
struct Fake {
    sink: Mutex<Option<Sink>>,
    sent: Mutex<Sender<JsonValue>>,
    received: Mutex<Receiver<JsonValue>>,
}

impl Fake {
    fn new() -> Self {
        let (sent, received) = channel();
        Fake {
            sink: Mutex::default(),
            sent: Mutex::new(sent),
            received: Mutex::new(received),
        }
    }
}

fn init_reply_message(id: JsonValue) -> JsonValue {
    let info = json_obj([
        ("name", JsonValue::from("s")),
        ("version", JsonValue::from("1")),
    ]);
    let result = json_obj([
        ("protocolVersion", JsonValue::from("2025-11-25")),
        ("capabilities", JsonValue::Object(JsonMap::new())),
        ("serverInfo", info),
    ]);
    json_obj([
        ("jsonrpc", JsonValue::from("2.0")),
        ("id", id),
        ("result", result),
    ])
}

impl Transport for Fake {
    fn start(&self, sink: Sink) -> Result<(), Error> {
        *self.sink.lock().unwrap() = Some(sink);
        Ok(())
    }

    fn send(&self, message: &JsonValue) -> Result<(), Error> {
        if message.get("method").and_then(JsonValue::as_str) == Some("initialize") {
            let sink = self.sink.lock().unwrap().clone().unwrap();
            let reply = init_reply_message(message.get("id").cloned().unwrap_or(JsonValue::Null));
            std::thread::spawn(move || sink(Incoming::Message(reply)));
        } else {
            let _ = self.sent.lock().unwrap().send(message.clone());
        }
        Ok(())
    }

    fn close(&self) {}
}

fn ask(fake: &Fake, request: JsonValue, expected_id: &JsonValue) -> JsonValue {
    let sink = fake.sink.lock().unwrap().clone().unwrap();
    sink(Incoming::Message(request));
    let deadline = Instant::now() + Duration::from_secs(120);
    let received = fake.received.lock().unwrap();
    loop {
        let wait = deadline.saturating_duration_since(Instant::now());
        let message = received
            .recv_timeout(wait)
            .unwrap_or_else(|_| panic!("no reply to {expected_id}"));
        if message.get("id") == Some(expected_id) {
            return message;
        }
    }
}

#[test]
fn answers_server_requests() {
    let fake = Arc::new(Fake::new());
    let client = Client::new(ClientOptions {
        name: "c".into(),
        version: "1".into(),
        ..ClientOptions::default()
    });
    client.connect(fake.clone()).unwrap();

    client.set_request_handler(
        "x/null",
        Arc::new(|_, _: &CancelToken| Ok(JsonValue::Null)),
    );
    client.set_request_handler(
        "x/echo",
        Arc::new(|params: Option<&JsonValue>, _: &CancelToken| {
            Ok(json_obj([(
                "got",
                params.cloned().unwrap_or(JsonValue::Null),
            )]))
        }),
    );
    client.set_request_handler(
        "x/mcp",
        Arc::new(|_, _: &CancelToken| {
            Err(Error::Mcp {
                code: 7,
                message: "nope".into(),
                data: Some(JsonValue::Array(vec![JsonValue::from(1)])),
            })
        }),
    );
    client.set_request_handler(
        "x/other",
        Arc::new(|_, _: &CancelToken| Err(Error::Other("boom".into()))),
    );

    let cases = [
        ("x/null", JsonValue::from(1), r#"{"jsonrpc":"2.0","id":1,"result":{}}"#),
        (
            "x/echo",
            JsonValue::from("e"),
            r#"{"jsonrpc":"2.0","id":"e","result":{"got":null}}"#,
        ),
        (
            "x/mcp",
            JsonValue::from(2),
            r#"{"jsonrpc":"2.0","id":2,"error":{"code":7,"message":"nope","data":[1]}}"#,
        ),
        (
            "x/other",
            JsonValue::from(3),
            r#"{"jsonrpc":"2.0","id":3,"error":{"code":-32603,"message":"boom"}}"#,
        ),
        (
            "roots/list",
            JsonValue::from(4),
            r#"{"jsonrpc":"2.0","id":4,"error":{"code":-32601,"message":"Method not found: roots/list"}}"#,
        ),
    ];

    for (method, id, expected) in cases {
        let req = json_obj([
            ("jsonrpc", JsonValue::from("2.0")),
            ("id", id.clone()),
            ("method", JsonValue::from(method)),
        ]);
        let reply = ask(&fake, req, &id);
        assert_eq!(reply.to_string(), parse_json(expected).to_string());
    }
    client.close();
}
