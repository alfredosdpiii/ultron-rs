//! `sessions.*` payload checks (kernel_apis::sessions): scope, limits, the span/session forms of `read`, and the
//! cancelled-request stop. The search itself is session_journal's (crates/session-journal/tests/search.rs). New in
//! Rust: literal expectations.

use crate::common::JsonExt;
use kernel::Signal;
use kernel_apis::{ApiModule, Request, RootOnly, SessionsModule};
use session_journal::{SessionRepo, TestClock, Write};
use std::sync::Arc;
use ultron_json::JsonValue;

fn call(
    module: &SessionsModule,
    kind: &str,
    payload: JsonValue,
    signal: &Signal,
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
        signal,
    })
}

#[test]
fn sessions_checks_payloads_and_cwd() {
    let dir = crate::common::tempdir().unwrap();
    let repo = SessionRepo::new(dir.path(), TestClock::shared(1_790_000_000_000, 1));
    for (cwd, id) in [("/w", "here"), ("/x", "there")] {
        let mut session = repo.create(cwd, Some(id), None).unwrap();
        session
            .commit(&[Write::set(
                session_journal::ns::BRANCH_TIP,
                "main",
                JsonValue::Null,
            )])
            .unwrap();
        session
            .append_message("main", json!({"role": "user", "content": "a needle"}))
            .unwrap();
    }
    // Now: 10 days after the epoch; the files are newer, so `days=1` keeps them.
    let module = SessionsModule::new(
        vec![dir.path().to_path_buf(), dir.path().to_path_buf()],
        "here",
        "/w",
        Arc::new(|| 864_000_000),
    );
    let signal = Signal::new();
    let ids = |reply: &JsonValue, key: &str, field: &str| -> Vec<String> {
        reply
            .at(key)
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row.at(field).as_str().unwrap().to_string())
            .collect()
    };
    let listed = call(&module, "sessions.list", json!({}), &signal).unwrap();
    assert_eq!(
        ids(&listed, "sessions", "id"),
        ["here"],
        "one root listed once"
    );
    assert_eq!(
        listed.at("sessions").idx(0).at("current").as_bool(),
        Some(true)
    );
    assert_eq!(
        listed.at("sessions").idx(0).at("first_message").as_str(),
        Some("a needle")
    );
    let all = call(
        &module,
        "sessions.list",
        json!({"cwd": "all", "days": 1, "limit": 1}),
        &signal,
    )
    .unwrap();
    assert_eq!(all.at("sessions").as_array().unwrap().len(), 1);
    let found = call(
        &module,
        "sessions.search",
        json!({"terms": ["NEEDLE"], "cwd": "/x"}),
        &signal,
    )
    .unwrap();
    assert_eq!(ids(&found, "hits", "session"), ["there"]);
    let span = found
        .at("hits")
        .idx(0)
        .at("span")
        .as_str()
        .unwrap()
        .to_string();
    let read = call(&module, "sessions.read", json!({"span": span}), &signal).unwrap();
    assert_eq!(
        (
            read.at("span").as_str(),
            read.at("session").at("current").as_bool()
        ),
        (Some(span.as_str()), Some(false))
    );
    let mine = call(&module, "sessions.read", json!({}), &signal).unwrap();
    assert_eq!(mine.at("session").at("id").as_str(), Some("here"));

    for (kind, payload, error) in [
        (
            "sessions.list",
            json!({"cwd": "rel"}),
            "sessions cwd must be an absolute path or \"all\"",
        ),
        (
            "sessions.list",
            json!({"days": 0}),
            "sessions days must be a positive number",
        ),
        (
            "sessions.list",
            json!({"limit": 0}),
            "sessions limit must be an integer of at least 1",
        ),
        (
            "sessions.list",
            json!({"bogus": 1}),
            "Unknown payload field: bogus",
        ),
        (
            "sessions.search",
            json!({}),
            "sessions.search takes a pattern or terms",
        ),
        (
            "sessions.search",
            json!({"terms": "x"}),
            "sessions terms must be a list of strings",
        ),
        (
            "sessions.search",
            json!({"pattern": "x", "branch": ""}),
            "sessions branch must be a lane name or \"all\"",
        ),
        (
            "sessions.read",
            json!({"span": "session://here", "session": "here"}),
            "sessions.read takes a span or session/from_entry/to_entry, not both",
        ),
        (
            "sessions.read",
            json!({"branch": "all"}),
            "sessions.read reads one branch: a lane name, not \"all\"",
        ),
        (
            "sessions.nope",
            json!({}),
            "Ultron RLM host request is not wired: sessions.nope",
        ),
    ] {
        assert_eq!(
            call(&module, kind, payload.clone(), &signal),
            Err(error.to_string()),
            "{kind} {payload}"
        );
    }

    let bounded =
        SessionsModule::new(vec![dir.path().to_path_buf()], "here", "/w", Arc::new(|| 0))
            .with_max_bytes(1);
    let listed = call(&bounded, "sessions.list", json!({}), &signal).unwrap();
    assert_eq!(
        (
            listed.at("sessions").idx(0).at("id"),
            listed.at("sessions").idx(0).at("first_message")
        ),
        (&json!("here"), &JsonValue::Null),
        "a session over the bound is listed from its header"
    );
    let skipped = call(
        &bounded,
        "sessions.search",
        json!({"terms": ["needle"]}),
        &signal,
    )
    .unwrap();
    assert_eq!(skipped.at("hits"), &json!([]));
    assert!(
        skipped
            .at("errors")
            .idx(0)
            .as_str()
            .unwrap()
            .starts_with("here: skipped, "),
        "{skipped}"
    );

    signal.abort("cell ended");
    let stopped = call(
        &module,
        "sessions.search",
        json!({"pattern": "needle"}),
        &signal,
    )
    .unwrap();
    assert_eq!(
        (
            stopped.at("searched").as_u64(),
            stopped.at("truncated").as_bool()
        ),
        (Some(0), Some(true))
    );
}
