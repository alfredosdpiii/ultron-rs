//! `telemetry` end to end: real format-4 session files synced into a store and queried.
#![allow(clippy::disallowed_methods, reason = "tests may use the system temp directory")]

use serde_json::{Value, json};
use session_journal::{Session, SessionRepo, TestClock, Write};
use std::path::PathBuf;
use telemetry::query::{self, CostGroupBy, QueryFilter};
use telemetry::{export_atel, open, sync};

fn assistant(model: &str, tokens: i64, cost: f64, calls: Value) -> Value {
    let mut content = vec![json!({"type": "text", "text": "working"})];
    content.extend(calls.as_array().cloned().unwrap_or_default());
    json!({"role": "assistant", "model": model, "content": content,
           "usage": {"totalTokens": tokens, "cost": {"total": cost}}})
}

fn call(id: &str, name: &str, arguments: Value) -> Value {
    json!({"type": "toolCall", "id": id, "name": name, "arguments": arguments})
}

fn result(id: &str, name: &str, text: &str, is_error: bool) -> Value {
    json!({"role": "toolResult", "toolCallId": id, "toolName": name,
           "content": [{"type": "text", "text": text}], "isError": is_error})
}

const CELL: &str = "out = await bash('''git status --short''')
r = await mcp.call(\"exa_search\", query=\"x\")
h = await rlm.spawn(\"Review the diff\", name=\"r\")
await edit(path=\"/home/bryan/p/a.rs\", old_str=\"a\", new_str=\"b\")
await write(\"/home/bryan/p/b.rs\", \"x\")";

struct Store {
    dir: tempfile::TempDir,
    repo: SessionRepo,
    roots: Vec<PathBuf>,
}

impl Store {
    fn new() -> Store {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("sessions");
        let repo = SessionRepo::new(&root, TestClock::shared(1_790_000_000_000, 10));
        Store {
            roots: vec![root],
            repo,
            dir,
        }
    }

    fn db(&self) -> rusqlite::Connection {
        open(&self.dir.path().join("t/telemetry.sqlite")).unwrap()
    }
}

fn append(session: &mut Session, messages: &[Value]) {
    for message in messages {
        session.append_message("main", message.clone()).unwrap();
    }
}

/// A session with a failing bash call, a failing `rlm` cell, a `git show` per sha, and a call left pending.
fn work(store: &Store, id: &str, model: &str, shas: &[&str]) -> Session {
    let mut session = store.repo.create("/w", Some(id), None).unwrap();
    session
        .commit(&[Write::set("ultron.branch.tip", "main", Value::Null)])
        .unwrap();
    append(
        &mut session,
        &[
            json!({"role": "user", "content": "go"}),
            assistant(
                model,
                100,
                0.5,
                json!([call("b1", "bash", json!({"command": "cargo test -p x"}))]),
            ),
            result("b1", "bash", "failed\n[exit code 101]", false),
            assistant(model, 50, 0.25, json!([call("r1", "rlm", json!({"code": CELL}))])),
            result("r1", "rlm", "boom", true),
        ],
    );
    for (index, sha) in shas.iter().enumerate() {
        let call_id = format!("g{index}");
        let command = json!({"command": format!("git show {sha} --stat")});
        append(
            &mut session,
            &[
                assistant(model, 10, 0.0, json!([call(&call_id, "bash", command)])),
                result(&call_id, "bash", "ok", false),
            ],
        );
    }
    append(
        &mut session,
        &[assistant(
            model,
            1,
            0.0,
            json!([call("p1", "read", json!({"path": "/w/README.md"}))]),
        )],
    );
    session
}

const NOW: i64 = 1_800_000_000_000;

#[test]
fn telemetry_sync_is_incremental_and_reingests_an_appended_file() {
    let store = Store::new();
    let mut a = work(&store, "a", "m1", &["3f2a9c1d"]);
    let mut db = store.db();
    let first = sync(&mut db, &store.roots, None, None, NOW).unwrap();
    assert_eq!((first.scanned, first.ingested, first.skipped), (1, 1, 0), "{first:?}");
    let second = sync(&mut db, &store.roots, None, None, NOW).unwrap();
    assert_eq!(
        (second.scanned, second.ingested, second.skipped),
        (1, 0, 1),
        "unchanged file skipped"
    );

    let before = query::actions(&db, &QueryFilter::default()).unwrap().len();
    append(&mut a, &[result("p1", "read", "readme", false)]);
    let third = sync(&mut db, &store.roots, None, None, NOW).unwrap();
    assert_eq!((third.ingested, third.skipped), (1, 0), "appended file re-ingested");
    let after = query::actions(&db, &QueryFilter::default()).unwrap();
    assert_eq!(after.len(), before, "re-ingest replaces rows, never duplicates them");
    let read = query::action(&db, "a:p1").unwrap().unwrap();
    assert_eq!(read.status, "ok", "the pending call is now paired");
    let files: i64 = db
        .query_row("SELECT COUNT(*) FROM ingested_files", [], |row| row.get(0))
        .unwrap();
    assert_eq!(files, 1);
}

#[test]
fn telemetry_pairs_calls_with_results_and_reads_exit_codes() {
    let store = Store::new();
    let _a = work(&store, "a", "m1", &[]);
    let mut db = store.db();
    sync(&mut db, &store.roots, None, None, NOW).unwrap();

    let bash = query::action(&db, "a:b1").unwrap().unwrap();
    assert_eq!(bash.status, "error", "a nonzero exit code fails the call");
    assert_eq!(bash.exit_code, Some(101));
    assert_eq!(
        bash.duration_ms,
        Some(20),
        "result minus call timestamp: one commit, two 10 ms clock reads, apart"
    );
    assert_eq!(bash.command.as_deref(), Some("cargo test -p x"));
    assert_eq!(bash.normalized_command.as_deref(), Some("cargo test -p x"));
    assert!(bash.span.starts_with("session://a#"), "{}", bash.span);

    let rlm = query::action(&db, "a:r1").unwrap().unwrap();
    assert_eq!(
        (rlm.status.as_str(), rlm.exit_code),
        ("error", None),
        "isError fails the call"
    );
    assert_eq!(rlm.error_text.as_deref(), Some("boom"));

    let pending = query::action(&db, "a:p1").unwrap().unwrap();
    assert_eq!((pending.status.as_str(), pending.duration_ms), ("pending", None));

    let sessions = query::sessions(&db, &QueryFilter::default()).unwrap();
    assert_eq!(sessions.len(), 1);
    let s = &sessions[0];
    assert_eq!((s.action_count, s.error_count, s.total_tokens), (3, 2, 151));
    assert_eq!(s.model.as_deref(), Some("m1"));
}

#[test]
fn telemetry_extracts_rlm_operations_and_groups_patterns() {
    let store = Store::new();
    let _a = work(&store, "a", "m1", &["3f2a9c1d", "9b8e7d6c5a"]);
    let _b = work(&store, "b", "m1", &["0123abcd"]);
    let mut db = store.db();
    sync(&mut db, &store.roots, None, None, NOW).unwrap();

    let ops: Vec<(String, Option<String>, Option<String>, String)> = query::timeline(&db, "a", None)
        .unwrap()
        .into_iter()
        .filter(|a| a.kind == "rlm_op")
        .map(|a| (a.tool_name, a.command, a.parent_action_id, a.status))
        .collect();
    let expected: Vec<(String, Option<String>, Option<String>, String)> = [
        ("bash", "git status --short"),
        ("mcp.call", "exa_search"),
        ("rlm.spawn", "Review the diff"),
        ("edit", "/home/bryan/p/a.rs"),
        ("write", "/home/bryan/p/b.rs"),
    ]
    .into_iter()
    .map(|(tool, command)| (tool.into(), Some(command.into()), Some("a:r1".into()), "error".into()))
    .collect();
    assert_eq!(ops, expected, "operations inherit the cell's status");

    let patterns = query::patterns(&db, &QueryFilter::default(), 2).unwrap();
    let show = patterns
        .iter()
        .find(|p| p.normalized_command == "git show <hex> --stat")
        .expect("git show grouped across hashes and sessions");
    assert_eq!((show.tool_name.as_str(), show.count, show.error_count), ("bash", 3, 0));
    assert_eq!(patterns[0].count, 3, "most frequent first");
    let edit = patterns.iter().find(|p| p.tool_name == "edit").unwrap();
    assert_eq!((edit.normalized_command.as_str(), edit.count), ("~/p/a.rs", 2));
    assert!(query::patterns(&db, &QueryFilter::default(), 4).unwrap().is_empty());

    let failed = query::actions(
        &db,
        &QueryFilter {
            failed_only: true,
            kind: Some("tool".into()),
            session_id: Some("b".into()),
            ..QueryFilter::default()
        },
    )
    .unwrap();
    let mut failed_ids: Vec<&str> = failed.iter().map(|a| a.id.as_str()).collect();
    failed_ids.sort_unstable();
    assert_eq!(failed_ids, ["b:b1", "b:r1"]);
    let searched = query::actions(
        &db,
        &QueryFilter {
            search: Some("exa_search".into()),
            tool: Some("mcp.call".into()),
            ..QueryFilter::default()
        },
    )
    .unwrap();
    assert_eq!(searched.len(), 2);
}

#[test]
fn telemetry_frozen_scope_never_changes_after_more_work() {
    let store = Store::new();
    let mut a = work(&store, "a", "m1", &["3f2a9c1d"]);
    let mut db = store.db();
    sync(&mut db, &store.roots, None, None, NOW).unwrap();
    let scope = query::scope_freeze(&db, "before", Some("/w"), NOW).unwrap();
    assert_eq!(scope.session_ids, ["a"]);
    assert!(
        query::scope_freeze(&db, "before", None, NOW).is_err(),
        "a name freezes once"
    );

    let filter = QueryFilter {
        scope: Some("before".into()),
        ..QueryFilter::default()
    };
    let snapshot = |db: &rusqlite::Connection| {
        (
            query::summary(db, &filter).unwrap(),
            query::sessions(db, &filter).unwrap(),
            query::actions(db, &filter).unwrap(),
            query::patterns(db, &filter, 1).unwrap(),
            query::cost(db, &filter, CostGroupBy::Model).unwrap(),
        )
    };
    let frozen = snapshot(&db);
    assert_eq!(frozen.0.sessions, 1);
    assert_eq!(frozen.0.pending, 0, "pending calls are outside every scope");

    append(&mut a, &[result("p1", "read", "readme", false)]);
    append(
        &mut a,
        &[
            assistant(
                "m2",
                7,
                1.0,
                json!([call("n1", "bash", json!({"command": "git show 3f2a9c1d --stat"}))]),
            ),
            result("n1", "bash", "[exit code 1]", false),
        ],
    );
    let _later = work(&store, "z", "m1", &["3f2a9c1d"]);
    let report = sync(&mut db, &store.roots, None, None, NOW).unwrap();
    assert_eq!(report.ingested, 2, "{report:?}");

    assert_eq!(
        snapshot(&db),
        frozen,
        "scoped results are unchanged by later entries and sessions"
    );
    let everything = query::summary(&db, &QueryFilter::default()).unwrap();
    assert_eq!(everything.sessions, 2);
    assert!(everything.actions > frozen.0.actions);

    assert_eq!(query::scope_list(&db).unwrap().len(), 1);
    assert!(query::scope_show(&db, "before").unwrap().is_some());
    assert!(query::scope_delete(&db, "before").unwrap());
    assert!(!query::scope_delete(&db, "before").unwrap());
    assert!(
        query::summary(&db, &filter).is_err(),
        "a deleted scope is an error, not an empty answer"
    );
}

#[test]
fn telemetry_cost_groups_by_model_and_session() {
    let store = Store::new();
    let _a = work(&store, "a", "m1", &[]);
    let _b = work(&store, "b", "m2", &["3f2a9c1d"]);
    let mut db = store.db();
    sync(&mut db, &store.roots, None, None, NOW).unwrap();

    let by_model = query::cost(&db, &QueryFilter::default(), CostGroupBy::Model).unwrap();
    let mut rows: Vec<(String, i64, i64)> = by_model
        .rows
        .iter()
        .map(|r| (r.key.clone(), r.messages, r.total_tokens))
        .collect();
    rows.sort();
    assert_eq!(rows, [("m1".to_string(), 3, 151), ("m2".to_string(), 4, 161)]);
    assert_eq!(by_model.total_tokens, 312);
    assert!((by_model.total_cost - 1.5).abs() < 1e-9);

    let by_session = query::cost(
        &db,
        &QueryFilter {
            session_id: Some("b".into()),
            ..QueryFilter::default()
        },
        CostGroupBy::Session,
    )
    .unwrap();
    assert_eq!(by_session.rows.len(), 1);
    assert_eq!(
        (by_session.rows[0].key.as_str(), by_session.rows[0].total_tokens),
        ("b", 161)
    );
}

#[test]
fn telemetry_exports_atel_events() {
    let store = Store::new();
    let _a = work(&store, "a", "m1", &["3f2a9c1d"]);
    let mut db = store.db();
    sync(&mut db, &store.roots, None, None, NOW).unwrap();
    let target = store.dir.path().join("out/atel.sqlite");
    let filter = QueryFilter::default();
    let report = export_atel(&db, &target, &filter).unwrap();
    assert_eq!(report.exported_events, query::actions(&db, &filter).unwrap().len());

    let exported = rusqlite::Connection::open(&target).unwrap();
    let (count, payload): (i64, String) = exported
        .query_row(
            "SELECT COUNT(*), (SELECT payload_json FROM events WHERE id = 'a:b1') FROM events",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(usize::try_from(count).unwrap(), report.exported_events);
    assert_eq!(serde_json::from_str::<Value>(&payload).unwrap()["exit_code"], 101);
    let again = export_atel(&db, &target, &filter).unwrap();
    assert_eq!(
        again.exported_events, report.exported_events,
        "re-export replaces the table"
    );
}
