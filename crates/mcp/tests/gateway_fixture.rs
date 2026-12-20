//! Replays crates/mcp/fixtures/gateway.json, recorded from the TypeScript `mcp` gateway
//! (extensions/mcp/index.ts) by generate-gateway.mjs: the same mcp.json files, fake servers and
//! steps run through the Rust gateway, and every result (content and details), notice, server log
//! and lifecycle trace must match.

use crate::common::{json_map, json_obj, parse_json, python, tempdir};
use mcp::CancelToken;
use mcp::config::ServerEntry;
use mcp::connection::{ConnectionEnv, SecretSink};
use mcp::gateway::{Gateway, GatewayOptions, server_names_of};
use mcp::log::ServerLog;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use ultron_json::{JsonMap, JsonValue};

/// Hang guard for every wait on a condition.
const GUARD: Duration = Duration::from_secs(120);

fn fixture() -> &'static JsonValue {
    static FIXTURE: OnceLock<JsonValue> = OnceLock::new();
    FIXTURE.get_or_init(|| {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/gateway.json");
        parse_json(&std::fs::read_to_string(path).unwrap())
    })
}

fn fixtures_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures")
}

fn server_script() -> String {
    fixtures_dir()
        .join("fake_gateway_server.py")
        .display()
        .to_string()
}

/// Waits for `ready` (a condition on files or state), failing after the hang guard.
fn wait_until(what: &str, mut ready: impl FnMut() -> bool) {
    let start = Instant::now();
    while !ready() {
        assert!(start.elapsed() < GUARD, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

struct HttpServer(Child, String);

impl HttpServer {
    fn start(dir: &Path) -> Self {
        let mut child = Command::new(python())
            .arg(fixtures_dir().join("fake_http_server.py"))
            .env("MCP_FAKE_LOG", dir.join("http.log"))
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut line = String::new();
        BufReader::new(child.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        HttpServer(child, line.trim().to_string())
    }
}

impl Drop for HttpServer {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// The TypeScript generator's placeholders, filled.
fn fill(config: &JsonValue, port: &str, log_alpha: &Path) -> JsonValue {
    let text = config
        .to_string()
        .replace("<PY>", &python())
        .replace("<SERVER>", &server_script())
        .replace("<LOG_ALPHA>", &log_alpha.display().to_string())
        .replace("<PORT>", port);
    parse_json(&text)
}

/// Paths of saved binary resources (`<dir>/ultron-mcp-<16 hex><ext>`) as `<SAVED><ext>`.
fn replace_saved(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(offset) = rest.find("ultron-mcp-") {
        let hex: String = rest[offset + 11..].chars().take(16).collect();
        if hex.len() == 16 && hex.chars().all(|ch| ch.is_ascii_hexdigit()) {
            let before = &rest[..offset];
            let start = before
                .rfind(|ch: char| ch == '"' || ch.is_whitespace())
                .map_or(0, |pos| pos + 1);
            if before[start..].starts_with('/') {
                out.push_str(&before[..start]);
                out.push_str("<SAVED>");
                rest = &rest[offset + 27..];
                continue;
            }
        }
        out.push_str(&rest[..offset + 11]);
        rest = &rest[offset + 11..];
    }
    out.push_str(rest);
    out
}

struct Scenario {
    base: PathBuf,
    agent: PathBuf,
    cwd: PathBuf,
    port: String,
}

impl Scenario {
    fn normalize(&self, value: &JsonValue) -> JsonValue {
        let text = value
            .to_string()
            .replace(&server_script(), "<SERVER>")
            .replace(&python(), "<PY>")
            .replace(&self.cwd.display().to_string(), "<CWD>")
            .replace(&self.agent.display().to_string(), "<AGENT>")
            .replace(&self.base.display().to_string(), "<BASE>")
            .replace(&format!("127.0.0.1:{}", self.port), "127.0.0.1:<PORT>");
        parse_json(&replace_saved(&text))
    }
}

/// `<TIME>` for the ISO timestamp that starts each log line.
fn mask_times(text: &str) -> String {
    text.split_inclusive('\n')
        .map(|line| {
            let stamp = line.get(..24).unwrap_or_default();
            if stamp.len() == 24 && stamp.as_bytes()[10] == b'T' && stamp.ends_with('Z') {
                format!("<TIME>{}", &line[24..])
            } else {
                line.to_string()
            }
        })
        .collect()
}

fn read_lines(path: &Path) -> Vec<JsonValue> {
    let mut lines: Vec<String> = std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter(|line| !line.is_empty())
        .map(String::from)
        .collect();
    lines.sort();
    lines.into_iter().map(JsonValue::from).collect()
}

fn run_event(
    gateway: &Arc<Gateway>,
    expected: &JsonValue,
    agent: &Path,
    log_alpha: &Path,
    secrets: &Arc<Mutex<Vec<String>>>,
) -> JsonValue {
    let mut got = JsonMap::new();
    for key in ["op", "params", "server", "tool", "text"] {
        if let Some(value) = expected.get(key)
            && !(key == "tool" && expected.get("op").and_then(JsonValue::as_str) == Some("tool"))
        {
            got.insert(key.into(), value.clone());
        }
    }

    let execute = |params: &JsonValue| -> JsonValue {
        match gateway.execute(params.as_object().unwrap(), None) {
            Ok(result) => json_obj([("result", result)]),
            Err(error) => json_obj([("threw", JsonValue::from(error))]),
        }
    };

    match expected.get("op").unwrap().as_str().unwrap() {
        "tool" => {
            let tool = gateway.tool().map_or(JsonValue::Null, |item| {
                json_obj([
                    ("name", JsonValue::from(item.name)),
                    ("label", JsonValue::from(item.label)),
                    ("description", JsonValue::from(item.description)),
                    ("parameters", item.parameters),
                ])
            });
            got.insert("tool".into(), tool);
        }
        "call" => {
            if let Some(map) = execute(expected.get("params").unwrap()).as_object() {
                for (key, val) in map {
                    got.insert(key.clone(), val.clone());
                }
            }
        }
        "start" => {
            let notices: Vec<JsonValue> = gateway
                .start(None)
                .into_iter()
                .map(|(message, level)| {
                    json_obj([
                        ("message", JsonValue::from(message)),
                        ("level", JsonValue::from(level)),
                    ])
                })
                .collect();
            got.insert("notices".into(), JsonValue::Array(notices));
        }
        "waitConnected" => {
            gateway.settle();
            let status = gateway.status();
            let servers = status
                .get("details")
                .and_then(|details| details.get("servers"))
                .and_then(JsonValue::as_array)
                .unwrap();

            let server = servers
                .iter()
                .find(|srv| srv.get("name") == expected.get("server"))
                .unwrap()
                .get("status")
                .unwrap()
                .clone();

            got.insert("status".into(), server);
        }

        "waitTool" => {
            let mut found = false;
            wait_until("the changed tool list", || {
                let listed = execute(&json_obj([("server", expected.get("server").unwrap().clone())]));
                found = listed
                    .get("result")
                    .and_then(|res| res.get("details"))
                    .and_then(|details| details.get("tools"))
                    .and_then(JsonValue::as_array)
                    .is_some_and(|tools| tools.contains(expected.get("tool").unwrap()));
                found
            });
            got.insert("found".into(), JsonValue::Bool(found));
        }

        "log" => {
            let text = std::fs::read_to_string(agent.join("mcp.log")).unwrap_or_default();
            got.insert("text".into(), JsonValue::from(mask_times(&text)));
        }

        "mask" => {
            let mut text = expected.get("text").unwrap().as_str().unwrap().to_string();
            for secret in secrets.lock().unwrap().iter() {
                text = text.replace(secret.as_str(), "[REDACTED:known_secret]");
            }
            got.insert("masked".into(), JsonValue::from(text));
        }

        "shutdown" => gateway.close(),

        "serverLog" => {
            got.insert("lines".into(), JsonValue::Array(read_lines(log_alpha)));
        }

        "cancel" => {
            let calls = || {
                std::fs::read_to_string(log_alpha)
                    .unwrap_or_default()
                    .matches("tools/call hang")
                    .count()
            };

            let before = calls();
            let cancel = CancelToken::new();
            let params = expected.get("params").unwrap().as_object().unwrap().clone();

            let outcome = std::thread::scope(|scope| {
                let running = scope.spawn(|| gateway.execute(&params, Some(&cancel)));
                wait_until("the server to receive the call", || calls() > before);
                cancel.cancel(None);
                running.join().unwrap()
            });

            match outcome {
                Ok(result) => {
                    got.insert("result".into(), result);
                }
                Err(error) => {
                    got.insert("threw".into(), JsonValue::from(error));
                }
            }
        }
        other => panic!("unknown op {other}"),
    }

    JsonValue::Object(got)
}

fn run(recorded: &JsonValue) {
    let tmp = tempdir();
    let base = std::fs::canonicalize(tmp.path()).unwrap();
    let agent = base.join("agent");
    let cwd = base.join("project");

    std::fs::create_dir_all(cwd.join(".pi")).unwrap();
    std::fs::create_dir_all(&agent).unwrap();

    let name = recorded.get("name").unwrap().as_str().unwrap();
    let dir = base.join(name);
    std::fs::create_dir_all(&dir).unwrap();

    let log_alpha = dir.join("alpha.log");
    let http = HttpServer::start(&dir);
    let scenario = Scenario {
        base: base.clone(),
        agent: agent.clone(),
        cwd: cwd.clone(),
        port: http.1.clone(),
    };

    let config = if name == "empty" {
        JsonValue::Object(JsonMap::new())
    } else {
        fixture().get("config").unwrap().clone()
    };
    if let Some(global) = config.get("global") {
        std::fs::write(
            agent.join("mcp.json"),
            fill(global, &http.1, &log_alpha).to_string(),
        )
        .unwrap();
    }
    if let Some(project) = config.get("project") {
        std::fs::write(
            cwd.join(".pi/mcp.json"),
            fill(project, &http.1, &log_alpha).to_string(),
        )
        .unwrap();
    }

    let secrets: Arc<Mutex<Vec<String>>> = Arc::default();
    let sink_secrets = secrets.clone();
    let sink: SecretSink = Arc::new(move |values: &[String]| {
        let mut known = sink_secrets.lock().unwrap();
        for value in values.iter().map(|val| val.trim()) {
            if value.chars().count() >= 8 && !known.iter().any(|item| item == value) {
                known.push(value.to_string());
            }
        }
    });

    let env_overlay = fixture()
        .get("env")
        .unwrap()
        .as_object()
        .unwrap()
        .iter()
        .map(|(key, val)| (key.clone(), val.as_str().unwrap().to_string()))
        .collect();
    let gateway = Gateway::new(GatewayOptions {
        agent_dir: agent.clone(),
        project_trusted: recorded.get("trusted") == Some(&JsonValue::Bool(true)),
        servers: None,
        env: ConnectionEnv {
            cwd,
            home: base,
            env_overlay,
            client_version: config::version().to_string(),
            log: Some(Arc::new(ServerLog::new(agent.join("mcp.log")))),
            secrets: Some(sink),
            ..ConnectionEnv::default()
        },
        open_url: None,
    });

    for (index, expected) in recorded
        .get("events")
        .unwrap()
        .as_array()
        .unwrap()
        .iter()
        .enumerate()
    {
        let got = run_event(&gateway, expected, &agent, &log_alpha, &secrets);
        let normalized = scenario.normalize(&got);
        assert_eq!(&normalized, expected, "{name} event {index}");
    }
    gateway.close();
}

fn scenario(name: &str) -> &'static JsonValue {
    fixture()
        .get("scenarios")
        .unwrap()
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item.get("name").and_then(JsonValue::as_str) == Some(name))
        .unwrap()
}

#[test]
fn gateway_stdio_and_http_parity() {
    run(scenario("main"));
}

#[test]
fn gateway_project_config_when_trusted() {
    run(scenario("untrusted"));
}

#[test]
fn gateway_unregistered_without_servers() {
    run(scenario("empty"));
}

#[test]
fn gateway_description_names_enabled() {
    let tool = scenario("main")
        .get("events")
        .unwrap()
        .get_index(0)
        .unwrap()
        .get("tool")
        .unwrap();
    let names = server_names_of(tool.get("description").unwrap().as_str().unwrap());
    assert_eq!(names, ["alpha", "beta-srv", "plain", "dies", "missing", "web"]);
}

#[test]
fn gateway_given_servers_skip_files() {
    let tmp = tempdir();
    let file_cfg = json_obj([(
        "mcpServers",
        json_obj([("fromfile", json_obj([("command", JsonValue::from("x"))]))]),
    )]);
    std::fs::write(tmp.path().join("mcp.json"), file_cfg.to_string()).unwrap();

    let entry = ServerEntry {
        name: "given".into(),
        config: json_map([("command", JsonValue::from("x"))]),
        source: "test".into(),
        scope: mcp::config::Scope::Global,
    };
    let gateway = Gateway::new(GatewayOptions {
        agent_dir: tmp.path().to_path_buf(),
        servers: Some(vec![entry]),
        ..GatewayOptions::default()
    });
    let tool = gateway
        .tool()
        .expect("a gateway with a server registers its tool");
    assert_eq!(server_names_of(&tool.description), ["given"]);
}
