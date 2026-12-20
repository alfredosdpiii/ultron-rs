//! `telemetry` end to end: real format-4 session files synced into a store and queried.

mod common;

use common::TempDir;
use session_journal::{Session, SessionRepo, TestClock, Write};
use std::path::PathBuf;
use telemetry::query::{self, CostGroupBy, QueryFilter};
use telemetry::{export_atel, open, sync};
use ultron_json::{JsonValue, json_object, parse};
use ultron_sqlite::Connection;

fn assistant(model: &str, tokens: i64, cost: f64, calls: Vec<JsonValue>) -> JsonValue {
    let mut content = vec![json_object!("type" => "text", "text" => "working")];
    content.extend(calls);
    let usage = json_object!(
        "totalTokens" => tokens,
        "cost" => json_object!("total" => cost),
    );
    json_object!(
        "role" => "assistant",
        "model" => model,
        "content" => content,
        "usage" => usage,
    )
}

fn call(id: &str, name: &str, arguments: JsonValue) -> JsonValue {
    json_object!(
        "type" => "toolCall",
        "id" => id,
        "name" => name,
        "arguments" => arguments,
    )
}

fn tool_result(id: &str, name: &str, text: &str, is_error: bool) -> JsonValue {
    let content = vec![json_object!("type" => "text", "text" => text)];
    json_object!(
        "role" => "toolResult",
        "toolCallId" => id,
        "toolName" => name,
        "content" => content,
        "isError" => is_error,
    )
}

const CELL: &str = "out = await bash('''git status --short''')
r = await mcp.call(\"exa_search\", query=\"x\")
h = await rlm.spawn(\"Review the diff\", name=\"r\")
await edit(path=\"/home/bryan/p/a.rs\", old_str=\"a\", new_str=\"b\")
await write(\"/home/bryan/p/b.rs\", \"x\")";

struct Store {
    dir: TempDir,
    repo: SessionRepo,
    roots: Vec<PathBuf>,
}

impl Store {
    fn new(tag: &str) -> Store {
        let dir = TempDir::new(tag);
        let root = dir.path().join("sessions");
        let repo = SessionRepo::new(&root, TestClock::shared(1_790_000_000_000, 10));
        Store {
            roots: vec![root],
            repo,
            dir,
        }
    }

    fn db(&self) -> Connection {
        open(&self.dir.path().join("t/telemetry.sqlite")).unwrap()
    }
}

fn append(session: &mut Session, messages: &[JsonValue]) {
    for message in messages {
        session.append_message("main", message.clone()).unwrap();
    }
}

/// Builds a session with a failing bash call, a failing `rlm` cell, a `git show` per sha, and a
/// call left pending.
fn work(store: &Store, id: &str, model: &str, shas: &[&str]) -> Session {
    let mut session = store.repo.create("/w", Some(id), None).unwrap();
    session
        .commit(&[Write::set("ultron.branch.tip", "main", JsonValue::Null)])
        .unwrap();

    append(
        &mut session,
        &[
            json_object!("role" => "user", "content" => "go"),
            assistant(
                model,
                100,
                0.5,
                vec![call(
                    "b1",
                    "bash",
                    json_object!("command" => "cargo test -p x"),
                )],
            ),
            tool_result("b1", "bash", "failed\n[exit code 101]", false),
            assistant(
                model,
                50,
                0.25,
                vec![call("r1", "rlm", json_object!("code" => CELL))],
            ),
            tool_result("r1", "rlm", "boom", true),
        ],
    );

    for (index, sha) in shas.iter().enumerate() {
        let call_id = format!("g{index}");
        let command = json_object!("command" => format!("git show {sha} --stat"));
        append(
            &mut session,
            &[
                assistant(model, 10, 0.0, vec![call(&call_id, "bash", command)]),
                tool_result(&call_id, "bash", "ok", false),
            ],
        );
    }

    append(
        &mut session,
        &[assistant(
            model,
            1,
            0.0,
            vec![call(
                "p1",
                "read",
                json_object!("path" => "/w/README.md"),
            )],
        )],
    );
    session
}

const NOW: i64 = 1_800_000_000_000;

#[test]
fn sync_is_incremental_and_reingests() {
    let store = Store::new("sync");
    let mut session = work(&store, "a", "m1", &["3f2a9c1d"]);
    let mut db = store.db();

    let first = sync(&mut db, &store.roots, None, None, NOW).unwrap();
    assert_eq!(
        (first.scanned, first.ingested, first.skipped),
        (1, 1, 0),
        "{first:?}"
    );
    let second = sync(&mut db, &store.roots, None, None, NOW).unwrap();
    assert_eq!(
        (second.scanned, second.ingested, second.skipped),
        (1, 0, 1),
        "unchanged file skipped"
    );

    let before = query::actions(&db, &QueryFilter::default()).unwrap().len();
    append(&mut session, &[tool_result("p1", "read", "readme", false)]);
    let third = sync(&mut db, &store.roots, None, None, NOW).unwrap();
    assert_eq!(
        (third.ingested, third.skipped),
        (1, 0),
        "appended file re-ingested"
    );

    let after = query::actions(&db, &QueryFilter::default()).unwrap();
    assert_eq!(
        after.len(),
        before,
        "re-ingest replaces rows, never duplicates them"
    );
    let read = query::action(&db, "a:p1").unwrap().unwrap();
    assert_eq!(read.status, "ok", "the pending call is now paired");

    let files = db
        .query_row("SELECT COUNT(*) FROM ingested_files", &[], |row| {
            row.get::<i64>(0)
        })
        .unwrap()
        .unwrap();
    assert_eq!(files, 1);
}

#[test]
fn pairs_calls_and_reads_exit_codes() {
    let store = Store::new("pairs");
    let _session = work(&store, "a", "m1", &[]);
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
    assert_eq!(
        (pending.status.as_str(), pending.duration_ms),
        ("pending", None)
    );

    let sessions = query::sessions(&db, &QueryFilter::default()).unwrap();
    assert_eq!(sessions.len(), 1);
    let row = &sessions[0];
    assert_eq!(
        (row.action_count, row.error_count, row.total_tokens),
        (3, 2, 151)
    );
    assert_eq!(row.model.as_deref(), Some("m1"));
}

#[test]
fn extracts_rlm_ops_and_groups_patterns() {
    let store = Store::new("patterns");
    let _first = work(&store, "a", "m1", &["3f2a9c1d", "9b8e7d6c5a"]);
    let _second = work(&store, "b", "m1", &["0123abcd"]);
    let mut db = store.db();
    sync(&mut db, &store.roots, None, None, NOW).unwrap();

    let ops: Vec<(String, Option<String>, Option<String>, String)> = query::timeline(&db, "a", None)
        .unwrap()
        .into_iter()
        .filter(|action| action.kind == "rlm_op")
        .map(|action| {
            (
                action.tool_name,
                action.command,
                action.parent_action_id,
                action.status,
            )
        })
        .collect();
    let expected: Vec<(String, Option<String>, Option<String>, String)> = [
        ("bash", "git status --short"),
        ("mcp.call", "exa_search"),
        ("rlm.spawn", "Review the diff"),
        ("edit", "/home/bryan/p/a.rs"),
        ("write", "/home/bryan/p/b.rs"),
    ]
    .into_iter()
    .map(|(tool, command)| {
        (
            tool.into(),
            Some(command.into()),
            Some("a:r1".into()),
            "error".into(),
        )
    })
    .collect();
    assert_eq!(ops, expected, "operations inherit the cell's status");

    let patterns = query::patterns(&db, &QueryFilter::default(), 2).unwrap();
    let show = patterns
        .iter()
        .find(|pat| pat.normalized_command == "git show <hex> --stat")
        .expect("git show grouped across hashes and sessions");
    assert_eq!(
        (show.tool_name.as_str(), show.count, show.error_count),
        ("bash", 3, 0)
    );
    assert_eq!(patterns[0].count, 3, "most frequent first");

    let edit = patterns
        .iter()
        .find(|pat| pat.tool_name == "edit")
        .unwrap();
    assert_eq!(
        (edit.normalized_command.as_str(), edit.count),
        ("~/p/a.rs", 2)
    );
    assert!(
        query::patterns(&db, &QueryFilter::default(), 4)
            .unwrap()
            .is_empty()
    );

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
    let mut failed_ids: Vec<&str> = failed.iter().map(|action| action.id.as_str()).collect();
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
fn frozen_scope_stays_stable_after_work() {
    let store = Store::new("scope");
    let mut session = work(&store, "a", "m1", &["3f2a9c1d"]);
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
    let snapshot = |conn: &Connection| {
        (
            query::summary(conn, &filter).unwrap(),
            query::sessions(conn, &filter).unwrap(),
            query::actions(conn, &filter).unwrap(),
            query::patterns(conn, &filter, 1).unwrap(),
            query::cost(conn, &filter, CostGroupBy::Model).unwrap(),
        )
    };
    let frozen = snapshot(&db);
    assert_eq!(frozen.0.sessions, 1);
    assert_eq!(frozen.0.pending, 0, "pending calls are outside every scope");

    append(&mut session, &[tool_result("p1", "read", "readme", false)]);
    append(
        &mut session,
        &[
            assistant(
                "m2",
                7,
                1.0,
                vec![call(
                    "n1",
                    "bash",
                    json_object!("command" => "git show 3f2a9c1d --stat"),
                )],
            ),
            tool_result("n1", "bash", "[exit code 1]", false),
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
fn cost_groups_by_model_and_session() {
    let store = Store::new("cost");
    let _first = work(&store, "a", "m1", &[]);
    let _second = work(&store, "b", "m2", &["3f2a9c1d"]);
    let mut db = store.db();
    sync(&mut db, &store.roots, None, None, NOW).unwrap();

    let by_model = query::cost(&db, &QueryFilter::default(), CostGroupBy::Model).unwrap();
    let mut rows: Vec<(String, i64, i64)> = by_model
        .rows
        .iter()
        .map(|row| (row.key.clone(), row.messages, row.total_tokens))
        .collect();
    rows.sort();
    assert_eq!(
        rows,
        [("m1".to_string(), 3, 151), ("m2".to_string(), 4, 161)]
    );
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
    let store = Store::new("export");
    let _session = work(&store, "a", "m1", &["3f2a9c1d"]);
    let mut db = store.db();
    sync(&mut db, &store.roots, None, None, NOW).unwrap();

    let target = store.dir.path().join("out/atel.sqlite");
    let filter = QueryFilter::default();
    let report = export_atel(&db, &target, &filter).unwrap();
    assert_eq!(
        report.exported_events,
        query::actions(&db, &filter).unwrap().len()
    );

    let exported = Connection::open(&target).unwrap();
    let (count, payload) = exported
        .query_row(
            "SELECT COUNT(*), (SELECT payload_json FROM events WHERE id = 'a:b1') FROM events",
            &[],
            |row| Ok((row.get::<i64>(0)?, row.get::<String>(1)?)),
        )
        .unwrap()
        .unwrap();
    assert_eq!(usize::try_from(count).unwrap(), report.exported_events);
    let parsed = parse(&payload).unwrap();
    assert_eq!(
        parsed.get("exit_code").and_then(JsonValue::as_i64),
        Some(101)
    );

    let again = export_atel(&db, &target, &filter).unwrap();
    assert_eq!(
        again.exported_events, report.exported_events,
        "re-export replaces the table"
    );
}
