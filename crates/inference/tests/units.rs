//! Unit tests for `rlm.load`, `rlm.infer`, repairs, budgets, delegation, refusals,
//! and cancellation.

use crate::common;

use common::{Scripted, TempDir, json_arr, json_obj, model};
use inference::Inference;
use kernel::{EchoHandler, HostHandler, Signal};
use std::sync::Arc;
use ultron_json::{JsonMap, JsonValue};

fn setup(replies: Vec<JsonValue>) -> (Inference, Arc<Scripted>, TempDir) {
    let dir = TempDir::new("units");
    let transport = Arc::new(Scripted::default());
    *transport.replies.lock().unwrap() = replies;
    let fake = json_obj([
        ("provider", JsonValue::from("fake")),
        ("id", JsonValue::from("frame-model")),
        ("api", JsonValue::from("openai-completions")),
        ("contextWindow", JsonValue::from(32_000u64)),
        ("maxTokens", JsonValue::from(8_192u64)),
    ]);
    let handler = Inference::new(
        Arc::new(EchoHandler),
        model(&fake),
        Some("k".into()),
        transport.clone(),
        dir.path().join("context"),
    );
    (handler, transport, dir)
}

fn reply(text: &str) -> JsonValue {
    json_obj([
        ("text", JsonValue::from(text)),
        (
            "usage",
            json_obj([
                ("input", JsonValue::from(40u64)),
                ("output", JsonValue::from(8u64)),
                ("cacheRead", JsonValue::from(0u64)),
            ]),
        ),
    ])
}

fn call(handler: &Inference, kind: &str, payload: JsonValue) -> Result<JsonValue, String> {
    let JsonValue::Object(payload) = payload else {
        panic!("payload must be an object");
    };
    handler.handle(kind, payload, &Signal::new())
}

fn last_user(transport: &Scripted, index: usize) -> String {
    let bodies = transport.bodies.lock().unwrap();
    let messages = bodies[index].get("messages").and_then(JsonValue::as_array).unwrap();
    messages
        .last()
        .unwrap()
        .get("content")
        .and_then(JsonValue::as_str)
        .unwrap()
        .to_string()
}

#[test]
fn load_registers_and_reopens_by_digest() {
    let (handler, _, dir) = setup(vec![]);
    let hex = "c1c2e0f5a2a9b1b4a5f6e3d7c8b9a0f1e2d3c4b5a6978877665544332211aa00";
    let digest = format!("sha256:{hex}");
    let path = dir
        .path()
        .join("context")
        .join(hex)
        .to_string_lossy()
        .into_owned();

    let first = call(
        &handler,
        "rlm.load",
        json_obj([
            ("digest", JsonValue::from(digest.clone())),
            ("label", JsonValue::from("notes.txt")),
            ("size", JsonValue::from(11u64)),
            ("chars", JsonValue::from(11u64)),
        ]),
    );
    assert_eq!(
        first,
        Ok(json_obj([
            ("path", JsonValue::from(path.clone())),
            ("stored", JsonValue::from(false)),
        ]))
    );
    assert_eq!(
        call(
            &handler,
            "rlm.load",
            json_obj([("digest", JsonValue::from(digest.clone()))]),
        ),
        Err(format!("Unknown context handle {digest}"))
    );

    std::fs::write(&path, "alpha\nbeta\n").unwrap();
    let again = call(
        &handler,
        "rlm.load",
        json_obj([
            ("digest", JsonValue::from(digest.clone())),
            ("label", JsonValue::from("notes.txt")),
            ("size", JsonValue::from(11u64)),
        ]),
    )
    .unwrap();
    assert_eq!(again.get("stored"), Some(&JsonValue::from(true)));

    let reopened = call(
        &handler,
        "rlm.load",
        json_obj([("digest", JsonValue::from(digest))]),
    )
    .unwrap();
    assert_eq!(
        reopened,
        json_obj([
            ("path", JsonValue::from(path)),
            ("stored", JsonValue::from(true)),
            ("label", JsonValue::from("notes.txt")),
            ("size", JsonValue::from(11u64)),
        ])
    );

    let escape = call(
        &handler,
        "rlm.load",
        json_obj([
            ("digest", JsonValue::from("sha256:../../etc/passwd")),
            ("size", JsonValue::from(1u64)),
        ]),
    );
    assert_eq!(escape, Err("digest must be sha256:<64 hex>".to_string()));
}

#[test]
fn frame_sees_only_task_and_views() {
    let (handler, transport, _dir) = setup(vec![reply("2")]);
    let body = "ok\nERROR one\nok\nERROR two\n";
    let observed = call(
        &handler,
        "rlm.infer",
        json_obj([
            ("task", JsonValue::from("Count the ERROR lines.")),
            (
                "context",
                json_arr([json_obj([
                    ("kind", JsonValue::from("text")),
                    ("label", JsonValue::from("app.log[0:26]")),
                    ("text", JsonValue::from(body)),
                ])]),
            ),
            ("contract", json_obj([("type", JsonValue::from("integer"))])),
        ]),
    )
    .unwrap();

    assert_eq!(observed.get("status").and_then(JsonValue::as_str), Some("complete"));
    assert_eq!(observed.get("value"), Some(&JsonValue::from(2u64)));
    assert_eq!(
        observed.get("spent"),
        Some(&json_obj([
            ("calls", JsonValue::from(1u64)),
            ("tokens", JsonValue::from(48u64)),
        ]))
    );

    let bodies = transport.bodies.lock().unwrap();
    assert_eq!(bodies.len(), 1);
    let system = bodies[0]
        .get("messages")
        .and_then(JsonValue::as_array)
        .unwrap()[0]
        .get("content")
        .and_then(JsonValue::as_str)
        .unwrap();
    assert!(system.starts_with("You are an inference frame inside Ultron"));
    assert!(system.ends_with("You have no tools."));
    assert_eq!(bodies[0].get("tools"), None);
    drop(bodies);

    let message = last_user(&transport, 0);
    assert!(message.starts_with("Task:\nCount the ERROR lines.\n\n--- view 1: app.log[0:26] (26 chars) ---\n"));
    assert!(message.contains(body));
}

#[test]
fn no_contract_returns_reply_text() {
    let (handler, _, _dir) = setup(vec![reply("a short answer")]);
    let observed = call(
        &handler,
        "rlm.infer",
        json_obj([
            ("task", JsonValue::from("Say something.")),
            (
                "context",
                json_arr([json_obj([
                    ("kind", JsonValue::from("text")),
                    ("label", JsonValue::from("literal")),
                    ("text", JsonValue::from("x")),
                ])]),
            ),
        ]),
    );
    assert_eq!(
        observed.unwrap().get("value").and_then(JsonValue::as_str),
        Some("a short answer")
    );
}

#[test]
fn task_blankness_uses_js_trim() {
    let (handler, _, _dir) = setup(vec![reply("ran")]);
    let observed = call(
        &handler,
        "rlm.infer",
        json_obj([("task", JsonValue::from("\u{85}"))]),
    );
    assert_eq!(
        observed.unwrap().get("value").and_then(JsonValue::as_str),
        Some("ran")
    );
    assert!(
        call(
            &handler,
            "rlm.infer",
            json_obj([("task", JsonValue::from(" \u{feff} "))]),
        )
        .is_err()
    );
}

#[test]
fn malformed_contract_refused_early() {
    let (handler, transport, _dir) = setup(vec![reply("1")]);
    let refused = call(
        &handler,
        "rlm.infer",
        json_obj([
            ("task", JsonValue::from("t")),
            ("context", json_arr([])),
            ("contract", json_obj([("type", JsonValue::from("banana"))])),
        ]),
    );
    assert_eq!(
        refused,
        Err("Invalid JSON schema at $.contract.type: contains an unknown type".to_string())
    );
    assert!(transport.bodies.lock().unwrap().is_empty());
}

#[test]
fn malformed_reply_reasks_same_chat() {
    let (handler, transport, _dir) = setup(vec![
        reply("I think the answer is {count: 2"),
        reply(r#"{"count": 2}"#),
    ]);
    let contract = json_obj([
        ("type", JsonValue::from("object")),
        (
            "properties",
            json_obj([("count", json_obj([("type", JsonValue::from("integer"))]))]),
        ),
        ("required", json_arr([JsonValue::from("count")])),
        ("additionalProperties", JsonValue::from(false)),
    ]);
    let observed = call(
        &handler,
        "rlm.infer",
        json_obj([
            ("task", JsonValue::from("Count.")),
            ("context", json_arr([])),
            ("contract", contract.clone()),
        ]),
    )
    .unwrap();

    assert_eq!(observed.get("status").and_then(JsonValue::as_str), Some("complete"));
    assert_eq!(
        observed.get("value"),
        Some(&json_obj([("count", JsonValue::from(2u64))]))
    );
    assert_eq!(
        observed.get("spent").and_then(|val| val.get("calls")),
        Some(&JsonValue::from(2u64))
    );
    let expected_reask = format!(
        "Your reply does not satisfy the contract: the reply is not JSON.\n{}",
        format_args!("Reply again with only a JSON value that satisfies this schema: {contract}")
    );
    assert_eq!(last_user(&transport, 1), expected_reask);
    assert_eq!(
        transport.bodies.lock().unwrap()[1]
            .get("messages")
            .and_then(JsonValue::as_array)
            .unwrap()
            .len(),
        4
    );
}

#[test]
fn exhausted_repairs_return_incomplete() {
    let (handler, _, _dir) = setup(vec![reply("not json at all"), reply("not json at all")]);
    let observed = call(
        &handler,
        "rlm.infer",
        json_obj([
            ("task", JsonValue::from("Count.")),
            ("context", json_arr([])),
            ("contract", json_obj([("type", JsonValue::from("integer"))])),
            ("max_repairs", JsonValue::from(1u64)),
            (
                "budget",
                json_obj([
                    ("calls", JsonValue::from(5u64)),
                    ("tokens", JsonValue::from(100_000u64)),
                ]),
            ),
        ]),
    )
    .unwrap();

    assert_eq!(observed.get("status").and_then(JsonValue::as_str), Some("incomplete"));
    assert_eq!(observed.get("reason").and_then(JsonValue::as_str), Some("contract_unmet"));
    assert_eq!(
        observed.get("detail").and_then(JsonValue::as_str),
        Some("no valid answer after 2 attempt(s): the reply is not JSON")
    );
    assert_eq!(
        observed.get("spent"),
        Some(&json_obj([
            ("calls", JsonValue::from(2u64)),
            ("tokens", JsonValue::from(96u64)),
        ]))
    );
    assert_eq!(
        observed.get("remaining"),
        Some(&json_obj([
            ("calls", JsonValue::from(3u64)),
            ("tokens", JsonValue::from(99_904u64)),
            ("depth", JsonValue::from(1u64)),
        ]))
    );
    assert_eq!(
        observed.get("last_outputs"),
        Some(&json_arr([
            JsonValue::from("not json at all"),
            JsonValue::from("not json at all"),
        ]))
    );
    assert!(
        observed
            .get("trace_id")
            .and_then(JsonValue::as_str)
            .unwrap()
            .starts_with("frame-")
    );
}

#[test]
fn call_exhaustion_mid_repair() {
    let (handler, transport, _dir) = setup(vec![reply("nope")]);
    let observed = call(
        &handler,
        "rlm.infer",
        json_obj([
            ("task", JsonValue::from("Count.")),
            ("contract", json_obj([("type", JsonValue::from("integer"))])),
            ("budget", json_obj([("calls", JsonValue::from(1u64))])),
        ]),
    )
    .unwrap();

    assert_eq!(
        observed.get("reason").and_then(JsonValue::as_str),
        Some("budget_exhausted")
    );
    assert_eq!(
        observed.get("remaining").and_then(|val| val.get("calls")),
        Some(&JsonValue::from(0u64))
    );
    assert_eq!(transport.bodies.lock().unwrap().len(), 1);
}

#[test]
fn failure_billing_and_cache_discount() {
    let (handler, _, _dir) = setup(vec![json_obj([("status", JsonValue::from(500u64))])]);
    let failed = call(
        &handler,
        "rlm.infer",
        json_obj([
            ("task", JsonValue::from("This one fails.")),
            ("budget", json_obj([("tokens", JsonValue::from(50_000u64))])),
        ]),
    )
    .unwrap();
    assert_eq!(failed.get("status").and_then(JsonValue::as_str), Some("error"));
    assert!(
        failed
            .get("error")
            .and_then(JsonValue::as_str)
            .unwrap()
            .starts_with("frame run did not complete: failed ("),
        "{failed}"
    );
    assert_eq!(
        failed.get("spent"),
        Some(&json_obj([
            ("calls", JsonValue::from(1u64)),
            ("tokens", JsonValue::from(0u64)),
        ]))
    );
    assert_eq!(
        failed.get("remaining").and_then(|val| val.get("tokens")),
        Some(&JsonValue::from(50_000u64))
    );

    let (handler, _, _dir) = setup(vec![json_obj([
        ("text", JsonValue::from("7")),
        (
            "usage",
            json_obj([
                ("input", JsonValue::from(100u64)),
                ("output", JsonValue::from(10u64)),
                ("cacheRead", JsonValue::from(1_000u64)),
            ]),
        ),
    ])]);
    let worked = call(
        &handler,
        "rlm.infer",
        json_obj([
            ("task", JsonValue::from("This one works.")),
            ("contract", json_obj([("type", JsonValue::from("integer"))])),
        ]),
    )
    .unwrap();
    assert_eq!(worked.get("value"), Some(&JsonValue::from(7u64)));
    assert_eq!(
        worked.get("spent"),
        Some(&json_obj([
            ("calls", JsonValue::from(1u64)),
            ("tokens", JsonValue::from(210u64)),
        ]))
    );
}

#[test]
fn delegates_other_requests_to_inner() {
    let (handler, transport, _dir) = setup(vec![]);
    let echoed = call(
        &handler,
        "bash",
        json_obj([("command", JsonValue::from("true"))]),
    );
    assert_eq!(
        echoed,
        Ok(json_obj([
            ("type", JsonValue::from("bash")),
            ("payload", json_obj([("command", JsonValue::from("true"))])),
        ]))
    );
    assert_eq!(
        call(&handler, "test.fail", json_obj([])),
        Err("refused test.fail".to_string())
    );
    assert!(transport.bodies.lock().unwrap().is_empty());
}

#[test]
fn refuses_unsupported_host_features() {
    let (handler, transport, _dir) = setup(vec![]);
    let deep = call(
        &handler,
        "rlm.infer",
        json_obj([
            ("task", JsonValue::from("t")),
            ("budget", json_obj([("depth", JsonValue::from(2u64))])),
        ]),
    );
    let expected_depth = concat!(
        "budget depth 2 needs frames that run code (the rlm tool), ",
        "which this host does not run yet",
    );
    assert_eq!(deep, Err(expected_depth.to_string()));

    let pattern = call(
        &handler,
        "rlm.infer",
        json_obj([
            ("task", JsonValue::from("t")),
            (
                "contract",
                json_obj([
                    ("type", JsonValue::from("object")),
                    ("unevaluatedProperties", JsonValue::from(false)),
                ]),
            ),
        ]),
    );
    let expected_keyword = concat!(
        "$.contract.unevaluatedProperties: ",
        "this contract keyword is not checked by this host yet",
    );
    assert_eq!(pattern, Err(expected_keyword.to_string()));

    let other = call(
        &handler,
        "rlm.infer",
        json_obj([
            ("task", JsonValue::from("t")),
            ("model", JsonValue::from("other/model")),
        ]),
    )
    .unwrap();
    assert_eq!(
        other.get("error").and_then(JsonValue::as_str),
        Some("Admission refused: model other/model is not available to this host")
    );
    assert_eq!(
        other.get("spent"),
        Some(&json_obj([
            ("calls", JsonValue::from(0u64)),
            ("tokens", JsonValue::from(0u64)),
        ]))
    );
    assert!(transport.bodies.lock().unwrap().is_empty());
}

#[test]
fn aborted_cell_runs_nothing() {
    let (handler, transport, _dir) = setup(vec![reply("unused")]);
    let signal = Signal::new();
    signal.abort("stop");

    let mut payload = JsonMap::new();
    payload.insert("task".into(), JsonValue::from("t"));
    payload.insert(
        "budget".into(),
        json_obj([
            ("calls", JsonValue::from(1u64)),
            ("tokens", JsonValue::from(1_000u64)),
        ]),
    );
    let observed = handler.handle("rlm.infer", payload, &signal).unwrap();
    assert_eq!(
        observed.get("error").and_then(JsonValue::as_str),
        Some("cancelled: the calling cell was aborted")
    );
    assert_eq!(
        observed.get("remaining"),
        Some(&json_obj([
            ("calls", JsonValue::from(1u64)),
            ("tokens", JsonValue::from(1_000u64)),
            ("depth", JsonValue::from(1u64)),
        ]))
    );
    assert_eq!(transport.bodies.lock().unwrap().len(), 0);
}
