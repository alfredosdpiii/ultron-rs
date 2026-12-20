//! Replays crates/mcp/fixtures/http.json: the Rust client over HttpTransport runs the same steps
//! against the same fake HTTP server as the TypeScript StreamableHttpTransport did; results,
//! errors and received requests must match.

use crate::common::{json_map, json_obj, parse_json, python, tempdir};
use mcp::http::{HttpOptions, HttpTransport, http_error};
use mcp::{Client, ClientOptions, Error, RequestOptions, Transport};
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Arc;
use ultron_json::{JsonMap, JsonValue};

fn error_value(error: &Error) -> JsonValue {
    if let Some((kind, status)) = http_error(error) {
        return json_obj([
            ("name", JsonValue::from(kind.name())),
            ("message", JsonValue::from(error.to_string())),
            ("status", JsonValue::from(u64::from(status))),
        ]);
    }
    let mut out = json_map([
        ("name", JsonValue::from(error.name())),
        ("message", JsonValue::from(error.to_string())),
    ]);
    if let Error::Mcp { code, .. } = error {
        out.insert("code".into(), JsonValue::from(*code));
    }
    JsonValue::Object(out)
}

#[test]
fn http_transport_matches_fixture() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures");
    let fixture = parse_json(&std::fs::read_to_string(dir.join("http.json")).unwrap());
    let tmp = tempdir();
    let log = tmp.path().join("log.jsonl");

    let mut server = Command::new(python())
        .arg(dir.join("fake_http_server.py"))
        .env("MCP_FAKE_LOG", &log)
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut port = String::new();
    BufReader::new(server.stdout.take().unwrap())
        .read_line(&mut port)
        .unwrap();

    let transport = Arc::new(HttpTransport::new(HttpOptions {
        url: format!("http://127.0.0.1:{}/mcp", port.trim()),
        headers: vec![("X-Custom".into(), "c1".into())],
        ..HttpOptions::default()
    }));
    let client = Client::new(ClientOptions {
        name: "fixture-client".into(),
        version: "1.0.0".into(),
        ..ClientOptions::default()
    });
    client
        .connect(Arc::clone(&transport) as Arc<dyn Transport>)
        .unwrap();

    let connect_ok = json_obj([
        (
            "protocolVersion",
            client
                .protocol_version()
                .map_or(JsonValue::Null, JsonValue::from),
        ),
        (
            "sessionId",
            transport
                .session_id()
                .map_or(JsonValue::Null, JsonValue::from),
        ),
    ]);
    let mut steps = vec![json_obj([
        ("op", JsonValue::from("connect")),
        ("ok", connect_ok),
    ])];

    for step in fixture
        .get("steps")
        .unwrap()
        .as_array()
        .unwrap()
        .iter()
        .skip(1)
    {
        let op = step.get("op").unwrap().as_str().unwrap();
        let result = match op {
            "listTools" => client
                .list_tools(RequestOptions::default())
                .map(JsonValue::Array),
            "close" => {
                client.close();
                Ok(JsonValue::Null)
            }
            _ => client.call_tool(
                step.get("name").unwrap().as_str().unwrap(),
                Some(
                    step.get("args")
                        .cloned()
                        .unwrap_or_else(|| JsonValue::Object(JsonMap::new())),
                ),
                RequestOptions::default(),
            ),
        };
        let mut out = step.clone();
        let obj = out.as_object_mut().unwrap();
        obj.remove("ok");
        obj.remove("err");
        match result {
            Ok(val) => {
                obj.insert("ok".into(), val);
            }
            Err(err) => {
                obj.insert("err".into(), error_value(&err));
            }
        }
        steps.push(out);
    }

    let wanted = fixture.get("requests").unwrap().as_array().unwrap().len();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
    while std::fs::read_to_string(&log)
        .unwrap_or_default()
        .matches('\n')
        .count()
        < wanted
        && std::time::Instant::now() < deadline
    {
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let _ = server.kill();
    let _ = server.wait();

    assert_eq!(JsonValue::Array(steps), *fixture.get("steps").unwrap());
    let requests: Vec<JsonValue> = std::fs::read_to_string(&log)
        .unwrap()
        .lines()
        .map(parse_json)
        .collect();
    let split = |list: &[JsonValue]| -> (Vec<JsonValue>, Vec<JsonValue>) {
        list.iter()
            .cloned()
            .partition(|req| req.get("method").and_then(JsonValue::as_str) != Some("GET"))
    };
    let (got, got_get) = split(&requests);
    let (want, want_get) = split(fixture.get("requests").unwrap().as_array().unwrap());
    assert_eq!(got, want);
    assert_eq!(got_get, want_get);
}
