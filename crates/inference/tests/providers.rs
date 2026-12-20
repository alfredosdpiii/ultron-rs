//! Replays `fixtures/providers.json` against `Inference` over real local HTTP and the fake
//! `claude` CLI, plus the `cap_output_tokens` / `with_contract_schema` table.

use crate::common;

use ai::ReqwestTransport;
use common::{TempDir, ai_fixtures_dir, json_obj};
use inference::Inference;
use inference::payload::{cap_output_tokens, with_contract_schema};
use kernel::{EchoHandler, HostHandler, Signal};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::sync::{Arc, Mutex};
use ultron_json::{JsonDecode, JsonValue};

fn fixture() -> JsonValue {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/providers.json");
    ultron_json::parse(&std::fs::read_to_string(path).unwrap()).unwrap()
}

#[derive(Clone, Default)]
struct Server {
    queue: Arc<Mutex<Vec<JsonValue>>>,
    requests: Arc<Mutex<Vec<JsonValue>>>,
}

impl Server {
    fn start(&self) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let server = self.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { break };
                let server = server.clone();
                std::thread::spawn(move || server.serve(stream));
            }
        });
        addr
    }

    fn read_request_body(
        reader: &mut BufReader<TcpStream>,
        headers: &HashMap<String, String>,
    ) -> Vec<u8> {
        let mut body = Vec::new();
        if let Some(length) = headers.get("content-length") {
            body.resize(length.parse().unwrap(), 0);
            reader.read_exact(&mut body).unwrap();
            return body;
        }
        let is_chunked = headers
            .get("transfer-encoding")
            .is_some_and(|val| val.contains("chunked"));
        if !is_chunked {
            return body;
        }
        loop {
            let mut size_line = String::new();
            reader.read_line(&mut size_line).unwrap();
            let size = usize::from_str_radix(size_line.trim(), 16).unwrap();
            let mut chunk = vec![0; size + 2];
            reader.read_exact(&mut chunk).unwrap();
            if size == 0 {
                break;
            }
            body.extend_from_slice(&chunk[..size]);
        }
        body
    }

    fn write_canned(stream: &mut TcpStream, canned: &JsonValue) {
        let status = canned.get("status").and_then(JsonValue::as_u64).unwrap_or(200);
        let mut head = format!("HTTP/1.1 {status} OK\r\nconnection: close\r\n");
        match canned.get("headers").and_then(JsonValue::as_object) {
            Some(headers) => {
                for (name, value) in headers {
                    head.push_str(&format!("{name}: {}\r\n", value.as_str().unwrap()));
                }
            }
            None => head.push_str("content-type: text/event-stream\r\n"),
        }
        head.push_str("\r\n");
        let _ = stream.write_all(head.as_bytes());

        for chunk in canned.get("chunks").and_then(JsonValue::as_array).unwrap() {
            let bytes: Vec<u8> = match chunk {
                JsonValue::String(text) => text.as_bytes().to_vec(),
                JsonValue::Array(items) => items
                    .iter()
                    .map(|item| item.as_u64().unwrap() as u8)
                    .collect(),
                other => panic!("bad chunk {other}"),
            };
            let _ = stream.write_all(&bytes);
            let _ = stream.flush();
        }
    }

    fn serve(&self, mut stream: TcpStream) {
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 {
            return;
        }

        let mut parts = line.split_whitespace();
        let method = parts.next().unwrap_or_default().to_string();
        let url = parts.next().unwrap_or_default().to_string();
        let mut headers = HashMap::new();
        loop {
            let mut header = String::new();
            reader.read_line(&mut header).unwrap();
            let trimmed = header.trim_end();
            if trimmed.is_empty() {
                break;
            }
            if let Some((name, value)) = trimmed.split_once(':') {
                headers.insert(name.trim().to_lowercase(), value.trim().to_string());
            }
        }

        if headers.contains_key("upgrade") {
            let _ = stream.write_all(
                b"HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\nconnection: close\r\n\r\n",
            );
            return;
        }

        let raw_body = Self::read_request_body(&mut reader, &headers);
        let text = String::from_utf8_lossy(&raw_body).into_owned();
        let body = if text.is_empty() {
            JsonValue::Null
        } else {
            ultron_json::parse(&text).unwrap_or(JsonValue::String(text))
        };

        self.requests.lock().unwrap().push(json_obj([
            ("method", JsonValue::from(method)),
            ("url", JsonValue::from(url)),
            ("body", body),
        ]));

        let canned = {
            let mut queue = self.queue.lock().unwrap();
            (!queue.is_empty()).then(|| queue.remove(0))
        };
        let Some(canned) = canned else {
            let reply = concat!(
                "HTTP/1.1 500 Internal Server Error\r\n",
                "content-type: application/json\r\n",
                "connection: close\r\n\r\n",
                r#"{"error":{"message":"unexpected request"}}"#,
            );
            let _ = stream.write_all(reply.as_bytes());
            return;
        };

        Self::write_canned(&mut stream, &canned);
    }
}

fn substituted(value: &JsonValue, host: &str, fixtures_dir: &str) -> JsonValue {
    ultron_json::parse(
        &value
            .to_string()
            .replace("<host>", host)
            .replace("<fixtures>", fixtures_dir),
    )
    .unwrap()
}

fn normalized(value: &JsonValue, host: &str) -> JsonValue {
    let text = value.to_string().replace(host, "<host>");
    let mut out = String::new();
    let mut rest = text.as_str();
    while let Some(pos) = rest.find("frame-") {
        out.push_str(&rest[..pos + 6]);
        let tail = &rest[pos + 6..];
        if tail.len() >= 36
            && tail[..36]
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit() || byte == b'-')
        {
            out.push_str("ID");
            rest = &tail[36..];
        } else {
            rest = tail;
        }
    }
    out.push_str(rest);
    ultron_json::parse(&out).unwrap()
}

fn run(scenario: &JsonValue, dir: &Path) -> (JsonValue, Vec<JsonValue>, Option<String>) {
    let fixtures_dir = ai_fixtures_dir().display().to_string();
    let server = Server::default();
    *server.queue.lock().unwrap() = scenario
        .get("responses")
        .and_then(JsonValue::as_array)
        .cloned()
        .unwrap_or_default();
    let host = server.start();

    let model_json = substituted(scenario.get("model").unwrap(), &host, &fixtures_dir);
    let model = ai::Model::from_json(&model_json).unwrap();
    let empty_obj = json_obj([]);
    let raw_env = scenario
        .get("env")
        .filter(|val| !val.is_null())
        .unwrap_or(&empty_obj);
    let env_json = substituted(raw_env, &host, &fixtures_dir);
    let mut env: ai::env::ProviderEnv = env_json
        .as_object()
        .unwrap()
        .iter()
        .map(|(key, val)| (key.clone(), val.as_str().unwrap().to_string()))
        .collect();

    let mut log = None;
    if let Some(reply) = scenario.get("cliReply").and_then(JsonValue::as_str) {
        let cli = dir.join("claude-DIR");
        std::fs::create_dir_all(&cli).unwrap();
        std::fs::write(cli.join("reply"), reply).unwrap();
        std::fs::write(cli.join("log"), "").unwrap();
        for (key, value) in [
            (
                ai::claude_code_cli::CLAUDE_CODE_BIN_ENV,
                format!("{fixtures_dir}/fake-claude/claude"),
            ),
            (ai::claude_code_cli::CLAUDE_CODE_WARM_ENV, "0".into()),
            ("FAKE_CLAUDE_REPLY", cli.join("reply").display().to_string()),
            ("FAKE_CLAUDE_LOG", cli.join("log").display().to_string()),
        ] {
            env.insert(key.into(), value);
        }
        log = Some(cli.join("log"));
    }

    let transport: Arc<dyn ai::Transport> = Arc::new(ReqwestTransport::for_env(&|_| None, None));
    let handler = Inference::new(
        Arc::new(EchoHandler),
        model,
        scenario
            .get("apiKey")
            .and_then(JsonValue::as_str)
            .map(str::to_string),
        transport.clone(),
        dir.join("context"),
    )
    .with_stream(Arc::new(common::EnvStream { env, transport }));

    let JsonValue::Object(payload) = scenario.get("payload").unwrap().clone() else {
        panic!("payload must be an object");
    };
    let result = handler.handle("rlm.infer", payload, &Signal::new()).unwrap();
    let requests = server.requests.lock().unwrap().clone();
    let cli = log.map(|log_path| {
        std::fs::read_to_string(log_path)
            .unwrap()
            .replace(&dir.display().to_string(), "<dir>")
            .replace(&fixtures_dir, "<fixtures>")
    });
    let requests = requests
        .iter()
        .map(|req| normalized(req, &host))
        .collect();
    (normalized(&result, &host), requests, cli)
}

fn replay(name: &str) {
    let data = fixture();
    let scenario = data
        .get("scenarios")
        .and_then(JsonValue::as_array)
        .unwrap()
        .iter()
        .find(|item| item.get("name").and_then(JsonValue::as_str) == Some(name))
        .unwrap_or_else(|| panic!("no scenario {name}"));
    let dir = TempDir::new("providers");
    let (result, requests, cli) = run(scenario, dir.path());
    assert_eq!(&result, scenario.get("result").unwrap(), "{name}: rlm.infer result");

    match cli {
        Some(cli) => assert_eq!(
            &JsonValue::from(cli),
            scenario.get("cli").unwrap(),
            "{name}: the fake claude's argv and stdin"
        ),
        None => {
            let expected = scenario
                .get("requests")
                .and_then(JsonValue::as_array)
                .unwrap();
            assert_eq!(requests.len(), expected.len(), "{name}: requests {requests:#?}");
            for (actual, expected) in requests.iter().zip(expected) {
                assert_eq!(actual.get("method"), expected.get("method"), "{name}: method");
                assert_eq!(actual.get("url"), expected.get("url"), "{name}: path");
                let actual_body =
                    jsrt::json::normalize_numbers(actual.get("body").cloned().unwrap()).to_string();
                let expected_body =
                    jsrt::json::normalize_numbers(expected.get("body").cloned().unwrap())
                        .to_string();
                assert_eq!(actual_body, expected_body, "{name}: body");
            }
        }
    }
}

#[test]
fn provider_anthropic_messages() {
    replay("anthropic-messages");
}

#[test]
fn provider_anthropic_thinking_cap() {
    replay("anthropic-messages-thinking");
}

#[test]
fn provider_openai_completions() {
    replay("openai-completions");
}

#[test]
fn provider_openai_responses() {
    replay("openai-responses");
}

#[test]
fn provider_azure_openai_responses() {
    replay("azure-openai-responses");
}

#[test]
fn provider_openai_codex_responses() {
    replay("openai-codex-responses");
}

#[test]
fn provider_google_generative_ai() {
    replay("google-generative-ai");
}

#[test]
fn provider_google_vertex() {
    replay("google-vertex");
}

#[test]
fn provider_mistral_conversations() {
    replay("mistral-conversations");
}

#[test]
fn provider_bedrock_converse_stream() {
    replay("bedrock-converse-stream");
}

#[test]
fn provider_pi_messages() {
    replay("pi-messages");
}

#[test]
fn provider_claude_code_cli_contract() {
    replay("claude-code-cli");
}

#[test]
fn every_provider_scenario_replayed() {
    let data = fixture();
    let names: Vec<String> = data
        .get("scenarios")
        .and_then(JsonValue::as_array)
        .unwrap()
        .iter()
        .map(|item| item.get("name").and_then(JsonValue::as_str).unwrap().to_string())
        .collect();
    let source = include_str!("providers.rs");
    for name in names {
        assert!(
            source.contains(&format!("replay(\"{name}\")")),
            "{name} is not replayed"
        );
    }
}

#[test]
fn payload_caps_match_typescript() {
    let data = fixture();
    for case in data.get("caps").and_then(JsonValue::as_array).unwrap() {
        let api = case.get("api").and_then(JsonValue::as_str).unwrap();
        let contract = case.get("contract").filter(|val| !val.is_null());
        let out = cap_output_tokens(
            with_contract_schema(case.get("payload").unwrap().clone(), contract, api),
            case.get("limit").and_then(JsonValue::as_u64).unwrap(),
            api,
            case.get("provider").and_then(JsonValue::as_str).unwrap(),
        );
        assert_eq!(
            jsrt::json::normalize_numbers(out),
            jsrt::json::normalize_numbers(case.get("out").unwrap().clone()),
            "{case}"
        );
    }
}
