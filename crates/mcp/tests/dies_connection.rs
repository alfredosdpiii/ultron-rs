//! Decision rows 351/411/495 (`describe dies_x` answered `tool_not_found` once, never reproduced):
//! the orderings that could reach it, made deterministic. A server that exits before answering
//! `initialize` must report `connect_failed` (the text recorded from TypeScript in
//! fixtures/gateway.json, main scenario event 17) whether the describe comes first, after a failed
//! connect, while another call lists every server, after `start`, or from many threads at once.

use crate::common::{json_map, json_obj, python, tempdir};
use mcp::connection::ConnectionEnv;
use mcp::gateway::{Gateway, GatewayOptions};
use std::path::Path;
use std::sync::Arc;
use ultron_json::{JsonMap, JsonValue};

const EXPECTED: &str = concat!(
    "MCP server \"dies\" could not be connected: ",
    "MCP server \"dies\" failed to connect: MCP connection closed\nfatal: cannot start",
);

fn build_gateway(root: &Path) -> Arc<Gateway> {
    let agent = root.join("agent");
    let cwd = root.join("project");
    std::fs::create_dir_all(&agent).unwrap();
    std::fs::create_dir_all(&cwd).unwrap();

    let server = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/fake_gateway_server.py");
    let stdio = |variant: &str| {
        json_obj([
            ("command", JsonValue::from(python())),
            (
                "args",
                JsonValue::Array(vec![
                    JsonValue::from(server.display().to_string()),
                    JsonValue::from(variant),
                    JsonValue::from("-"),
                ]),
            ),
        ])
    };
    let config = json_obj([(
        "mcpServers",
        json_obj([
            ("dies", stdio("dies")),
            ("beta-srv", stdio("beta")),
            ("plain", stdio("plain")),
        ]),
    )]);
    std::fs::write(agent.join("mcp.json"), config.to_string()).unwrap();

    Gateway::new(GatewayOptions {
        agent_dir: agent,
        project_trusted: false,
        servers: None,
        env: ConnectionEnv {
            cwd,
            home: root.to_path_buf(),
            client_version: config::version().to_string(),
            ..ConnectionEnv::default()
        },
        open_url: None,
    })
}

fn describe(gateway: &Gateway) -> JsonValue {
    let params = json_map([("describe", JsonValue::from("dies_x"))]);
    gateway.execute(&params, None).unwrap()
}

fn assert_connect_failed(result: &JsonValue, when: &str) {
    assert_eq!(
        result.get("details"),
        Some(&json_obj([
            ("server", JsonValue::from("dies")),
            ("error", JsonValue::from("connect_failed")),
        ])),
        "{when}: {result}"
    );
    let text = result
        .get("content")
        .and_then(|list| list.get_index(0))
        .and_then(|item| item.get("text"))
        .and_then(JsonValue::as_str);
    assert_eq!(text, Some(EXPECTED), "{when}");
}

#[test]
fn dies_reports_connect_failed() {
    let tmp = tempdir();
    let gateway = build_gateway(tmp.path());
    assert_connect_failed(&describe(&gateway), "first");
    assert_connect_failed(&describe(&gateway), "again");
    gateway.close();
}

#[test]
fn dies_during_server_listing() {
    let tmp = tempdir();
    let gateway = build_gateway(tmp.path());
    std::thread::scope(|scope| {
        let listing = scope.spawn(|| gateway.execute(&JsonMap::new(), None).unwrap());
        let described = describe(&gateway);
        listing.join().unwrap();
        assert_connect_failed(&described, "during a listing");
    });
    gateway.start(None);
    gateway.settle();
    assert_connect_failed(&describe(&gateway), "after start");
    gateway.close();
}

#[test]
fn dies_concurrent_describes() {
    let tmp = tempdir();
    let gateway = build_gateway(tmp.path());
    let results: Vec<JsonValue> = std::thread::scope(|scope| {
        let workers: Vec<_> = (0..12).map(|_| scope.spawn(|| describe(&gateway))).collect();
        workers
            .into_iter()
            .map(|worker| worker.join().unwrap())
            .collect()
    });
    for (index, result) in results.iter().enumerate() {
        assert_connect_failed(result, &format!("thread {index}"));
    }
    gateway.close();
}
