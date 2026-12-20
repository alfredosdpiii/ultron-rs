//! Replays crates/mcp/fixtures/client.json: the Rust client runs the same steps against the same
//! fake server as the TypeScript client did, and every result, error, event and raw JSON-RPC
//! frame (both directions) must match.

use crate::common::{json_map, json_obj, parse_json, pretty_json, python, tempdir};
use mcp::{
    CancelToken, Client, ClientOptions, Error, RequestOptions, StdioOptions, StdioTransport,
    Transport,
};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use ultron_json::{JsonMap, JsonValue};

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures")
}

fn error_value(error: &Error) -> JsonValue {
    let mut out = json_map([
        ("name", JsonValue::from(error.name())),
        ("message", JsonValue::from(error.to_string())),
    ]);
    if let Error::Mcp { code, data, .. } = error {
        out.insert("code".into(), JsonValue::from(*code));
        if let Some(data) = data {
            out.insert("data".into(), data.clone());
        }
    }
    JsonValue::Object(out)
}

fn unit(result: Result<(), Error>) -> Result<JsonValue, Error> {
    result.map(|()| JsonValue::Null)
}

/// The complete frames the fake server has logged so far (a line still being written is left out).
fn logged(log: &Path) -> Vec<JsonValue> {
    let text = std::fs::read_to_string(log).unwrap_or_default();
    let complete = text.rfind('\n').map_or("", |end| &text[..end]);
    complete.lines().map(parse_json).collect()
}

/// How many `tools/call` requests for `name` the fake server has read.
fn calls_read(log: &Path, name: &str) -> usize {
    logged(log)
        .iter()
        .filter(|frame| frame.get("dir").and_then(JsonValue::as_str) == Some("in"))
        .filter_map(|frame| ultron_json::parse(frame.get("line")?.as_str()?).ok())
        .filter(|message| {
            message.get("method").and_then(JsonValue::as_str) == Some("tools/call")
                && message
                    .get("params")
                    .and_then(|params| params.get("name"))
                    .and_then(JsonValue::as_str)
                    == Some(name)
        })
        .count()
}

fn run_step(
    client: &Client,
    step: &JsonValue,
    events: &Arc<Mutex<Vec<JsonValue>>>,
    log: &Path,
) -> Result<JsonValue, Error> {
    let field = |key: &str| step.get(key).and_then(JsonValue::as_str);
    match field("op").unwrap_or_default() {
        "listTools" => client
            .list_tools(RequestOptions::default())
            .map(JsonValue::Array),
        "listResources" => client
            .list_resources(RequestOptions::default())
            .map(JsonValue::Array),
        "listResourceTemplates" => client
            .list_resource_templates(RequestOptions::default())
            .map(JsonValue::Array),
        "listResourcesPage" => {
            client.list_resources_page(field("cursor"), RequestOptions::default())
        }
        "readResource" => {
            client.read_resource(field("uri").unwrap_or_default(), RequestOptions::default())
        }
        "ping" => unit(client.ping(RequestOptions::default())),
        "request" => client.request(
            field("method").unwrap_or_default(),
            step.get("params").cloned(),
            RequestOptions::default(),
        ),
        "notify" => unit(client.notify(
            field("method").unwrap_or_default(),
            step.get("params").cloned(),
        )),
        "close" => {
            client.close();
            Ok(JsonValue::Null)
        }
        "callTool" => run_call_tool_step(client, step, events, log),
        other => panic!("unknown step {other}"),
    }
}

fn run_call_tool_step(
    client: &Client,
    step: &JsonValue,
    events: &Arc<Mutex<Vec<JsonValue>>>,
    log: &Path,
) -> Result<JsonValue, Error> {
    let field = |key: &str| step.get(key).and_then(JsonValue::as_str);
    let mut options = RequestOptions::default();
    if let Some(millis) = step.get("timeoutMs").and_then(JsonValue::as_u64) {
        options.timeout = Some(Duration::from_millis(millis));
    }
    if step.get("progress") == Some(&JsonValue::Bool(true)) {
        let events = events.clone();
        options.on_progress = Some(Arc::new(move |progress: &JsonValue| {
            events
                .lock()
                .unwrap()
                .push(json_obj([("progress", progress.clone())]));
        }));
    }

    let cancel = field("abort").map(|reason| (CancelToken::new(), reason.to_string()));
    options.cancel = cancel.as_ref().map(|(token, _)| token.clone());
    let name = field("name").unwrap_or_default().to_string();
    let before = calls_read(log, &name);
    let call = {
        let client = client.clone();
        let name = name.clone();
        let args = step.get("args").cloned();
        std::thread::spawn(move || client.call_tool(&name, args, options))
    };

    if let Some((token, reason)) = cancel {
        let deadline = Instant::now() + Duration::from_secs(120);
        while calls_read(log, &name) == before && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        token.cancel(Some(&reason));
    }
    call.join().unwrap()
}

fn read_frames(log: &Path) -> Vec<JsonValue> {
    std::fs::read_to_string(log)
        .unwrap()
        .lines()
        .map(parse_json)
        .collect()
}

/// Compares serialized JSON, so key order counts too.
fn assert_json(label: &str, actual: &JsonValue, expected: &JsonValue) {
    assert_eq!(pretty_json(actual), pretty_json(expected), "{label}");
}

#[test]
fn client_replays_stdio_fixture() {
    let fixture = parse_json(&std::fs::read_to_string(fixtures().join("client.json")).unwrap());
    let roots = fixture.get("roots").unwrap().as_array().unwrap().clone();

    for session in fixture.get("sessions").unwrap().as_array().unwrap() {
        let config = session.get("client").unwrap();
        let dir = tempdir();
        let log = dir.path().join("log.jsonl");
        let client = Client::new(ClientOptions {
            name: config.get("name").unwrap().as_str().unwrap().into(),
            version: config.get("version").unwrap().as_str().unwrap().into(),
            title: config
                .get("title")
                .and_then(JsonValue::as_str)
                .map(Into::into),
            protocol_version: config
                .get("protocolVersion")
                .and_then(JsonValue::as_str)
                .map(Into::into),
            roots: (config.get("roots") == Some(&JsonValue::Bool(true))).then(|| roots.clone()),
            ..ClientOptions::default()
        });

        let events = Arc::new(Mutex::new(Vec::new()));
        let sink = events.clone();
        client.on_error(move |err| {
            sink.lock()
                .unwrap()
                .push(json_obj([("error", JsonValue::from(err))]));
        });

        let sink = events.clone();
        client.on_notification("notifications/tools/list_changed", move |params| {
            sink.lock().unwrap().push(json_obj([(
                "notification",
                params.cloned().unwrap_or(JsonValue::Null),
            )]));
        });

        let sink = events.clone();
        client.on_close(move || {
            sink.lock()
                .unwrap()
                .push(json_obj([("closed", JsonValue::Bool(true))]));
        });

        let transport = Arc::new(StdioTransport::new(StdioOptions {
            command: python(),
            args: vec![
                "-I".into(),
                fixtures().join("fake_server.py").to_string_lossy().into(),
            ],
            env: vec![("MCP_FAKE_LOG".into(), log.to_string_lossy().into())],
            ..StdioOptions::default()
        }));

        let mut results = Vec::new();
        let connect = client.connect(transport.clone() as Arc<dyn Transport>);
        let mut first = json_map([
            ("op", JsonValue::from("connect")),
            ("state", JsonValue::from(client.connection_state().as_str())),
        ]);
        match connect {
            Ok(val) => {
                first.insert("ok".into(), val);
            }
            Err(err) => {
                first.insert("error".into(), error_value(&err));
            }
        }
        results.push(JsonValue::Object(first));

        let expected = session.get("results").unwrap().as_array().unwrap();
        for recorded in &expected[1..] {
            let mut record: JsonMap = recorded.as_object().unwrap().clone();
            record.remove("ok");
            record.remove("error");
            let outcome = run_step(&client, &JsonValue::Object(record.clone()), &events, &log);
            match outcome {
                Ok(val) => {
                    record.insert("ok".into(), val);
                }
                Err(err) => {
                    record.insert("error".into(), error_value(&err));
                }
            }
            results.push(JsonValue::Object(record));
        }

        client.close();
        let label = config.get("name").unwrap().as_str().unwrap();
        for (actual, exp) in results.iter().zip(expected) {
            assert_json(label, actual, exp);
        }
        assert_eq!(results.len(), expected.len(), "{label}");

        let state = json_obj([
            (
                "connectionState",
                JsonValue::from(client.connection_state().as_str()),
            ),
            (
                "protocolVersion",
                client
                    .protocol_version()
                    .map_or(JsonValue::Null, JsonValue::from),
            ),
            (
                "serverInfo",
                client.server_info().unwrap_or(JsonValue::Null),
            ),
            (
                "serverCapabilities",
                client.server_capabilities().unwrap_or(JsonValue::Null),
            ),
            (
                "instructions",
                client
                    .instructions()
                    .map_or(JsonValue::Null, JsonValue::from),
            ),
        ]);
        assert_json(label, &state, session.get("state").unwrap());
        assert_json(
            label,
            &JsonValue::Array(events.lock().unwrap().clone()),
            session.get("events").unwrap(),
        );
        assert_json(
            label,
            &JsonValue::Array(read_frames(&log)),
            session.get("frames").unwrap(),
        );
        assert_eq!(
            transport.stderr(),
            session.get("stderr").unwrap().as_str().unwrap(),
            "{label}"
        );
    }
}
