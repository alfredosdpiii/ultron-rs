//! The Radius relay host against `fixtures/radius-relay.json`, recorded from the TypeScript `RadiusRelayHost` by
//! `fixtures/generate-radius-relay.mjs`: the same gateway scripts run against a fake gateway on 127.0.0.1, and the
//! sockets (path, subprotocol, authorization, every message the relay sent, its close), statuses, `Radius: …` lines,
//! retry delays, accepted connections and handler events must match. Plus the TypeScript unit tests of the relay
//! envelope and credential resolution, with their literal expectations.
//!
//! Differences the replay bridges: the gateway is this fake (plain `ws:` on loopback; the recorded `wss:` scheme is
//! checked by `relay_web_socket_url`'s own test); before a server-side send or close the replay pings the relay and
//! drops that pong from the record (the TypeScript fake socket handles messages synchronously, the real one does not).

use crate::support;

use config::radius::normalize_radius_gateway_url;
use server::radius_relay::{
    AuthInput,
    HostControl,
    RadiusRelayAuthResolver,
    RadiusRelayHost,
    RelayAccept,
    RelayAuth,
    RelayAuthResolver,
    RelayConnection,
    RelayConnectionHandler,
    RelayHostOptions,
    RelayHostStatus,
    RetryDelays,
    Sleep,
    encode_relay_data_frame,
    parse_host_control_message,
    parse_relay_data_frame,
    relay_status_line,
    relay_web_socket_url,
};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Condvar, LazyLock, Mutex};
use support::gateway::{Gateway, GatewaySocket, HANG_GUARD, hex, unhex};
use ultron_json::{JsonMap, JsonValue, parse as parse_json};
use websocket::Message;

static FIXTURE: LazyLock<JsonValue> =
    LazyLock::new(|| parse_json(include_str!("../fixtures/radius-relay.json")).expect("fixture parses"));

const SERVER_ID: &str = "00000000-0000-4000-8000-000000000001";
const CONNECTION_ID: &str = "00000000-0000-4000-8000-000000000002";

fn json_object(entries: &[(&str, JsonValue)]) -> JsonValue {
    let mut map = JsonMap::with_capacity(entries.len());
    for (key, value) in entries {
        map.insert((*key).to_string(), value.clone());
    }
    JsonValue::Object(map)
}

fn field<'a>(value: &'a JsonValue, key: &str) -> &'a JsonValue {
    value
        .get(key)
        .unwrap_or_else(|| panic!("missing JSON field `{key}`"))
}

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new() -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let suffix = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "ultron-server-test-{}-{suffix}",
            std::process::id()
        ));
        std::fs::create_dir_all(&path).expect("create temp dir");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// The scripted credentials; once they run out the lookup blocks until the test ends (as the TypeScript stub's
/// promise stays pending).
struct ScriptedAuth {
    results: Mutex<Vec<JsonValue>>,
    gateway: String,
    exhausted: Mutex<Receiver<()>>,
}

impl RelayAuthResolver for ScriptedAuth {
    fn resolve(&self, _required: bool) -> Result<Option<RelayAuth>, String> {
        let next = {
            let mut results = self.results.lock().unwrap();
            (!results.is_empty()).then(|| results.remove(0))
        };
        let Some(next) = next else {
            let _ = self.exhausted.lock().unwrap().recv();
            return Err("aborted".into());
        };
        if let Some(error) = next.get("error").and_then(JsonValue::as_str) {
            return Err(error.into());
        }
        if next.get("none").is_some() {
            return Ok(None);
        }
        let gateway = match next.get("gateway").and_then(JsonValue::as_str) {
            Some(url) if url.starts_with("http://") || url.starts_with("https://") => {
                let rest = url.split_once("://").unwrap().1;
                let path = rest.find('/').map_or("", |index| &rest[index..]);
                format!("{}{path}", self.gateway)
            }
            Some(other) => other.to_string(),
            None => self.gateway.clone(),
        };
        Ok(Some(RelayAuth {
            gateway,
            token: field(&next, "token").as_str().unwrap().to_string(),
        }))
    }
}

#[derive(Default)]
struct Server {
    connections: Mutex<Vec<RelayConnection>>,
    accepted: Mutex<Vec<usize>>,
    events: Mutex<Vec<JsonValue>>,
    changed: Condvar,
}

struct Handler {
    index: usize,
    server: Arc<Server>,
}

impl Handler {
    fn push(&self, event: JsonValue) {
        self.server.events.lock().unwrap().push(event);
        self.server.changed.notify_all();
    }
}

impl RelayConnectionHandler for Handler {
    fn on_data(&mut self, chunk: &[u8]) {
        self.push(json_object(&[
            ("connection", JsonValue::from(self.index)),
            ("data", JsonValue::from(hex(chunk))),
        ]));
    }

    fn on_close(&mut self) {
        self.push(json_object(&[
            ("connection", JsonValue::from(self.index)),
            ("close", JsonValue::from(true)),
        ]));
    }

    fn on_error(&mut self, error: &str) {
        self.push(json_object(&[
            ("connection", JsonValue::from(self.index)),
            ("error", JsonValue::from(error)),
        ]));
    }
}

fn accept(server: Arc<Server>, refuse: bool) -> RelayAccept {
    Arc::new(move |connection: RelayConnection| -> Box<dyn RelayConnectionHandler> {
        let index = {
            let mut connections = server.connections.lock().unwrap();
            connections.push(connection.clone());
            connections.len() - 1
        };
        server.accepted.lock().unwrap().push(index);
        server.changed.notify_all();
        if refuse {
            let _ = connection.close(None);
        }
        Box::new(Handler {
            index,
            server: server.clone(),
        })
    })
}

fn connection(server: &Server, index: usize) -> RelayConnection {
    let guard = server.connections.lock().unwrap();
    let (guard, _) = server
        .changed
        .wait_timeout_while(guard, HANG_GUARD, |connections| connections.len() <= index)
        .unwrap();
    guard[index].clone()
}

fn status_value(status: &RelayHostStatus) -> JsonValue {
    match status {
        RelayHostStatus::Retrying(error) => json_object(&[
            ("status", JsonValue::from("retrying")),
            ("error", JsonValue::from(error.as_str())),
        ]),
        other => json_object(&[("status", JsonValue::from(other.name()))]),
    }
}

struct Outcome {
    sockets: Vec<JsonValue>,
    statuses: Vec<JsonValue>,
    lines: Vec<String>,
    delays: Vec<u64>,
    accepted: Vec<usize>,
    events: Vec<JsonValue>,
}

fn run_server_send(send: &JsonValue, current: &mut GatewaySocket, server: &Server) {
    current.sync(false);
    let index = send.get_index(0).and_then(JsonValue::as_u64).unwrap() as usize;
    let payload = send.get_index(1).and_then(JsonValue::as_str).unwrap();
    if let Err(error) = connection(server, index).send(&unhex(payload)) {
        server
            .events
            .lock()
            .unwrap()
            .push(json_object(&[("sendError", JsonValue::from(error))]));
    }
}

fn run_server_close(close: &JsonValue, current: &mut GatewaySocket, server: &Server) {
    current.sync(false);
    let index = close.get_index(0).and_then(JsonValue::as_u64).unwrap() as usize;
    let last = close.get_index(1).and_then(JsonValue::as_str).map(unhex);
    connection(server, index).close(last.as_deref()).unwrap();
}

fn run_step(step: &JsonValue, gateway: &Gateway, server: &Server, sockets: &mut Vec<GatewaySocket>) {
    if let Some(connect) = step.get("connect") {
        sockets.push(gateway.accept(connect.get("fail").is_some()));
        return;
    }

    let current = sockets.last_mut().expect("a connected socket");

    if let Some(text) = step.get("text").and_then(JsonValue::as_str) {
        current.send(Message::Text(text.into()));
    } else if let Some(binary) = step.get("binary").and_then(JsonValue::as_str) {
        current.send(Message::Binary(unhex(binary)));
    } else if let Some(close) = step.get("close") {
        let code = close.get_index(0).and_then(JsonValue::as_u64).unwrap() as u16;
        let reason = close.get_index(1).and_then(JsonValue::as_str).unwrap();
        current.close(code, reason);
    } else if step.get("drop").is_some() {
        current.drop_connection();
    } else if let Some(send) = step.get("serverSend") {
        run_server_send(send, current, server);
    } else if let Some(close) = step.get("serverClose") {
        run_server_close(close, current, server);
    } else if step.get("sync").is_some() {
        current.sync(true);
    }
}

fn run_host(scenario: &JsonValue) -> Outcome {
    let gateway = Gateway::start();
    let (release, exhausted): (Sender<()>, Receiver<()>) = channel();
    let auth = Arc::new(ScriptedAuth {
        results: Mutex::new(field(scenario, "auth").as_array().unwrap().clone()),
        gateway: gateway.origin(),
        exhausted: Mutex::new(exhausted),
    });

    let server = Arc::new(Server::default());
    let statuses = Arc::new(Mutex::new(Vec::new()));
    let delays = Arc::new(Mutex::new(Vec::new()));

    let recorded_delays = delays.clone();
    let sleep: Sleep = Arc::new(move |ms| {
        recorded_delays.lock().unwrap().push(ms);
        Box::pin(async {})
    });

    let recorded_statuses = statuses.clone();
    let refuse = field(scenario, "refuse").as_bool() == Some(true);
    let host = RadiusRelayHost::start(RelayHostOptions {
        server_id: SERVER_ID.into(),
        accept: accept(server.clone(), refuse),
        auth,
        on_status: Some(Arc::new(move |status: &RelayHostStatus| {
            recorded_statuses.lock().unwrap().push(status.clone());
        })),
        delays: RetryDelays::default(),
        sleep: Some(sleep),
    });

    let mut sockets: Vec<GatewaySocket> = Vec::new();
    for step in field(scenario, "steps").as_array().unwrap() {
        run_step(step, &gateway, &server, &mut sockets);
    }

    host.close();
    for socket in &sockets {
        socket.wait_done();
    }
    drop(release);

    let statuses = statuses.lock().unwrap().clone();
    let mut previous = String::new();
    let lines = statuses
        .iter()
        .filter_map(|status| relay_status_line(&mut previous, status))
        .collect();

    Outcome {
        sockets: sockets.iter().map(GatewaySocket::snapshot).collect(),
        statuses: statuses.iter().map(status_value).collect(),
        lines,
        delays: delays.lock().unwrap().clone(),
        accepted: server.accepted.lock().unwrap().clone(),
        events: server.events.lock().unwrap().clone(),
    }
}

fn host_differences(scenario: &JsonValue) -> Vec<String> {
    let name = field(scenario, "name").as_str().unwrap();
    let rust = run_host(scenario);
    let mut diffs = Vec::new();

    let mut check = |what: &str, expected: &JsonValue, actual: &JsonValue| {
        if expected != actual {
            diffs.push(format!("{name}: {what}\n  expected {expected}\n  actual   {actual}"));
        }
    };

    let expected_sockets: Vec<JsonValue> = field(scenario, "sockets")
        .as_array()
        .unwrap()
        .iter()
        .map(|socket| {
            json_object(&[
                ("path", field(socket, "path").clone()),
                ("protocol", field(socket, "protocol").clone()),
                ("authorization", field(socket, "authorization").clone()),
                ("sent", field(socket, "sent").clone()),
                ("closed", field(socket, "closed").clone()),
            ])
        })
        .collect();

    let lines_json: Vec<JsonValue> = rust.lines.into_iter().map(JsonValue::from).collect();
    let delays_json: Vec<JsonValue> = rust.delays.into_iter().map(JsonValue::from).collect();
    let accepted_json: Vec<JsonValue> = rust.accepted.into_iter().map(JsonValue::from).collect();

    check("sockets", &JsonValue::Array(expected_sockets), &JsonValue::Array(rust.sockets));
    check("statuses", field(scenario, "statuses"), &JsonValue::Array(rust.statuses));
    check("status lines", field(scenario, "statusLines"), &JsonValue::Array(lines_json));
    check("delays", field(scenario, "delays"), &JsonValue::Array(delays_json));
    check("accepted", field(scenario, "accepted"), &JsonValue::Array(accepted_json));
    check("events", field(scenario, "events"), &JsonValue::Array(rust.events));
    diffs
}

#[test]
fn replays_recorded_typescript_scenarios() {
    let mut failures = Vec::new();
    let scenarios: Vec<&JsonValue> = field(&FIXTURE, "scenarios")
        .as_array()
        .unwrap()
        .iter()
        .filter(|scenario| scenario.get("kind").and_then(JsonValue::as_str) == Some("host"))
        .collect();
    assert_eq!(scenarios.len(), 25);
    for scenario in scenarios {
        failures.extend(host_differences(scenario));
    }
    assert!(
        failures.is_empty(),
        "{} differences:\n{}",
        failures.len(),
        failures.join("\n")
    );
}

/// "matches the Radius multiplexing envelope".
#[test]
fn data_frame_round_trips() {
    let payload = [0u8, 1, 2, 255];
    let frame = encode_relay_data_frame(CONNECTION_ID, &payload).unwrap();
    assert_eq!(hex(&frame), "010100000000000040008000000000000002000102ff");
    assert_eq!(
        parse_relay_data_frame(&frame),
        Some((CONNECTION_ID.to_string(), payload.to_vec()))
    );
    assert_eq!(
        encode_relay_data_frame("not-a-uuid", &payload).unwrap_err(),
        "Invalid Radius relay connection ID"
    );
    assert_eq!(parse_relay_data_frame(&frame[..17]), None);
    let mut wrong_type = frame.clone();
    wrong_type[1] = 2;
    assert_eq!(parse_relay_data_frame(&wrong_type), None);
    let mut not_v4 = frame;
    not_v4[8] = 0x10;
    assert_eq!(parse_relay_data_frame(&not_v4), None);
}

#[test]
fn control_messages_parse() {
    assert_eq!(
        parse_host_control_message(r#"{"version":1,"type":"ping"}"#),
        Ok(HostControl::Ping)
    );
    assert_eq!(
        parse_host_control_message(&format!(
            r#"{{"version":1,"type":"connection_close","connection_id":"{CONNECTION_ID}","code":4999}}"#
        )),
        Ok(HostControl::ConnectionClose(CONNECTION_ID.into(), Some(4999)))
    );
    assert_eq!(
        parse_host_control_message(r#"{"version":1.0,"type":"pong","extra":true}"#),
        Ok(HostControl::Pong)
    );
    assert_eq!(
        parse_host_control_message(r#"{"type":"ping"}"#).unwrap_err(),
        "Unsupported Radius relay control version"
    );
    assert_eq!(
        parse_host_control_message("null").unwrap_err(),
        "Invalid Radius relay control message"
    );
}

/// `relayWebSocketUrl`: https maps to wss, http to ws, the server path replaces any gateway path.
#[test]
fn web_socket_url_matches_typescript() {
    assert_eq!(
        relay_web_socket_url("https://radius.example.test/base/", SERVER_ID).unwrap(),
        format!("wss://radius.example.test/v1/session-relays/{SERVER_ID}/connect")
    );
    assert_eq!(
        relay_web_socket_url("http://127.0.0.1:9", SERVER_ID).unwrap(),
        format!("ws://127.0.0.1:9/v1/session-relays/{SERVER_ID}/connect")
    );
    assert_eq!(
        relay_web_socket_url("ftp://radius.example.test", SERVER_ID).unwrap_err(),
        "Unsupported Radius gateway protocol: ftp:"
    );
    assert_eq!(
        normalize_radius_gateway_url("radius.example.test/"),
        "https://radius.example.test"
    );
    assert_eq!(normalize_radius_gateway_url("HTTP://x.test//"), "HTTP://x.test");
}

fn resolver(input: Option<AuthInput>, offline: bool, stored: Option<&str>) -> RadiusRelayAuthResolver {
    let stored = stored.map(str::to_string);
    RadiusRelayAuthResolver::new(
        input,
        "radius.example.test",
        offline,
        Arc::new(move || Ok(stored.clone())),
    )
}

/// `radius-auth.ts`: offline mode, an explicit token (trimmed, never empty) before the stored credential, and the
/// required-credential message.
#[test]
fn auth_resolution_matches_typescript() {
    let auth = |token: &str| RelayAuth {
        gateway: "https://radius.example.test".into(),
        token: token.into(),
    };
    assert_eq!(resolver(None, true, Some("s")).resolve(false), Ok(None));
    assert_eq!(
        resolver(None, true, Some("s")).resolve(true).unwrap_err(),
        "Radius relay connections are unavailable in offline mode"
    );
    assert_eq!(
        resolver(Some(AuthInput::Token("  t \n".into())), false, Some("s")).resolve(true),
        Ok(Some(auth("t")))
    );
    assert_eq!(
        resolver(Some(AuthInput::Token(" ".into())), false, Some("s"))
            .resolve(false)
            .unwrap_err(),
        "Radius authentication token must not be empty"
    );
    assert_eq!(resolver(None, false, Some("s")).resolve(false), Ok(Some(auth("s"))));
    assert_eq!(resolver(None, false, Some("")).resolve(false), Ok(None));
    assert_eq!(
        resolver(None, false, None).resolve(true).unwrap_err(),
        "Radius authentication is required; start Pi and run /login radius, then retry"
    );
    let dir = TempDir::new();
    let file = dir.path().join("token");
    std::fs::write(&file, "from-file\n").unwrap();
    assert_eq!(
        resolver(Some(AuthInput::File(file)), false, None).resolve(true),
        Ok(Some(auth("from-file")))
    );
    let missing = dir.path().join("missing");
    assert_eq!(
        resolver(Some(AuthInput::File(missing.clone())), false, None)
            .resolve(true)
            .unwrap_err(),
        format!("ENOENT: no such file or directory, open '{}'", missing.display())
    );
}

/// The server command's `Radius: …` lines: `connecting` is never printed, a repeated description once.
#[test]
fn status_lines_print_once_per_change() {
    let mut previous = String::new();
    let lines: Vec<Option<String>> = [
        RelayHostStatus::Connecting,
        RelayHostStatus::NotAuthenticated,
        RelayHostStatus::NotAuthenticated,
        RelayHostStatus::Connected,
        RelayHostStatus::Retrying("x".into()),
        RelayHostStatus::Retrying("x".into()),
        RelayHostStatus::Retrying("y".into()),
    ]
    .iter()
    .map(|status| relay_status_line(&mut previous, status))
    .collect();
    assert_eq!(
        lines,
        vec![
            None,
            Some("Radius: not connected; local only".into()),
            None,
            Some("Radius: connected".into()),
            Some("Radius: reconnecting: x".into()),
            None,
            Some("Radius: reconnecting: y".into()),
        ]
    );
}

/// undici checks the subprotocol during the handshake: a gateway that selects another one is a failed connection.
#[test]
fn rejects_different_subprotocol() {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut head = Vec::new();
        let mut byte = [0u8; 1];
        while !head.ends_with(b"\r\n\r\n") {
            stream.read_exact(&mut byte).unwrap();
            head.push(byte[0]);
        }
        let head = String::from_utf8(head).unwrap();
        let key = head
            .split("\r\n")
            .find_map(|line| line.strip_prefix("sec-websocket-key: "))
            .unwrap()
            .to_string();
        let accept = websocket::accept_key(&key);
        let response = format!(
            concat!(
                "HTTP/1.1 101 Switching Protocols\r\n",
                "upgrade: websocket\r\n",
                "connection: Upgrade\r\n",
                "sec-websocket-accept: {}\r\n",
                "sec-websocket-protocol: other\r\n\r\n",
            ),
            accept,
        );
        stream.write_all(response.as_bytes()).unwrap();
    });
    let result = ultron_async::block_on(server::radius_ws::connect(
        &format!("ws://127.0.0.1:{port}/v1/x"),
        "pi-session-relay.host.v1",
        "Bearer t",
        1024,
    ));
    assert_eq!(result.err().as_deref(), Some("Radius WebSocket connection failed"));
    server.join().unwrap();
}
