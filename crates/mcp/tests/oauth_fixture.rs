//! Replays crates/mcp/fixtures/oauth.json, recorded from the TypeScript MCP extension by
//! generate-oauth.mjs against fixtures/fake_oauth_server.py.

use crate::common::{http_get_text, http_post_json, json_map, json_obj, parse_json, python, tempdir};
use mcp::CancelToken;
use mcp::connection::ConnectionEnv;
use mcp::gateway::{CommandUi, Gateway, GatewayOptions};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use ultron_json::JsonValue;

const GUARD: Duration = Duration::from_secs(120);

fn wait_until(what: &str, ready: impl Fn() -> bool) {
    let start = Instant::now();
    while !ready() {
        assert!(start.elapsed() < GUARD, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

struct Server(Child, String);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn start_server() -> Server {
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/fake_oauth_server.py");
    let mut child = Command::new(python())
        .arg(script)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    Server(child, line.trim().to_string())
}

/// The client of the test: no dialogs; a redirect-URL prompt stays open until the browser's
/// callback ends it.
#[derive(Default)]
struct Ui {
    notices: Mutex<Vec<JsonValue>>,
    prompts: Mutex<Vec<JsonValue>>,
}

impl CommandUi for Ui {
    fn has_ui(&self) -> bool {
        false
    }

    fn notify(&self, message: &str, level: &str) {
        self.notices.lock().unwrap().push(json_obj([
            ("message", JsonValue::from(message)),
            ("level", JsonValue::from(level)),
        ]));
    }

    fn select(&self, _: &str, _: &[String]) -> Option<String> {
        None
    }

    fn input(&self, title: &str, placeholder: &str, cancel: &CancelToken) -> Option<String> {
        self.prompts.lock().unwrap().push(json_obj([
            ("title", JsonValue::from(title)),
            ("placeholder", JsonValue::from(placeholder)),
        ]));
        wait_until("the sign-in prompt to close", || cancel.is_cancelled());
        None
    }
}

fn take(list: &Mutex<Vec<JsonValue>>) -> JsonValue {
    JsonValue::Array(std::mem::take(&mut *list.lock().unwrap()))
}

/// Replaces `<prefix><digits>` with `<prefix><PORT>` (the server's) or `<prefix><CB>` (a
/// callback's).
fn ports(text: &str, prefix: &str, port: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(offset) = rest.find(prefix) {
        out.push_str(&rest[..offset + prefix.len()]);
        rest = &rest[offset + prefix.len()..];
        let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
        if digits.is_empty() {
            continue;
        }
        out.push_str(if digits == port { "<PORT>" } else { "<CB>" });
        rest = &rest[digits.len()..];
    }
    out.push_str(rest);
    out
}

/// Replaces the value after `prefix` (characters of `class`) with `placeholder`.
fn value_after(text: &str, prefix: &str, class: fn(char) -> bool, placeholder: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(offset) = rest.find(prefix) {
        out.push_str(&rest[..offset + prefix.len()]);
        rest = &rest[offset + prefix.len()..];
        let len: usize = rest
            .chars()
            .take_while(|ch| class(*ch))
            .map(char::len_utf8)
            .sum();
        if len > 0 {
            out.push_str(placeholder);
            rest = &rest[len..];
        }
    }
    out.push_str(rest);
    out
}

fn normalize(value: &JsonValue, agent: &Path, port: &str) -> JsonValue {
    let text = value
        .to_string()
        .replace(&agent.display().to_string(), "<AGENT>");
    let text = ports(&ports(&text, "127.0.0.1:", port), "127.0.0.1%3A", port);
    let b64 = |ch: char| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_';
    let text = value_after(&text, "code_challenge=", b64, "<CHALLENGE>");
    let text = value_after(&text, "state=", |ch| ch.is_ascii_hexdigit(), "<STATE>");
    let text = value_after(&text, "\"codeVerifier\":\"", b64, "<VERIFIER>");
    let text = value_after(
        &text,
        "\"oauthState\":\"",
        |ch| ch.is_ascii_hexdigit(),
        "<STATE>",
    );
    let text = value_after(
        &text,
        "\"tokensExpireAt\":",
        |ch| ch.is_ascii_digit(),
        "\"<EXPIRES>\"",
    );
    parse_json(&text)
}

fn notice_obj(message: &str, level: &str) -> JsonValue {
    json_obj([
        ("message", JsonValue::from(message)),
        ("level", JsonValue::from(level)),
    ])
}

fn collect_start_notices(gateway: &Arc<Gateway>) -> Vec<JsonValue> {
    let (sink, notified) = std::sync::mpsc::channel();
    let mut notices: Vec<JsonValue> = gateway
        .start(Some(Arc::new(move |message: &str, level: &str| {
            let _ = sink.send(notice_obj(message, level));
        })))
        .into_iter()
        .map(|(message, level)| notice_obj(&message, &level))
        .collect();

    loop {
        let notice = notified
            .recv_timeout(GUARD)
            .expect("timed out waiting for the eager server's sign-in notice");
        let signed = notice
            .get("message")
            .and_then(JsonValue::as_str)
            .is_some_and(|msg| msg.contains("eager-issues"));
        notices.push(notice);
        if signed {
            break;
        }
    }
    notices.extend(notified.try_iter());
    notices
}

#[test]
fn oauth_sign_in_refresh_and_logout() {
    let fixture = parse_json(
        &std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/oauth.json"))
            .unwrap(),
    );
    let server = start_server();
    let origin = format!("http://127.0.0.1:{}", server.1);
    let tmp = tempdir();
    let base = std::fs::canonicalize(tmp.path()).unwrap();
    let (agent, cwd): (PathBuf, PathBuf) = (base.join("agent"), base.join("project"));
    std::fs::create_dir_all(&agent).unwrap();
    std::fs::create_dir_all(&cwd).unwrap();

    let config = fixture
        .get("config")
        .unwrap()
        .to_string()
        .replace("<ORIGIN>", &origin);
    std::fs::write(agent.join("mcp.json"), config).unwrap();

    let provider_token = Arc::new(Mutex::new("prov-1".to_string()));
    let token = provider_token.clone();
    let opened: Arc<Mutex<Vec<JsonValue>>> = Arc::default();
    let opened_by = opened.clone();

    let gateway = Gateway::new(GatewayOptions {
        agent_dir: agent.clone(),
        project_trusted: false,
        servers: None,
        env: ConnectionEnv {
            cwd,
            home: base,
            client_version: config::version().to_string(),
            provider_token: Some(Arc::new(move |provider: &str| {
                (provider == "fakeprov").then(|| token.lock().unwrap().clone())
            })),
            ..ConnectionEnv::default()
        },
        open_url: Some(Arc::new(move |url: &str| {
            opened_by.lock().unwrap().push(JsonValue::from(url));
            let url = url.to_string();
            std::thread::spawn(move || {
                let _ = http_get_text(&url);
            });
        })),
    });

    let ui = Ui::default();
    for (index, expected) in fixture
        .get("events")
        .unwrap()
        .as_array()
        .unwrap()
        .iter()
        .enumerate()
    {
        let mut got = json_map([("op", expected.get("op").unwrap().clone())]);
        for key in ["params", "args", "token"] {
            if let Some(value) = expected.get(key) {
                got.insert(key.into(), value.clone());
            }
        }
        match expected.get("op").unwrap().as_str().unwrap() {
            "start" => {
                got.insert("notices".into(), JsonValue::Array(collect_start_notices(&gateway)));
            }
            "call" => {
                let result = gateway
                    .execute(expected.get("params").unwrap().as_object().unwrap(), None)
                    .unwrap();
                got.insert("text".into(), JsonValue::from(Gateway::text_of(&result)));
                got.insert("details".into(), result.get("details").unwrap().clone());
            }
            "command" => {
                gateway.run_command(expected.get("args").unwrap().as_str().unwrap(), &ui);
                got.insert("notices".into(), take(&ui.notices));
                got.insert("prompts".into(), take(&ui.prompts));
                got.insert("opened".into(), take(&opened));
            }
            "authFile" => {
                let path = agent.join("mcp-auth.json");
                let content = std::fs::read_to_string(&path)
                    .map_or(JsonValue::Null, |text| parse_json(&text));
                got.insert("content".into(), content);
            }
            "expire" => {
                http_post_json(&format!("{origin}/__expire"), "{}").unwrap();
            }
            "providerToken" => {
                *provider_token.lock().unwrap() =
                    expected.get("token").unwrap().as_str().unwrap().into();
            }
            "serverLog" => {
                let body = http_get_text(&format!("{origin}/__log")).unwrap();
                got.insert("log".into(), parse_json(&body));
            }
            "shutdown" => gateway.close(),
            other => panic!("unknown op {other}"),
        }

        let got = normalize(&JsonValue::Object(got), &agent, &server.1);
        assert_eq!(&got, expected, "event {index}");
        assert_eq!(got.to_string(), expected.to_string(), "event {index}");
    }

    use std::os::unix::fs::PermissionsExt;
    let mode = std::fs::metadata(agent.join("mcp-auth.json"))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600);
}
