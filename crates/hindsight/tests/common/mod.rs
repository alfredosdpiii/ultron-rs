//! The fake Hindsight server (fixtures/fake_hindsight.py, the one the TypeScript generator recorded against) and
//! the fixture's normalization.
#![allow(dead_code, reason = "shared test helper used across integration test binaries")]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use ultron_json::{JsonMap, JsonValue};
use ultron_regex::Regex;

/// crates/hindsight/fixtures, from this crate's tests and from review's (its lessons replay the same fixture).
const FIXTURES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../hindsight/fixtures");

pub struct FakeHindsight {
    child: Child,
    pub port: u16,
}

impl FakeHindsight {
    pub fn start() -> FakeHindsight {
        let python = kernel::env::python(|name| std::env::var(name).ok());
        let script = Path::new(FIXTURES).join("fake_hindsight.py");
        let mut child = Command::new(python)
            .arg("-I")
            .arg(script)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("start the fake Hindsight server");

        let mut line = String::new();
        BufReader::new(child.stdout.take().expect("fake server stdout"))
            .read_line(&mut line)
            .expect("read fake server port");

        let port = line.trim().parse().expect("the fake server prints its port");
        FakeHindsight { child, port }
    }

    pub fn base(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    fn control(&self, method: &str, path: &str) -> JsonValue {
        let mut stream = TcpStream::connect(("127.0.0.1", self.port)).expect("connect fake server");
        write!(
            stream,
            "{method} {path} HTTP/1.1\r\nhost: fake\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
        )
        .expect("write control request");

        let mut text = String::new();
        stream
            .read_to_string(&mut text)
            .expect("read control response");

        let body = text.split_once("\r\n\r\n").expect("HTTP response head").1;
        ultron_json::parse(body).expect("control response JSON")
    }

    pub fn reset(&self) {
        self.control("POST", "/__reset");
    }

    /// Every request since the last reset: request line, lower-cased headers other than `transport` sorted by
    /// name, and the body.
    pub fn requests(&self, transport: &[String]) -> JsonValue {
        let log = self.control("GET", "/__log");
        let entries = log.as_array().expect("log array");

        let normalized: Vec<JsonValue> = entries
            .iter()
            .map(|entry| normalize_logged_request(entry, transport))
            .collect();
        JsonValue::Array(normalized)
    }

    /// Every request since the last reset, with all headers, as received.
    pub fn raw_requests(&self) -> JsonValue {
        self.control("GET", "/__log")
    }
}

fn normalize_logged_request(entry: &JsonValue, transport: &[String]) -> JsonValue {
    let raw_headers = entry
        .get("headers")
        .and_then(JsonValue::as_array)
        .expect("headers array");

    let mut headers: Vec<(String, String)> = raw_headers
        .iter()
        .map(|pair| {
            let name = pair
                .get_index(0)
                .and_then(JsonValue::as_str)
                .expect("header name")
                .to_lowercase();
            let value = pair
                .get_index(1)
                .and_then(JsonValue::as_str)
                .expect("header value")
                .to_string();
            (name, value)
        })
        .filter(|(name, _)| !transport.contains(name))
        .collect();
    headers.sort_by(|left, right| left.0.cmp(&right.0));

    let header_values: Vec<JsonValue> = headers
        .into_iter()
        .map(|(name, value)| JsonValue::Array(vec![JsonValue::String(name), JsonValue::String(value)]))
        .collect();

    let mut map = JsonMap::new();
    map.insert(
        "line".into(),
        entry.get("line").cloned().unwrap_or(JsonValue::Null),
    );
    map.insert("headers".into(), JsonValue::Array(header_values));
    map.insert(
        "body".into(),
        entry.get("body").cloned().unwrap_or(JsonValue::Null),
    );
    JsonValue::Object(map)
}

impl Drop for FakeHindsight {
    fn drop(&mut self) {
        drop(self.child.stdin.take());
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// A port nothing listens on.
pub fn closed_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
    listener.local_addr().expect("listener addr").port()
}

pub fn fixture() -> JsonValue {
    let path = Path::new(FIXTURES).join("exchanges.json");
    let raw = std::fs::read_to_string(path).expect("read exchanges.json");
    ultron_json::parse(&raw).expect("parse exchanges.json")
}

/// `{base}` / `{closed}` in strings -> this run's addresses.
pub fn fill(value: &JsonValue, base: &str, closed: u16) -> JsonValue {
    let text = ultron_json::stringify_exact(value)
        .replace("{base}", base)
        .replace("{closed}", &format!("http://127.0.0.1:{closed}"));
    ultron_json::parse(&text).expect("parse filled fixture")
}

/// The generator's normalization: ports, uuids numbered by first appearance, ISO times.
pub struct Normalizer {
    port: u16,
    closed: u16,
}

impl Normalizer {
    pub fn new(port: u16, closed: u16) -> Normalizer {
        Normalizer { port, closed }
    }

    pub fn apply(&self, value: &JsonValue) -> JsonValue {
        let text = ultron_json::stringify_exact(value)
            .replace(&format!("127.0.0.1:{}", self.port), "127.0.0.1:<port>")
            .replace(&format!("127.0.0.1:{}", self.closed), "127.0.0.1:<closed>");

        let uuid = Regex::new(r"[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}")
            .expect("uuid regex");
        let mut seen_ids: Vec<String> = Vec::new();
        let text = uuid.replace_all_fn(&text, |found| {
            let uuid_text = found.get(0).expect("full match").as_str().to_string();
            let position = seen_ids
                .iter()
                .position(|seen| *seen == uuid_text)
                .unwrap_or_else(|| {
                    seen_ids.push(uuid_text);
                    seen_ids.len() - 1
                });
            format!("<uuid-{}>", position + 1)
        });

        let time = Regex::new(r"\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}\.\d{3}Z").expect("time regex");
        let normalized = time.replace_all(&text, "<time>");
        ultron_json::parse(&normalized).expect("parse normalized JSON")
    }
}

pub fn strings(value: &JsonValue) -> Vec<String> {
    value
        .as_array()
        .expect("string array")
        .iter()
        .map(|item| item.as_str().expect("string element").to_string())
        .collect()
}

/// A memory error's code, else the message (the generator records `error.code ?? error.message`).
pub fn error_text(text: &str) -> String {
    text.strip_prefix("Memory operation did not complete (")
        .and_then(|rest| rest.strip_suffix(')'))
        .unwrap_or(text)
        .to_string()
}
