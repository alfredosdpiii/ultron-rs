//! `session_journal::search`: spans, grep and read over stored sessions, read-only.

use crate::common::TempDir;
use session_journal::search::{self, Branch, Matcher, Query, ReadQuery, SpanRef};
use session_journal::{Session, SessionRepo, TestClock, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};
use ultron_json::{JsonValue as Value, json_object};

fn user(text: &str) -> Value {
    json_object!("role" => "user", "content" => text, "timestamp" => 1)
}

fn assistant(text: &str, code: &str) -> Value {
    let parts = vec![
        json_object!("type" => "thinking", "thinking" => "secret thoughts about needle"),
        json_object!("type" => "text", "text" => text),
        json_object!(
            "type" => "toolCall",
            "id" => "c1",
            "name" => "python",
            "arguments" => json_object!("code" => code),
        ),
    ];
    json_object!("role" => "assistant", "content" => Value::Array(parts), "timestamp" => 2)
}

fn tool_result(text: &str) -> Value {
    let parts = vec![json_object!("type" => "text", "text" => text)];
    json_object!(
        "role" => "toolResult",
        "toolCallId" => "c1",
        "toolName" => "python",
        "content" => Value::Array(parts),
        "isError" => false,
        "timestamp" => 3,
    )
}

fn set_mtime(path: &Path, seconds: u64) {
    let file = std::fs::File::options().write(true).open(path).unwrap();
    file.set_modified(UNIX_EPOCH + Duration::from_secs(seconds))
        .unwrap();
}

fn conversation(repo: &SessionRepo, cwd: &str, id: &str, topic: &str) -> (Session, Vec<String>) {
    let mut session = repo.create(cwd, Some(id), None).unwrap();
    session
        .commit(&[
            Write::set("ultron.branch.tip", "main", Value::Null),
            Write::set("ultron.branch.tip", "frame-1", Value::Null),
        ])
        .unwrap();
    let mut ids = vec![
        session
            .append_message("main", user(&format!("fix the {topic} please")))
            .unwrap(),
        session
            .append_message(
                "main",
                assistant(&format!("Looking at {topic}."), "print('grep retry')"),
            )
            .unwrap(),
        session
            .append_message("main", tool_result(&format!("{topic}: {}", "x".repeat(50))))
            .unwrap(),
    ];
    session
        .append_message("frame-1", user(&format!("frame-only {topic} text")))
        .unwrap();
    ids.push(session.append_message("main", user("thanks, done")).unwrap());
    (session, ids)
}

fn query(matcher: Matcher) -> Query {
    Query {
        matcher,
        cwd: Some("/w".into()),
        sessions: Vec::new(),
        since_ms: None,
        branch: Branch::Lane("main".into()),
        roles: Vec::new(),
        limit: 50,
        per_session: 10,
        snippet: 40,
        max_bytes: search::MAX_SEARCH_BYTES,
    }
}

fn never() -> bool {
    false
}

struct Store {
    _dir: TempDir,
    roots: Vec<PathBuf>,
    a: (Session, Vec<String>),
}

fn store() -> Store {
    let dir = TempDir::new("search");
    let root = dir.path().join("sessions");
    let repo = SessionRepo::new(&root, TestClock::shared(1_790_000_000_000, 1));
    let a = conversation(&repo, "/w", "a", "retry loop");
    let b = conversation(&repo, "/w", "b", "parser");
    let c = conversation(&repo, "/other", "c", "retry elsewhere");
    for (session, seconds) in [(&a.0, 3_000), (&b.0, 2_000), (&c.0, 1_000)] {
        set_mtime(&session.metadata().path, seconds);
    }
    Store {
        roots: vec![dir.path().join("missing"), root],
        _dir: dir,
        a,
    }
}

#[test]
fn span_refs_parse_and_print() {
    let span = SpanRef::parse("session://abc#e1..e2").unwrap();
    assert_eq!(
        span,
        SpanRef {
            session: "abc".into(),
            from: Some("e1".into()),
            to: Some("e2".into()),
        }
    );
    assert_eq!(span.to_string(), "session://abc#e1..e2");
    assert_eq!(SpanRef::entry("abc", "e1").to_string(), "session://abc#e1");
    assert_eq!(
        SpanRef::parse("session://abc#e1").unwrap(),
        SpanRef::entry("abc", "e1")
    );
    let whole = SpanRef::parse("session://abc").unwrap();
    assert_eq!((whole.from, whole.to), (None, None));
    let open = SpanRef::parse("session://abc#..e2").unwrap();
    assert_eq!((open.from.as_deref(), open.to.as_deref()), (None, Some("e2")));
    assert_eq!(open.to_string(), "session://abc#..e2");
    for bad in ["abc#e1..e2", "session://", "session://#e1", "session://abc#.."] {
        assert!(SpanRef::parse(bad).is_err(), "{bad}");
    }
}

#[test]
fn grep_searches_main_branch_newest() {
    let store = store();
    let found = search::grep(
        &store.roots,
        &query(Matcher::pattern("RETRY", true).unwrap()),
        &never,
    );
    let hits: Vec<(&str, &str)> = found
        .hits
        .iter()
        .map(|h| (h.session.as_str(), h.role.as_str()))
        .collect();
    assert_eq!(
        hits,
        [
            ("a", "user"),
            ("a", "assistant"),
            ("a", "toolResult"),
            ("b", "assistant")
        ],
        "{found:?}"
    );
    assert_eq!((found.searched, found.truncated), (2, false));
    let first = &found.hits[0];
    assert_eq!(first.span.to_string(), format!("session://a#{}", store.a.1[0]));
    assert_eq!(first.snippet, "fix the retry loop please");
    assert_eq!(found.hits[1].matches, 2);
    assert_eq!(found.hits[1].tool, None);
    let exact = search::grep(
        &store.roots,
        &query(Matcher::pattern("RETRY", false).unwrap()),
        &never,
    );
    assert!(exact.hits.is_empty());
    assert!(Matcher::pattern("(", true).is_err());
}

#[test]
fn grep_scopes_by_filters() {
    let store = store();
    let terms = |terms: &[&str]| {
        let list: Vec<String> = terms.iter().map(ToString::to_string).collect();
        Matcher::terms(&list).unwrap()
    };
    let sessions = |found: search::Found| {
        found.hits.into_iter().map(|h| h.session).collect::<Vec<_>>()
    };

    let mut every_cwd = query(terms(&["retry", "fix"]));
    every_cwd.cwd = None;
    assert_eq!(sessions(search::grep(&store.roots, &every_cwd, &never)), ["a", "c"]);

    let mut all_entries = query(terms(&["frame-only"]));
    assert!(search::grep(&store.roots, &all_entries, &never).hits.is_empty());
    all_entries.branch = Branch::All;
    assert_eq!(sessions(search::grep(&store.roots, &all_entries, &never)), ["a", "b"]);
    all_entries.branch = Branch::Lane("frame-1".into());
    assert_eq!(sessions(search::grep(&store.roots, &all_entries, &never)), ["a", "b"]);

    let mut tools = query(terms(&["xxxx"]));
    tools.roles = vec!["toolResult".into()];
    let found = search::grep(&store.roots, &tools, &never);
    assert_eq!(found.hits.len(), 2);
    assert_eq!(found.hits[0].tool.as_deref(), Some("python"));
    tools.roles = vec!["user".into()];
    assert!(search::grep(&store.roots, &tools, &never).hits.is_empty());

    let mut only_b = query(terms(&["fix"]));
    only_b.sessions = vec!["b".into()];
    assert_eq!(sessions(search::grep(&store.roots, &only_b, &never)), ["b"]);

    let mut recent = query(terms(&["fix"]));
    recent.since_ms = Some(2_500_000.0);
    assert_eq!(sessions(search::grep(&store.roots, &recent, &never)), ["a"]);

    let mut capped = query(Matcher::pattern(".", true).unwrap());
    capped.per_session = 1;
    let found = search::grep(&store.roots, &capped, &never);
    assert_eq!(
        (sessions(found.clone()), found.truncated),
        (vec!["a".to_string(), "b".into()], true)
    );
    capped.limit = 1;
    let found = search::grep(&store.roots, &capped, &never);
    assert_eq!((found.hits.len(), found.searched, found.truncated), (1, 1, true));
    let stopped = search::grep(&store.roots, &query(terms(&["fix"])), &|| true);
    assert_eq!((stopped.hits.len(), stopped.searched, stopped.truncated), (0, 0, true));
    assert!(Matcher::terms(&[" ".to_string()]).is_err());
}

#[test]
fn read_returns_span_with_margin() {
    let store = store();
    let ids = &store.a.1;
    let read = |span: SpanRef, around: usize, limit: usize| {
        search::read(
            &store.roots,
            &ReadQuery {
                span,
                lane: "main".into(),
                around,
                limit,
                tool_chars: 10,
            },
        )
    };
    let span = SpanRef::parse(&format!("session://a#{}..{}", ids[1], ids[2])).unwrap();
    let got = read(span.clone(), 0, 100).unwrap();
    assert_eq!(got.span, span);
    assert_eq!(
        got.entries.iter().map(|e| e.role.as_str()).collect::<Vec<_>>(),
        ["assistant", "toolResult"]
    );
    assert_eq!(
        got.entries[0].text,
        "Looking at retry loop.\n[python]\nprint('grep retry')"
    );
    assert_eq!(got.entries[1].text, "retry loop...");
    assert_eq!(got.entries[1].tool.as_deref(), Some("python"));
    assert_eq!((got.metadata.id.as_str(), got.truncated), ("a", false));

    let around = read(SpanRef::entry("a", &ids[1]), 1, 100).unwrap();
    assert_eq!(around.span.to_string(), format!("session://a#{}..{}", ids[0], ids[2]));
    let whole = read(SpanRef::parse("session://a").unwrap(), 0, 100).unwrap();
    assert_eq!(whole.entries.len(), 4);
    let cut = read(SpanRef::parse("session://a").unwrap(), 0, 2).unwrap();
    assert_eq!((cut.entries.len(), cut.truncated), (2, true));
    assert_eq!(cut.span.to_string(), format!("session://a#{}..{}", ids[0], ids[1]));

    let backwards = SpanRef::parse(&format!("session://a#{}..{}", ids[2], ids[1])).unwrap();
    assert!(
        read(backwards, 0, 100)
            .unwrap_err()
            .contains("is not on the branch before")
    );
    assert_eq!(
        read(SpanRef::entry("a", "nope"), 0, 100).err(),
        Some("No entry nope in session a".to_string())
    );
    assert_eq!(
        read(SpanRef::entry("zz", "x"), 0, 100).err(),
        Some("No session zz".to_string())
    );
}

#[test]
fn read_follows_entry_on_other_lane() {
    let store = store();
    let state = search::replay(&store.a.0.metadata().path).unwrap();
    let frame_tip = state
        .value("ultron.branch.tip", "frame-1")
        .unwrap()
        .value
        .as_str()
        .unwrap()
        .to_string();
    let got = search::read(
        &store.roots,
        &ReadQuery {
            span: SpanRef::entry("a", &frame_tip),
            lane: "main".into(),
            around: 0,
            limit: 100,
            tool_chars: 100,
        },
    )
    .unwrap();
    assert_eq!(got.entries.len(), 1);
    assert_eq!(got.entries[0].text, "frame-only retry loop text");
}

#[test]
fn search_reads_pi_tips_never_writes() {
    let store = store();
    let path = store.a.0.metadata().path.clone();
    let old = std::fs::read_to_string(&path)
        .unwrap()
        .replace("\"ultron.", "\"pi.");
    let torn = format!("{old}[{{\"kind\":\"entry\",\"id\":\"half");
    std::fs::write(&path, &torn).unwrap();
    set_mtime(&path, 3_000);
    let found = search::grep(
        &store.roots,
        &query(Matcher::pattern("retry loop", true).unwrap()),
        &never,
    );
    assert_eq!(found.hits.len(), 3, "{found:?}");
    let whole = search::read(
        &store.roots,
        &ReadQuery {
            span: SpanRef::parse("session://a").unwrap(),
            lane: "main".into(),
            around: 0,
            limit: 100,
            tool_chars: 100,
        },
    )
    .unwrap();
    assert_eq!(whole.entries.len(), 4);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), torn);
    assert_eq!(
        std::fs::metadata(&path).unwrap().modified().unwrap(),
        UNIX_EPOCH + Duration::from_mins(50)
    );
}

#[test]
fn search_reads_v3_with_stable_ids() {
    let dir = TempDir::new("search-v3");
    let folder = dir
        .path()
        .join(session_journal::catalog::session_directory_name("/w"));
    std::fs::create_dir_all(&folder).unwrap();
    let lines = [
        json_object!(
            "type" => "session",
            "version" => 3,
            "id" => "old",
            "timestamp" => "2026-01-01T00:00:00.000Z",
            "cwd" => "/w",
        ),
        json_object!(
            "type" => "message",
            "id" => "m1",
            "parentId" => Value::Null,
            "timestamp" => "2026-01-01T00:00:01.000Z",
            "message" => json_object!("role" => "user", "content" => "legacy needle", "timestamp" => 1),
        ),
        json_object!(
            "type" => "message",
            "id" => "m2",
            "parentId" => "m1",
            "timestamp" => "2026-01-01T00:00:02.000Z",
            "message" => json_object!(
                "role" => "assistant",
                "content" => Value::Array(vec![json_object!("type" => "text", "text" => "ok")]),
                "timestamp" => 2,
            ),
        ),
    ];
    let path = folder.join("old.jsonl");
    let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
    std::fs::write(&path, &text).unwrap();
    let roots = vec![dir.path().to_path_buf()];
    let grep = || search::grep(&roots, &query(Matcher::pattern("needle", true).unwrap()), &never);
    let first = grep();
    assert_eq!(first.hits.len(), 1, "{first:?}");
    assert_eq!(first.hits[0].span, grep().hits[0].span);
    let read = search::read(
        &roots,
        &ReadQuery {
            span: first.hits[0].span.clone(),
            lane: "main".into(),
            around: 1,
            limit: 10,
            tool_chars: 10,
        },
    )
    .unwrap();
    assert_eq!(
        read.entries.iter().map(|e| e.text.as_str()).collect::<Vec<_>>(),
        ["legacy needle", "ok"]
    );
    assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
}

#[test]
fn grep_skips_over_bound_and_stops() {
    let store = store();
    let size = |id: &str| {
        let listed = search::list(&store.roots, Some("/w"), None);
        std::fs::metadata(&listed.iter().find(|m| m.id == id).unwrap().path)
            .unwrap()
            .len()
    };
    let (a, b) = (size("a"), size("b"));
    let mut bounded = query(Matcher::terms(&["retry".into()]).unwrap());
    bounded.max_bytes = a.min(b) - 1;
    let found = search::grep(&store.roots, &bounded, &never);
    assert!(found.hits.is_empty(), "{found:?}");
    assert_eq!(found.searched, 2);
    assert_eq!(
        found.errors,
        [
            format!(
                "a: skipped, {a} bytes over the {}-byte search bound",
                a.min(b) - 1
            ),
            format!(
                "b: skipped, {b} bytes over the {}-byte search bound",
                a.min(b) - 1
            ),
        ]
    );
    for matcher in [
        Matcher::terms(&["retry".into()]).unwrap(),
        Matcher::pattern("retry", true).unwrap(),
    ] {
        let asked = std::cell::Cell::new(0);
        let stop = || {
            asked.set(asked.get() + 1);
            asked.get() > 1
        };
        let found = search::grep(&store.roots, &query(matcher), &stop);
        assert_eq!(
            (found.hits.len(), found.searched, found.truncated),
            (0, 1, true),
            "{found:?}"
        );
    }
    let asked = std::cell::Cell::new(0);
    let counting = || {
        asked.set(asked.get() + 1);
        false
    };
    let found = search::grep(
        &store.roots,
        &query(Matcher::pattern("retry", true).unwrap()),
        &counting,
    );
    assert!(
        asked.get() > 2 * found.searched + 1,
        "stop is asked while a session is read: {}",
        asked.get()
    );
}

#[test]
fn search_lists_across_roots_deduped() {
    let dir = TempDir::new("search-roots");
    let (first, second) = (dir.path().join("one"), dir.path().join("two"));
    for root in [&first, &second] {
        let repo = SessionRepo::new(root, TestClock::shared(1_790_000_000_000, 1));
        repo.create("/w", Some("same"), None).unwrap();
    }
    SessionRepo::new(&second, TestClock::shared(1_790_000_000_000, 1))
        .create("/w", Some("other"), None)
        .unwrap();
    let listed = search::list(&[first.clone(), second], Some("/w"), None);
    let mut ids: Vec<&str> = listed.iter().map(|m| m.id.as_str()).collect();
    ids.sort();
    assert_eq!(ids, ["other", "same"]);
    assert!(listed.iter().any(|m| m.id == "same" && m.path.starts_with(&first)));
}
