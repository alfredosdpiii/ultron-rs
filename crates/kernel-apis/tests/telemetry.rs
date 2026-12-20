//! `telemetry.*` end to end (kernel_apis::telemetry): format-4 session files in a temp store, synced through the
//! module and queried with the payloads telemetry_api.py sends. The projection itself is ultron-telemetry's
//! (crates/telemetry/tests/it.rs).
#![allow(
    clippy::disallowed_methods,
    reason = "tests may use the system temp directory"
)]

#[macro_use]
#[path = "../src/json_macro.rs"]
mod json_macro;

use kernel::Signal;
use kernel_apis::{ApiModule, Request, RootOnly, TelemetryModule};
use session_journal::{Session, SessionRepo, TestClock, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use ultron_json::JsonValue;

static NULL: JsonValue = JsonValue::Null;

trait JsonExt {
    fn at(&self, key: &str) -> &JsonValue;
}

impl JsonExt for JsonValue {
    fn at(&self, key: &str) -> &JsonValue {
        self.get(key).unwrap_or(&NULL)
    }
}

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new() -> std::io::Result<Self> {
        let path = std::env::temp_dir()
            .join(format!("ultron-telemetry-test-{}", jsrt::random::uuid_v4()));
        std::fs::create_dir_all(&path)?;
        Ok(Self { path })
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

const NOW: i64 = 1_800_000_000_000;

fn call(
    module: &TelemetryModule,
    kind: &str,
    payload: JsonValue,
) -> Result<JsonValue, String> {
    let host = RootOnly {
        now: Arc::new(|| 0),
    };
    module.handle(&Request {
        kind,
        payload: payload.as_object().unwrap(),
        lane: "main",
        caller_task: None,
        host: &host,
        signal: &Signal::new(),
    })
}

fn assistant(
    model: &str,
    tokens: i64,
    cost: f64,
    id: &str,
    name: &str,
    arguments: JsonValue,
) -> JsonValue {
    json!({"role": "assistant", "model": model,
           "content": [{"type": "toolCall", "id": id, "name": name, "arguments": arguments}],
           "usage": {"totalTokens": tokens, "cost": {"total": cost}}})
}

fn result(id: &str, name: &str, text: &str, is_error: bool) -> JsonValue {
    json!({"role": "toolResult", "toolCallId": id, "toolName": name,
           "content": [{"type": "text", "text": text}], "isError": is_error})
}

/// A session in `cwd` with a failing `cargo test` and one `git show <sha>` per sha.
fn work(repo: &SessionRepo, cwd: &str, id: &str, model: &str, shas: &[&str]) -> Session {
    let mut session = repo.create(cwd, Some(id), None).unwrap();
    session
        .commit(&[Write::set(
            session_journal::ns::BRANCH_TIP,
            "main",
            JsonValue::Null,
        )])
        .unwrap();
    let mut messages = vec![
        json!({"role": "user", "content": "go"}),
        assistant(
            model,
            100,
            0.5,
            "b1",
            "bash",
            json!({"command": "cargo test -p x"}),
        ),
        result("b1", "bash", "failed\n[exit code 101]", false),
    ];
    for (index, sha) in shas.iter().enumerate() {
        let id = format!("g{index}");
        messages.push(assistant(
            model,
            10,
            0.0,
            &id,
            "bash",
            json!({"command": format!("git show {sha} --stat")}),
        ));
        messages.push(result(&id, "bash", "ok", false));
    }
    for message in messages {
        session.append_message("main", message).unwrap();
    }
    session
}

fn ids(rows: &JsonValue, field: &str) -> Vec<String> {
    let mut ids: Vec<String> = rows
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row.at(field).as_str().unwrap().to_string())
        .collect();
    ids.sort();
    ids
}

#[test]
fn telemetry_syncs_and_freezes_scopes() {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("sessions");
    let repo = SessionRepo::new(&root, TestClock::shared(1_790_000_000_000, 10));
    let mut a = work(&repo, "/w", "a", "m1", &["3f2a9c1d", "9b8e7d6c5a"]);
    let _b = work(&repo, "/w", "b", "m2", &["0123abcd"]);
    let _other = work(&repo, "/x", "x", "m1", &[]);
    let module = TelemetryModule::new(
        vec![root.clone(), root],
        dir.path().join("db/telemetry.sqlite"),
        "/w",
        Arc::new(|| NOW),
    );

    let synced = call(&module, "telemetry.sync", json!({})).unwrap();
    assert_eq!(
        (
            synced.at("scanned"),
            synced.at("ingested"),
            synced.at("skipped")
        ),
        (&json!(2), &json!(2), &json!(0)),
        "this cwd's sessions, one root listed once: {synced}"
    );
    let again = call(&module, "telemetry.sync", json!({"cwd": "all"})).unwrap();
    assert_eq!(
        (again.at("ingested"), again.at("skipped")),
        (&json!(1), &json!(2)),
        "{again}"
    );

    let summary = call(&module, "telemetry.summary", json!({"sync": false})).unwrap();
    assert_eq!(
        (summary.at("sessions"), summary.at("errors")),
        (&json!(2), &json!(2)),
        "{summary}"
    );
    let everywhere = call(
        &module,
        "telemetry.summary",
        json!({"cwd": "all", "sync": false}),
    )
    .unwrap();
    assert_eq!(everywhere.at("sessions").as_i64(), Some(3));

    let sessions = call(&module, "telemetry.sessions", json!({"limit": 1})).unwrap();
    assert_eq!(sessions.at("sessions").as_array().unwrap().len(), 1);

    let patterns = call(&module, "telemetry.patterns", json!({})).unwrap();
    let show = patterns
        .at("patterns")
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p.at("normalized_command").as_str() == Some("git show <hex> --stat"))
        .expect("git show grouped across hashes and sessions");
    assert_eq!(
        (show.at("count"), show.at("tool_name")),
        (&json!(3), &json!("bash"))
    );
    let rare = call(&module, "telemetry.patterns", json!({"min_count": 4})).unwrap();
    assert_eq!(rare.at("patterns"), &json!([]));

    let failed = call(
        &module,
        "telemetry.actions",
        json!({"failed": true, "tool": "bash"}),
    )
    .unwrap();
    assert_eq!(ids(failed.at("actions"), "id"), ["a:b1", "b:b1"]);
    let searched =
        call(&module, "telemetry.actions", json!({"search": "0123abcd"})).unwrap();
    assert_eq!(ids(searched.at("actions"), "id"), ["b:g0"]);
    let one = call(&module, "telemetry.action", json!({"id": "a:b1"})).unwrap();
    assert_eq!(
        (
            one.at("action").at("exit_code"),
            one.at("action").at("status")
        ),
        (&json!(101), &json!("error"))
    );
    assert_eq!(
        call(&module, "telemetry.action", json!({"id": "a:none"}))
            .unwrap()
            .at("action"),
        &JsonValue::Null
    );
    let timeline = call(
        &module,
        "telemetry.timeline",
        json!({"session_id": "a", "limit": 2}),
    )
    .unwrap();
    assert_eq!(ids(timeline.at("actions"), "id"), ["a:b1", "a:g0"]);

    let cost = call(&module, "telemetry.cost", json!({"by": "model"})).unwrap();
    let mut models: Vec<(String, i64)> = cost
        .at("rows")
        .as_array()
        .unwrap()
        .iter()
        .map(|r| {
            (
                r.at("key").as_str().unwrap().to_string(),
                r.at("total_tokens").as_i64().unwrap(),
            )
        })
        .collect();
    models.sort();
    assert_eq!(models, [("m1".to_string(), 120), ("m2".to_string(), 110)]);
    let by_session = call(
        &module,
        "telemetry.cost",
        json!({"by": "session", "cwd": "/x"}),
    )
    .unwrap();
    assert_eq!(
        (by_session.at("group_by"), by_session.at("total_tokens")),
        (&json!("session"), &json!(100))
    );
    assert!(call(&module, "telemetry.cost", json!({"by": "tool"})).is_err());

    let frozen =
        call(&module, "telemetry.scope_freeze", json!({"name": "before"})).unwrap();
    assert_eq!(
        (frozen.at("session_ids"), frozen.at("cwd")),
        (&json!(["a", "b"]), &json!("/w"))
    );
    assert!(
        call(&module, "telemetry.scope_freeze", json!({"name": "before"})).is_err(),
        "a name freezes once"
    );
    let scoped = json!({"scope": "before", "cwd": "all"});
    let before = call(&module, "telemetry.summary", scoped.clone()).unwrap();
    session_append(&mut a);
    let _later = work(&repo, "/w", "z", "m1", &["3f2a9c1d"]);
    assert_eq!(
        call(&module, "telemetry.summary", scoped).unwrap(),
        before,
        "a frozen scope is unchanged by later work"
    );
    let now = call(&module, "telemetry.summary", json!({"sync": false})).unwrap();
    assert_eq!(
        now.at("sessions").as_i64(),
        Some(3),
        "the default query synced the new session: {now}"
    );

    let listed = call(&module, "telemetry.scope_list", json!({})).unwrap();
    assert_eq!(ids(listed.at("scopes"), "name"), ["before"]);
    let shown = call(&module, "telemetry.scope_show", json!({"name": "before"})).unwrap();
    assert_eq!(shown.at("scope").at("name").as_str(), Some("before"));
    assert_eq!(
        call(&module, "telemetry.scope_delete", json!({"name": "before"})).unwrap(),
        json!({"deleted": true})
    );
    assert_eq!(
        call(&module, "telemetry.scope_delete", json!({"name": "before"})).unwrap(),
        json!({"deleted": false})
    );
    assert_eq!(
        call(&module, "telemetry.scope_show", json!({"name": "before"})).unwrap(),
        json!({"scope": null})
    );
}

fn session_append(session: &mut Session) {
    for message in [
        assistant(
            "m2",
            7,
            1.0,
            "n1",
            "bash",
            json!({"command": "git show 3f2a9c1d --stat"}),
        ),
        result("n1", "bash", "[exit code 1]", false),
    ] {
        session.append_message("main", message).unwrap();
    }
}

#[test]
fn kernel_apis_telemetry_checks_payloads() {
    let dir = TempDir::new().unwrap();
    let module = TelemetryModule::new(
        Vec::new(),
        dir.path().join("t.sqlite"),
        "/w",
        Arc::new(|| NOW),
    );
    for (kind, payload, error) in [
        (
            "telemetry.summary",
            json!({"cwd": "rel"}),
            "telemetry cwd must be an absolute path or \"all\"",
        ),
        (
            "telemetry.summary",
            json!({"days": 0}),
            "telemetry days must be a positive number",
        ),
        (
            "telemetry.summary",
            json!({"sync": "yes"}),
            "telemetry sync must be True or False",
        ),
        (
            "telemetry.actions",
            json!({"limit": 0}),
            "telemetry limit must be an integer of at least 1",
        ),
        ("telemetry.action", json!({}), "telemetry id is required"),
        (
            "telemetry.timeline",
            json!({"session_id": ""}),
            "telemetry session_id must be a nonempty string",
        ),
        (
            "telemetry.summary",
            json!({"scope": "missing"}),
            "No scope missing",
        ),
        (
            "telemetry.summary",
            json!({"bogus": 1}),
            "Unknown payload field: bogus",
        ),
        (
            "telemetry.nope",
            json!({}),
            "Ultron RLM host request is not wired: telemetry.nope",
        ),
    ] {
        assert_eq!(call(&module, kind, payload).unwrap_err(), error, "{kind}");
    }
}
