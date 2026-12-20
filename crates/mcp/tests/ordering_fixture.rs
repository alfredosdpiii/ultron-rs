//! A server's death against the calls and the tool-list refresh, each order forced, replaying
//! crates/mcp/fixtures/ordering.json (generate-ordering.mjs: the TypeScript gateway over the same
//! scripted transport).

use crate::common::{json_map, json_obj, parse_json, tempdir};
use mcp::config::{Scope, ServerEntry};
use mcp::connection::ConnectionEnv;
use mcp::gateway::{Gateway, GatewayOptions};
use mcp::{Error, Incoming, Sink, Transport};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use ultron_json::{JsonMap, JsonValue};

#[derive(Default)]
struct World {
    restart_fails: bool,
    die_on_list: bool,
    live: Option<Arc<Scripted>>,
}

/// A fake server behind a transport: answers initialize and tools/list; `die` is the close the
/// client sees.
struct Scripted {
    world: Arc<Mutex<World>>,
    sink: Mutex<Option<Sink>>,
    closed: Mutex<bool>,
}

impl Scripted {
    fn die(&self) {
        let sink = {
            let mut closed = self.closed.lock().unwrap();
            if *closed {
                return;
            }
            *closed = true;
            self.sink.lock().unwrap().clone()
        };
        if let Some(sink) = sink {
            sink(Incoming::Closed);
        }
    }

    fn emit(&self, message: JsonValue) {
        if let Some(sink) = self.sink.lock().unwrap().clone() {
            sink(Incoming::Message(message));
        }
    }
}

struct Handle(Arc<Scripted>);

fn init_result(message: &JsonValue) -> JsonValue {
    let version = message
        .get("params")
        .and_then(|params| params.get("protocolVersion"))
        .cloned()
        .unwrap_or(JsonValue::Null);
    let tools_cap = json_obj([("listChanged", JsonValue::Bool(true))]);
    let info = json_obj([
        ("name", JsonValue::from("gw")),
        ("version", JsonValue::from("1")),
    ]);
    json_obj([
        ("protocolVersion", version),
        ("capabilities", json_obj([("tools", tools_cap)])),
        ("serverInfo", info),
    ])
}

fn list_tools_result() -> JsonValue {
    let ping = json_obj([
        ("name", JsonValue::from("ping")),
        ("inputSchema", json_obj([("type", JsonValue::from("object"))])),
    ]);
    json_obj([("tools", JsonValue::Array(vec![ping]))])
}

impl Transport for Handle {
    fn start(&self, sink: Sink) -> Result<(), Error> {
        let mut world = self.0.world.lock().unwrap();
        if world.restart_fails {
            return Err(Error::Other("spawn gw ENOENT".into()));
        }
        *self.0.sink.lock().unwrap() = Some(sink);
        world.live = Some(self.0.clone());
        Ok(())
    }

    fn send(&self, message: &JsonValue) -> Result<(), Error> {
        let Some(id) = message.get("id").cloned() else {
            return Ok(());
        };
        let method = message
            .get("method")
            .and_then(JsonValue::as_str)
            .unwrap_or_default();
        let server = self.0.clone();
        if method == "tools/list" {
            let mut world = self.0.world.lock().unwrap();
            if world.die_on_list {
                world.die_on_list = false;
                std::thread::spawn(move || server.die());
                return Ok(());
            }
        }

        let result = match method {
            "initialize" => init_result(message),
            "tools/list" => list_tools_result(),
            _ => JsonValue::Object(JsonMap::new()),
        };

        std::thread::spawn(move || {
            server.emit(json_obj([
                ("jsonrpc", JsonValue::from("2.0")),
                ("id", id),
                ("result", result),
            ]));
        });
        Ok(())
    }

    fn close(&self) {
        self.0.die();
    }
}

fn fixture() -> JsonValue {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/ordering.json");
    parse_json(&std::fs::read_to_string(path).unwrap())
}

fn wait_until(what: &str, ready: impl Fn() -> bool) {
    let start = Instant::now();
    while !ready() {
        assert!(
            start.elapsed() < Duration::from_secs(120),
            "timed out waiting for {what}"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn refresh_failed(gateway: &Gateway) -> bool {
    gateway
        .status()
        .get("details")
        .and_then(|details| details.get("servers"))
        .and_then(|servers| servers.get_index(0))
        .and_then(|srv| srv.get("error"))
        .and_then(JsonValue::as_str)
        .is_some_and(|err| err.starts_with("Failed to refresh tools"))
}

fn run(name: &str) {
    let data = fixture();
    let recorded = data
        .get("scenarios")
        .unwrap()
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item.get("name").and_then(JsonValue::as_str) == Some(name))
        .unwrap()
        .clone();

    let world: Arc<Mutex<World>> = Arc::default();
    let factory_world = world.clone();
    let dir = tempdir();

    let gateway = Gateway::new(GatewayOptions {
        agent_dir: dir.path().to_path_buf(),
        servers: Some(vec![ServerEntry {
            name: "srv".into(),
            config: json_map([("command", JsonValue::from("gw"))]),
            source: "test".into(),
            scope: Scope::Global,
        }]),
        env: ConnectionEnv {
            cwd: dir.path().to_path_buf(),
            transport: Some(Arc::new(move |_: &ServerEntry| {
                let scripted = Arc::new(Scripted {
                    world: factory_world.clone(),
                    sink: Mutex::new(None),
                    closed: Mutex::new(false),
                });
                Ok(Arc::new(Handle(scripted)) as Arc<dyn Transport>)
            })),
            ..ConnectionEnv::default()
        },
        ..GatewayOptions::default()
    });

    let call = |params: &JsonValue| -> JsonValue {
        let result = gateway.execute(params.as_object().unwrap(), None).unwrap();
        json_obj([
            ("text", JsonValue::from(Gateway::text_of(&result))),
            (
                "details",
                result.get("details").cloned().unwrap_or(JsonValue::Null),
            ),
        ])
    };
    let live = || world.lock().unwrap().live.clone().unwrap();

    for (index, expected) in recorded
        .get("events")
        .unwrap()
        .as_array()
        .unwrap()
        .iter()
        .enumerate()
    {
        let mut got = json_map([("op", expected.get("op").unwrap().clone())]);
        match expected.get("op").unwrap().as_str().unwrap() {
            "call" => {
                let params = expected.get("params").unwrap();
                let result = call(params);

                got.insert("params".into(), params.clone());
                got.insert("text".into(), result.get("text").unwrap().clone());
                got.insert("details".into(), result.get("details").unwrap().clone());
            }

            "restartFails" => world.lock().unwrap().restart_fails = true,

            "die" => live().die(),

            "dieUnseen" => {}

            "changeAndDieOnRefresh" => {
                world.lock().unwrap().die_on_list = true;
                live().emit(json_obj([
                    ("jsonrpc", JsonValue::from("2.0")),
                    ("method", JsonValue::from("notifications/tools/list_changed")),
                ]));
                wait_until("the refresh to fail", || refresh_failed(&gateway));
            }

            other => panic!("unknown op {other}"),
        }
        assert_eq!(&JsonValue::Object(got), expected, "{name} event {index}");
    }
    gateway.close();
}

#[test]
fn death_before_call_reports_restart() {
    run("detected");
}

#[test]
fn unseen_death_reads_cached_tools() {
    run("undetected");
}

#[test]
fn death_during_refresh_keeps_error() {
    run("refresh");
}
