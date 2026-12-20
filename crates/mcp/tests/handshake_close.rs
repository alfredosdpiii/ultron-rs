//! A server that exits as the handshake ends: the client stays closed instead of reading as
//! connected.

use crate::common::json_obj;
use mcp::{Client, ClientOptions, ConnState, Error, Incoming, Sink, Transport};
use std::sync::{Arc, Mutex};
use ultron_json::{JsonMap, JsonValue};

/// Answers `initialize`, then reports the connection closed while the `initialized` notification
/// is sent, before the client's handshake returns (a stdio server exiting right after it: its
/// reader reports `Closed`).
#[derive(Default)]
struct ExitsAfterInitialized {
    sink: Mutex<Option<Sink>>,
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

impl Transport for ExitsAfterInitialized {
    fn start(&self, sink: Sink) -> Result<(), Error> {
        *self.sink.lock().unwrap() = Some(sink);
        Ok(())
    }

    fn send(&self, message: &JsonValue) -> Result<(), Error> {
        let sink = self.sink.lock().unwrap().clone().unwrap();
        let method = message.get("method").and_then(JsonValue::as_str);
        if method == Some("initialize") {
            let reply = init_reply_message(message.get("id").cloned().unwrap_or(JsonValue::Null));
            std::thread::spawn(move || sink(Incoming::Message(reply)));
        } else if method == Some("notifications/initialized") {
            sink(Incoming::Closed);
        }
        Ok(())
    }

    fn close(&self) {}
}

#[test]
fn closed_during_handshake_stays_closed() {
    let client = Client::new(ClientOptions {
        name: "c".into(),
        version: "1".into(),
        ..ClientOptions::default()
    });
    let result = client.connect(Arc::new(ExitsAfterInitialized::default()));
    assert!(result.is_err(), "{result:?}");
    assert_eq!(client.connection_state(), ConnState::Closed);
}
