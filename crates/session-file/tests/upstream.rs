//! Ported expectations from packages/coding-agent/test/session-manager/*.test.ts and
//! test/session-context-edit.test.ts (format behavior).

use std::fs;
use std::time::{Duration, UNIX_EPOCH};

use session_file::Env;
use session_file::Leaf;
use session_file::NewSessionOptions;
use session_file::SessionManager;
use session_file::SystemEnv;
use session_file::build_context_entries;
use session_file::build_session_context;
use session_file::find_most_recent_session;
use session_file::list_all_sessions;
use session_file::list_sessions;
use session_file::load_entries_from_file;
use session_file::migrate_session_entries;
use ultron_json::JsonValue;

use crate::common::{TempDir, field, json_obj, opt_str, parse_json};

/// Real clock and randomness; the agent dir is a temp dir, never the user's.
struct TestEnv(String);

impl Env for TestEnv {
    fn now_ms(&mut self) -> i64 {
        SystemEnv.now_ms()
    }

    fn random_uuid(&mut self) -> String {
        SystemEnv.random_uuid()
    }

    fn session_id(&mut self) -> String {
        SystemEnv.session_id()
    }

    fn agent_dir(&self) -> String {
        self.0.clone()
    }

    fn home(&self) -> String {
        SystemEnv.home()
    }

    fn cwd(&self) -> String {
        SystemEnv.cwd()
    }
}

fn env() -> Box<dyn Env> {
    Box::new(TestEnv("/nonexistent-agent-dir".into()))
}

fn mem() -> SessionManager {
    SessionManager::in_memory(env(), "/project", None, None).unwrap()
}

fn tmp(tag: &str) -> (TempDir, String) {
    let dir = TempDir::new(tag);
    let path = dir.path().to_string_lossy().into_owned();
    (dir, path)
}

fn user(text: &str) -> JsonValue {
    json_obj([
        ("role", "user".into()),
        ("content", text.into()),
        ("timestamp", 1.into()),
    ])
}

fn assistant(text: &str) -> JsonValue {
    let cost = json_obj([
        ("input", 0.into()),
        ("output", 0.into()),
        ("cacheRead", 0.into()),
        ("cacheWrite", 0.into()),
        ("total", 0.into()),
    ]);
    let usage = json_obj([
        ("input", 1.into()),
        ("output", 1.into()),
        ("cacheRead", 0.into()),
        ("cacheWrite", 0.into()),
        ("totalTokens", 2.into()),
        ("cost", cost),
    ]);
    let block = json_obj([("type", "text".into()), ("text", text.into())]);

    json_obj([
        ("role", "assistant".into()),
        ("content", JsonValue::Array(vec![block])),
        ("api", "anthropic-messages".into()),
        ("provider", "anthropic".into()),
        ("model", "claude-test".into()),
        ("usage", usage),
        ("stopReason", "stop".into()),
        ("timestamp", 1.into()),
    ])
}

fn msg(id: &str, parent: Option<&str>, role: &str, text: &str) -> JsonValue {
    let message = if role == "user" {
        user(text)
    } else {
        assistant(text)
    };
    json_obj([
        ("type", "message".into()),
        ("id", id.into()),
        ("parentId", opt_str(parent)),
        ("timestamp", "2025-01-01T00:00:00Z".into()),
        ("message", message),
    ])
}

fn compaction(id: &str, parent: &str, summary: &str, first_kept: &str) -> JsonValue {
    json_obj([
        ("type", "compaction".into()),
        ("id", id.into()),
        ("parentId", parent.into()),
        ("timestamp", "2025-01-01T00:00:00Z".into()),
        ("summary", summary.into()),
        ("firstKeptEntryId", first_kept.into()),
        ("tokensBefore", 1000.into()),
    ])
}

fn branch_summary(id: &str, parent: &str, summary: &str, from: &str) -> JsonValue {
    json_obj([
        ("type", "branch_summary".into()),
        ("id", id.into()),
        ("parentId", parent.into()),
        ("timestamp", "2025-01-01T00:00:00Z".into()),
        ("summary", summary.into()),
        ("fromId", from.into()),
    ])
}

fn text_of(message: &JsonValue) -> String {
    match field(message, "content") {
        JsonValue::String(text) => text.clone(),
        JsonValue::Array(parts) => parts
            .iter()
            .filter_map(|part| part.get("text").and_then(JsonValue::as_str))
            .collect(),
        _ => String::new(),
    }
}

fn roles(messages: &[JsonValue]) -> Vec<&str> {
    messages
        .iter()
        .map(|msg| field(msg, "role").as_str().unwrap())
        .collect()
}

fn id_val(val: &str) -> JsonValue {
    JsonValue::from(val)
}

#[test]
fn context_of_empty_entries() {
    let ctx = build_session_context(&[], Leaf::Last);
    assert_eq!(ctx.messages, Vec::<JsonValue>::new());
    assert_eq!(ctx.thinking_level, Some(JsonValue::from("off")));
    assert_eq!(ctx.model, None);
}

#[test]
fn context_tracks_thinking_and_model() {
    let entries = [
        msg("1", None, "user", "hello"),
        json_obj([
            ("type", "thinking_level_change".into()),
            ("id", "2".into()),
            ("parentId", "1".into()),
            ("timestamp", "t".into()),
            ("thinkingLevel", "high".into()),
        ]),
        json_obj([
            ("type", "model_change".into()),
            ("id", "3".into()),
            ("parentId", "2".into()),
            ("timestamp", "t".into()),
            ("provider", "openai".into()),
            ("modelId", "gpt-4".into()),
        ]),
        msg("4", Some("3"), "assistant", "hi"),
    ];

    let ctx = build_session_context(&entries, Leaf::Last);
    assert_eq!(ctx.thinking_level, Some(JsonValue::from("high")));
    assert_eq!(roles(&ctx.messages), ["user", "assistant"]);
    assert_eq!(
        ctx.model,
        Some(json_obj([
            ("provider", "anthropic".into()),
            ("modelId", "claude-test".into()),
        ]))
    );

    let before_asst = build_session_context(&entries[..3], Leaf::Last);
    assert_eq!(
        before_asst.model,
        Some(json_obj([
            ("provider", "openai".into()),
            ("modelId", "gpt-4".into()),
        ]))
    );
}

#[test]
fn compaction_puts_summary_before_kept() {
    let entries = [
        msg("1", None, "user", "first"),
        msg("2", Some("1"), "assistant", "response1"),
        msg("3", Some("2"), "user", "second"),
        msg("4", Some("3"), "assistant", "response2"),
        compaction("5", "4", "Summary of first two turns", "3"),
        msg("6", Some("5"), "user", "third"),
        msg("7", Some("6"), "assistant", "response3"),
    ];

    let ctx = build_session_context(&entries, Leaf::Last);
    assert_eq!(ctx.messages.len(), 5);
    assert_eq!(field(&ctx.messages[0], "summary"), &JsonValue::from("Summary of first two turns"));
    assert_eq!(field(&ctx.messages[0], "tokensBefore"), &JsonValue::from(1000));
    assert_eq!(field(&ctx.messages[0], "timestamp"), &JsonValue::from(1_735_689_600_000_i64));
    assert_eq!(
        ctx.messages[1..].iter().map(text_of).collect::<Vec<_>>(),
        ["second", "response2", "third", "response3"]
    );
}

#[test]
fn multiple_compactions_use_latest() {
    let entries = [
        msg("1", None, "user", "a"),
        msg("2", Some("1"), "assistant", "b"),
        compaction("3", "2", "First summary", "1"),
        msg("4", Some("3"), "user", "c"),
        msg("5", Some("4"), "assistant", "d"),
        compaction("6", "5", "Second summary", "4"),
        msg("7", Some("6"), "user", "e"),
    ];

    let ctx = build_session_context(&entries, Leaf::Last);
    assert_eq!(ctx.messages.len(), 4);
    assert_eq!(field(&ctx.messages[0], "summary"), &JsonValue::from("Second summary"));
}

#[test]
fn context_keeps_custom_entries_only() {
    let custom = |id: &str, parent: &str| {
        json_obj([
            ("type", "custom".into()),
            ("id", id.into()),
            ("parentId", parent.into()),
            ("timestamp", "t".into()),
            ("customType", "c".into()),
            ("data", json_obj([])),
        ])
    };

    let entries = [
        msg("1", None, "user", "first"),
        custom("2", "1"),
        msg("3", Some("2"), "assistant", "response1"),
        custom("4", "3"),
        msg("5", Some("4"), "user", "second"),
        compaction("6", "5", "Summary", "4"),
        custom("7", "6"),
        msg("8", Some("7"), "assistant", "response2"),
    ];

    let ids: Vec<&JsonValue> = build_context_entries(&entries, Leaf::Last)
        .iter()
        .map(|entry| field(entry, "id"))
        .collect();
    assert_eq!(ids, [&id_val("6"), &id_val("4"), &id_val("5"), &id_val("7"), &id_val("8")]);
    assert_eq!(
        roles(&build_session_context(&entries, Leaf::Last).messages),
        ["compactionSummary", "user", "assistant"]
    );
}

#[test]
fn context_follows_branch_summaries() {
    let entries = [
        msg("1", None, "user", "start"),
        msg("2", Some("1"), "assistant", "r1"),
        msg("3", Some("2"), "user", "q2"),
        msg("4", Some("3"), "assistant", "r2"),
        compaction("5", "4", "Compacted history", "3"),
        msg("6", Some("5"), "user", "q3"),
        msg("7", Some("6"), "assistant", "r3"),
        msg("8", Some("3"), "user", "wrong path"),
        msg("9", Some("8"), "assistant", "wrong response"),
        branch_summary("10", "3", "Tried wrong approach", "9"),
        msg("11", Some("10"), "user", "better approach"),
    ];

    let main = build_session_context(&entries, Leaf::Id(&id_val("7")));
    assert_eq!(field(&main.messages[0], "summary"), &JsonValue::from("Compacted history"));
    assert_eq!(
        main.messages[1..].iter().map(text_of).collect::<Vec<_>>(),
        ["q2", "r2", "q3", "r3"]
    );

    let branch = build_session_context(&entries, Leaf::Id(&id_val("11")));
    assert_eq!(
        roles(&branch.messages),
        ["user", "assistant", "user", "branchSummary", "user"]
    );
    assert_eq!(
        branch.messages[3],
        json_obj([
            ("role", "branchSummary".into()),
            ("summary", "Tried wrong approach".into()),
            ("fromId", "9".into()),
            ("timestamp", 1_735_689_600_000_i64.into()),
        ])
    );
    assert_eq!(text_of(&branch.messages[4]), "better approach");
}

#[test]
fn unknown_leaf_and_orphans() {
    let entries = [
        msg("1", None, "user", "hello"),
        msg("2", Some("1"), "assistant", "hi"),
    ];
    assert_eq!(
        build_session_context(&entries, Leaf::Id(&id_val("nonexistent")))
            .messages
            .len(),
        2
    );
    assert_eq!(build_session_context(&entries, Leaf::Root).messages.len(), 0);

    let orphan = [
        msg("1", None, "user", "hello"),
        msg("2", Some("missing"), "assistant", "orphan"),
    ];
    assert_eq!(
        build_session_context(&orphan, Leaf::Id(&id_val("2")))
            .messages
            .len(),
        1
    );
}

#[test]
fn v1_entries_migrate_to_version_3() {
    let mut entries = vec![
        json_obj([
            ("type", "session".into()),
            ("id", "sess-1".into()),
            ("timestamp", "2025-01-01T00:00:00Z".into()),
            ("cwd", "/tmp".into()),
        ]),
        json_obj([
            ("type", "message".into()),
            ("timestamp", "2025-01-01T00:00:01Z".into()),
            ("message", user("hi")),
        ]),
        json_obj([
            ("type", "message".into()),
            ("timestamp", "2025-01-01T00:00:02Z".into()),
            ("message", assistant("hello")),
        ]),
    ];

    let mut test_env = TestEnv(String::new());
    assert!(migrate_session_entries(&mut entries, &mut test_env));
    assert_eq!(field(&entries[0], "version"), &JsonValue::from(3));
    assert_eq!(field(&entries[1], "id").as_str().unwrap().len(), 8);
    assert_eq!(field(&entries[1], "parentId"), &JsonValue::Null);
    assert_eq!(field(&entries[2], "id").as_str().unwrap().len(), 8);
    assert_eq!(field(&entries[2], "parentId"), field(&entries[1], "id"));
}

#[test]
fn migration_skips_current_entries() {
    let mut entries = vec![
        json_obj([
            ("type", "session".into()),
            ("id", "sess-1".into()),
            ("version", 2.into()),
            ("timestamp", "t".into()),
            ("cwd", "/tmp".into()),
        ]),
        json_obj([
            ("type", "message".into()),
            ("id", "abc12345".into()),
            ("parentId", JsonValue::Null),
            ("timestamp", "t".into()),
            ("message", user("hi")),
        ]),
        json_obj([
            ("type", "message".into()),
            ("id", "def67890".into()),
            ("parentId", "abc12345".into()),
            ("timestamp", "t".into()),
            ("message", assistant("x")),
        ]),
    ];

    migrate_session_entries(&mut entries, &mut TestEnv(String::new()));
    assert_eq!(field(&entries[1], "id"), &JsonValue::from("abc12345"));
    assert_eq!(field(&entries[2], "id"), &JsonValue::from("def67890"));
    assert_eq!(field(&entries[2], "parentId"), &JsonValue::from("abc12345"));
    assert!(!migrate_session_entries(&mut entries, &mut TestEnv(String::new())));
}

/// Hand-built Pi session entries: each entry a child of the one before, `e<n>` ids, 1s apart.
#[derive(Default)]
struct Chain(Vec<JsonValue>);

impl Chain {
    fn push(&mut self, kind: &str, fields: JsonValue) -> String {
        let num = self.0.len() + 1;
        let id = format!("e{num}");
        let parent = self
            .0
            .last()
            .map_or(JsonValue::Null, |entry| field(entry, "id").clone());
        let mut entry = json_obj([
            ("type", kind.into()),
            ("id", id.clone().into()),
            ("parentId", parent),
            ("timestamp", format!("2025-01-01T00:00:{num:02}.000Z").into()),
        ]);
        let map = entry.as_object_mut().unwrap();
        for (key, val) in fields.as_object().unwrap() {
            map.insert(key.clone(), val.clone());
        }
        self.0.push(entry);
        id
    }

    fn message(&mut self, message: JsonValue) -> String {
        self.push("message", json_obj([("message", message)]))
    }

    fn edit(&mut self, target: &str, replacement: JsonValue) -> String {
        self.push(
            "context_edit",
            json_obj([("targetId", target.into()), ("replacement", replacement)]),
        )
    }

    fn compaction(&mut self, summary: &str, first_kept: Option<&str>) -> String {
        let id = format!("e{}", self.0.len() + 1);
        let first_kept = first_kept.unwrap_or(&id).to_string();
        self.push(
            "compaction",
            json_obj([
                ("summary", summary.into()),
                ("firstKeptEntryId", first_kept.into()),
                ("tokensBefore", 100.into()),
            ]),
        )
    }

    fn manager(&self) -> SessionManager {
        SessionManager::in_memory(env(), "/project", None, Some(self.0.clone())).unwrap()
    }
}

#[test]
fn custom_entries_join_tree_not_context() {
    let mut chain = Chain::default();
    let m1 = chain.message(user("hello"));
    let custom_id = chain.push(
        "custom",
        json_obj([
            ("customType", "my_data".into()),
            ("data", json_obj([("foo", "bar".into())])),
        ]),
    );
    let m2 = chain.message(assistant("hi"));

    let mgr = chain.manager();
    let custom = mgr.entry(&custom_id).unwrap();
    assert_eq!(field(custom, "customType"), &JsonValue::from("my_data"));
    assert_eq!(field(custom, "data"), &json_obj([("foo", "bar".into())]));
    assert_eq!(field(custom, "parentId"), &JsonValue::from(m1.as_str()));

    let path: Vec<&JsonValue> = mgr
        .branch_entries(None)
        .iter()
        .map(|entry| field(entry, "id"))
        .collect();
    assert_eq!(path, [&id_val(&m1), &id_val(&custom_id), &id_val(&m2)]);
    assert_eq!(mgr.build_session_context().messages.len(), 2);
}

#[test]
fn labels_set_clear_and_last_wins() {
    let mut chain = Chain::default();
    let msg_id = chain.message(user("hello"));
    assert_eq!(chain.manager().label(&msg_id), None);

    let make_label = |label: JsonValue| {
        json_obj([("targetId", msg_id.clone().into()), ("label", label)])
    };
    chain.push("label", make_label("checkpoint".into()));
    assert_eq!(chain.manager().label(&msg_id), Some(&JsonValue::from("checkpoint")));
    chain.push("label", make_label(JsonValue::Null));
    assert_eq!(chain.manager().label(&msg_id), None);
    chain.push("label", make_label("first".into()));
    let last = chain.push("label", make_label("third".into()));

    let mgr = chain.manager();
    assert_eq!(mgr.label(&msg_id), Some(&JsonValue::from("third")));
    let tree = mgr.tree();
    let node = &tree.nodes[tree.roots[0]];
    assert_eq!(node.label_timestamp, mgr.entry(&last).map(|entry| field(entry, "timestamp")));
    assert_eq!(mgr.build_session_context().messages.len(), 1);
}

#[test]
fn branch_moves_leaf_and_forks_tree() {
    let mut mgr = mem();
    assert!(mgr.branch_entries(None).is_empty());
    assert!(mgr.tree().roots.is_empty());

    let first = mgr.append_message(user("1")).unwrap();
    mgr.append_message(assistant("2")).unwrap();
    mgr.append_message(user("3")).unwrap();
    mgr.branch(&first).unwrap();
    assert_eq!(mgr.leaf_id(), Some(&id_val(&first)));

    let forked = mgr.append_message(user("4")).unwrap();
    assert_eq!(field(mgr.entry(&forked).unwrap(), "parentId"), &JsonValue::from(first.as_str()));

    let tree = mgr.tree();
    assert_eq!(tree.roots.len(), 1);
    assert_eq!(tree.nodes[tree.roots[0]].children.len(), 2);
    assert_eq!(
        mgr.branch("nonexistent").unwrap_err().to_string(),
        "Entry nonexistent not found"
    );
}

#[test]
fn preloaded_entries_adopt_labels_tree() {
    let stored = vec![
        msg("m1", None, "user", "hello"),
        msg("m2", Some("m1"), "user", "abandoned"),
        json_obj([
            ("type", "label".into()),
            ("id", "l1".into()),
            ("parentId", "m1".into()),
            ("timestamp", "2025-01-01T00:00:01Z".into()),
            ("targetId", "m1".into()),
            ("label", "checkpoint".into()),
        ]),
        msg("m3", Some("l1"), "user", "kept"),
    ];

    let mut mgr = SessionManager::in_memory(env(), "/project", None, Some(stored.clone())).unwrap();
    assert_eq!(mgr.entries().into_iter().cloned().collect::<Vec<_>>(), stored);
    assert_eq!(mgr.label("m1"), Some(&JsonValue::from("checkpoint")));
    assert_eq!(mgr.tree().nodes[mgr.tree().roots[0]].children.len(), 2);

    let appended = mgr.append_message(user("continued")).unwrap();
    assert_eq!(field(mgr.entry(&appended).unwrap(), "parentId"), &JsonValue::from("m3"));
    assert!(!stored.iter().any(|entry| field(entry, "id") == &JsonValue::from(appended.as_str())));
    assert_eq!(mgr.session_file(), None);
}

#[test]
fn preloaded_headers_set_id_and_migrate() {
    let opts = |id: &str| {
        Some(NewSessionOptions {
            id: Some(id.into()),
            parent_session: None,
        })
    };
    let hook_msg = json_obj([
        ("role", "hookMessage".into()),
        ("content", "from a hook".into()),
        ("timestamp", 1.into()),
    ]);
    let body = vec![json_obj([
        ("type", "message".into()),
        ("id", "abc12345".into()),
        ("parentId", JsonValue::Null),
        ("timestamp", "t".into()),
        ("message", hook_msg),
    ])];

    let headerless =
        SessionManager::in_memory(env(), "/project", opts("restored-session"), Some(body.clone()))
            .unwrap();
    assert_eq!(headerless.session_id(), "restored-session");
    assert_eq!(field(headerless.header().unwrap(), "cwd"), &JsonValue::from("/project"));
    assert_eq!(
        field(field(headerless.entries()[0], "message"), "role"),
        &JsonValue::from("hookMessage")
    );

    let mut with_header = vec![json_obj([
        ("type", "session".into()),
        ("version", 2.into()),
        ("id", "stored-session".into()),
        ("timestamp", "t".into()),
        ("cwd", "/stored".into()),
    ])];
    with_header.extend(body);

    let mgr =
        SessionManager::in_memory(env(), "/project", opts("ignored"), Some(with_header)).unwrap();
    assert_eq!(mgr.session_id(), "stored-session");
    assert_eq!(field(mgr.header().unwrap(), "cwd"), &JsonValue::from("/stored"));
    assert_eq!(field(mgr.header().unwrap(), "version"), &JsonValue::from(3));
    assert_eq!(field(field(mgr.entries()[0], "message"), "role"), &JsonValue::from("custom"));
    assert_eq!(field(mgr.entries()[0], "id"), &JsonValue::from("abc12345"));

    let empty =
        SessionManager::in_memory(env(), "/project", opts("empty-session"), Some(vec![])).unwrap();
    assert_eq!(empty.session_id(), "empty-session");
    assert!(empty.entries().is_empty());
    assert_eq!(empty.leaf_id(), None);
}

fn is_uuid_v7(id: &str) -> bool {
    let bytes = id.as_bytes();
    id.len() == 36
        && [8, 13, 18, 23].iter().all(|idx| bytes[*idx] == b'-')
        && bytes[14] == b'7'
        && matches!(bytes[19], b'8' | b'9' | b'a' | b'b')
        && id
            .chars()
            .filter(|ch| *ch != '-')
            .all(|ch| ch.is_ascii_hexdigit() && !ch.is_ascii_uppercase())
}

#[test]
fn session_ids_validated_or_uuid_v7() {
    let mut mgr = mem();
    assert!(is_uuid_v7(mgr.session_id()));
    assert_eq!(field(mgr.header().unwrap(), "id"), &JsonValue::from(mgr.session_id()));

    for good in ["my-custom-id", "abc-123_def.456"] {
        mgr.new_session(Some(NewSessionOptions {
            id: Some(good.into()),
            parent_session: None,
        }))
        .unwrap();
        assert_eq!(mgr.session_id(), good);
    }

    for bad in [
        "", "-abc", "abc-", "_abc", "abc_", ".abc", "abc.", "abc/def", "abc\\def", "abc def",
    ] {
        let err = mgr
            .new_session(Some(NewSessionOptions {
                id: Some(bad.into()),
                parent_session: None,
            }))
            .unwrap_err();
        assert!(
            err.to_string()
                .starts_with("Session id must be non-empty, contain only alphanumeric characters"),
            "{bad}"
        );
    }

    mgr.new_session(Some(NewSessionOptions {
        id: None,
        parent_session: Some("parent.jsonl".into()),
    }))
    .unwrap();
    assert!(is_uuid_v7(mgr.session_id()));
    assert_eq!(field(mgr.header().unwrap(), "parentSession"), &JsonValue::from("parent.jsonl"));
}

#[test]
fn created_and_forked_file_names() {
    let (_dir, path) = tmp("names");
    let opts = Some(NewSessionOptions {
        id: Some("created-session-id".into()),
        parent_session: None,
    });
    let mgr = SessionManager::create(env(), &path, Some(&path), opts).unwrap();
    let file = mgr.session_file().unwrap().rsplit('/').next().unwrap().to_string();
    assert!(
        file.ends_with("Z_created-session-id.jsonl")
            && file.len() == "2025-01-01T00-00-00-000Z_created-session-id.jsonl".len()
    );
    assert!(!fs::exists(mgr.session_file().unwrap()).unwrap());

    let source = format!("{path}/source.jsonl");
    let header = format!(
        "{{\"type\":\"session\",\"version\":3,\"id\":\"src\",\"timestamp\":\"t\",\"cwd\":\"{path}\"}}\n"
    );
    fs::write(&source, header).unwrap();

    let forked = SessionManager::fork_from(env(), &source, &path, Some(&path), None).unwrap();
    assert!(is_uuid_v7(field(forked.header().unwrap(), "id").as_str().unwrap()));
    assert_eq!(
        field(forked.header().unwrap(), "parentSession"),
        &JsonValue::from(source.as_str())
    );
}

#[test]
fn load_entries_repairs_only_sessions() {
    let (_dir, path) = tmp("repair");
    let write_file = |name: &str, content: &str| {
        let full = format!("{path}/{name}");
        fs::write(&full, content).unwrap();
        full
    };

    let missing = format!("{path}/nonexistent.jsonl");
    assert!(load_entries_from_file(&SystemEnv, &missing).unwrap().is_empty());

    let empty = write_file("empty.jsonl", "");
    assert!(load_entries_from_file(&SystemEnv, &empty).unwrap().is_empty());

    let no_hdr = write_file("no-header.jsonl", "{\"type\":\"message\",\"id\":\"1\"}\n");
    assert!(load_entries_from_file(&SystemEnv, &no_hdr).unwrap().is_empty());

    let bad_json = write_file("malformed.jsonl", "not json\n");
    assert!(load_entries_from_file(&SystemEnv, &bad_json).unwrap().is_empty());

    let header = concat!(
        "{\"type\":\"session\",\"id\":\"abc\",",
        "\"timestamp\":\"2025-01-01T00:00:00Z\",\"cwd\":\"/tmp\"}\n"
    );
    let message = concat!(
        "{\"type\":\"message\",\"id\":\"1\",\"parentId\":null,",
        "\"timestamp\":\"2025-01-01T00:00:01Z\",",
        "\"message\":{\"role\":\"user\",\"content\":\"hi\",\"timestamp\":1}}"
    );
    let mixed = load_entries_from_file(
        &SystemEnv,
        &write_file("mixed.jsonl", &format!("{header}not valid json\n{message}\n")),
    )
    .unwrap();
    assert_eq!(mixed.len(), 2);

    let unterminated = write_file("unterminated.jsonl", &format!("{header}{message}"));
    assert_eq!(load_entries_from_file(&SystemEnv, &unterminated).unwrap().len(), 2);
    assert_eq!(fs::read_to_string(&unterminated).unwrap(), format!("{header}{message}\n"));

    let tail = write_file("malformed-tail.jsonl", &format!("{header}{{\"type\":\"message\""));
    assert_eq!(load_entries_from_file(&SystemEnv, &tail).unwrap().len(), 1);
    assert_eq!(fs::read_to_string(&tail).unwrap(), format!("{header}{{\"type\":\"message\"\n"));

    let invalid = write_file("invalid.jsonl", "{\"type\":\"message\",\"id\":\"1\"}");
    assert!(load_entries_from_file(&SystemEnv, &invalid).unwrap().is_empty());
    assert_eq!(fs::read_to_string(&invalid).unwrap(), "{\"type\":\"message\",\"id\":\"1\"}");
}

#[test]
fn open_reads_cwd_past_prefixes() {
    let (_dir, path) = tmp("prefix");
    let stored = format!("{path}/stored-project");
    let write_case = |name: &str, prefix: &str, id: &str| {
        let full = format!("{path}/{name}.jsonl");
        let line = format!(
            "{prefix}{{\"type\":\"session\",\"version\":3,\"id\":\"{id}\",\
             \"timestamp\":\"2025-01-01T00:00:00Z\",\"cwd\":\"{stored}\"}}\n"
        );
        fs::write(&full, line).unwrap();
        full
    };

    let big = "a".repeat(1024 * 1024 + 1);
    let mid = "a".repeat(8192);
    let cases = [
        (write_case("blank", "\n  \n", "leading-blank"), "leading-blank"),
        (write_case("malformed", "not json\n{broken json\n", "leading-malformed"), "leading-malformed"),
        (write_case("multi", "", &mid), mid.as_str()),
        (write_case("large-header", "", &big), big.as_str()),
        (
            write_case("large-prefix", &format!("{}\n", "x".repeat(1024 * 1024 + 1)), "large-prefix"),
            "large-prefix",
        ),
    ];

    for (file, expected_id) in &cases {
        for cwd_override in [None, Some(format!("{path}/override"))] {
            let mgr = SessionManager::open(env(), file, Some(&path), cwd_override.as_deref()).unwrap();
            assert_eq!(mgr.session_id(), *expected_id);
            assert_eq!(mgr.cwd(), cwd_override.unwrap_or_else(|| stored.clone()));
        }
    }
}

#[test]
fn open_inits_empty_and_refuses_other() {
    let (_dir, path) = tmp("empty");
    let empty = format!("{path}/empty.jsonl");
    fs::write(&empty, "").unwrap();

    let mgr = SessionManager::open(env(), &empty, Some(&path), None).unwrap();
    assert_eq!(mgr.session_file(), Some(empty.as_str()));
    let lines: Vec<JsonValue> = fs::read_to_string(&empty)
        .unwrap()
        .lines()
        .map(parse_json)
        .collect();
    assert_eq!(lines.len(), 1);
    assert_eq!(field(&lines[0], "type"), &JsonValue::from("session"));
    assert_eq!(field(&lines[0], "id"), &JsonValue::from(mgr.session_id()));

    let again = SessionManager::open(env(), &empty, Some(&path), None).unwrap();
    assert_eq!(again.session_id(), mgr.session_id());

    let bad_files = [
        (
            "no-header.jsonl",
            "{\"type\":\"message\",\"id\":\"abc\",\"parentId\":\"orphaned\",\
             \"timestamp\":\"2025-01-01T00:00:00Z\",\
             \"message\":{\"role\":\"assistant\",\"content\":\"test\"}}\n",
        ),
        ("not-a-session.log", "{\"type\":\"event\",\"data\":\"not a session\"}\n"),
    ];
    for (name, content) in bad_files {
        let file = format!("{path}/{name}");
        fs::write(&file, content).unwrap();
        let err = SessionManager::open(env(), &file, Some(&path), None).unwrap_err();
        assert_eq!(err.to_string(), format!("Session file is not a valid ultron session: {file}"));
        assert_eq!(fs::read_to_string(&file).unwrap(), content);
    }
}

fn set_mtime(path: &str, ms: u64) {
    let when = UNIX_EPOCH + Duration::from_millis(ms);
    fs::File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(when)
        .unwrap();
}

#[test]
fn most_recent_skips_invalid_and_filters() {
    let (_dir, path) = tmp("recent");
    assert_eq!(find_most_recent_session(&SystemEnv, &path, None), None);
    assert_eq!(find_most_recent_session(&SystemEnv, &format!("{path}/nonexistent"), None), None);

    fs::write(format!("{path}/file.txt"), "hello").unwrap();
    fs::write(format!("{path}/invalid.jsonl"), "{\"type\":\"message\"}\n").unwrap();
    fs::write(format!("{path}/oversized.jsonl"), "x".repeat(1024 * 1024 + 1)).unwrap();
    assert_eq!(find_most_recent_session(&SystemEnv, &path, None), None);

    let write_sess = |name: &str, cwd: &str, mtime: u64| {
        let full = format!("{path}/{name}");
        fs::write(
            &full,
            format!("{{\"type\":\"session\",\"id\":\"{name}\",\"timestamp\":\"t\",\"cwd\":\"{cwd}\"}}\n"),
        )
        .unwrap();
        set_mtime(&full, mtime);
        full
    };
    let first = write_sess("a.jsonl", &format!("{path}/project-a"), 1_000_000);
    let second = write_sess("b.jsonl", &format!("{path}/project-b"), 2_000_000);
    set_mtime(&format!("{path}/invalid.jsonl"), 3_000_000);

    assert_eq!(find_most_recent_session(&SystemEnv, &path, None), Some(second.clone()));
    assert_eq!(
        find_most_recent_session(&SystemEnv, &path, Some(&format!("{path}/project-a"))),
        Some(first)
    );
    assert_eq!(
        find_most_recent_session(&SystemEnv, &path, Some(&format!("{path}/project-b"))),
        Some(second)
    );
}

#[test]
fn flat_dir_lists_by_cwd() {
    let (_dir, path) = tmp("flat");
    let make = |cwd: &str, label: &str| {
        let mut mgr = SessionManager::create(env(), cwd, Some(&path), None).unwrap();
        mgr.append_message(user(label)).unwrap();
        mgr.append_message(assistant(&format!("reply to {label}"))).unwrap();
        mgr.session_file().unwrap().to_string()
    };
    let first = make(&format!("{path}/project-a"), "from A");
    let second = make(&format!("{path}/project-b"), "from B");
    set_mtime(&first, 1_000_000);
    set_mtime(&second, 2_000_000);

    let env_box = TestEnv("/nonexistent-agent-dir".into());
    let current: Vec<String> = list_sessions(&env_box, &format!("{path}/project-a"), Some(&path))
        .unwrap()
        .into_iter()
        .map(|info| info.path)
        .collect();
    assert_eq!(current, std::slice::from_ref(&first));

    let mut all: Vec<String> = list_all_sessions(&env_box, Some(&path))
        .into_iter()
        .map(|info| info.path)
        .collect();
    all.sort();
    let mut expected = vec![first, second];
    expected.sort();
    assert_eq!(all, expected);
}

#[test]
fn session_info_modified_uses_last_msg() {
    let (_dir, path) = tmp("modified");
    let file = format!("{path}/s.jsonl");
    let header = "{\"type\":\"session\",\"version\":3,\"id\":\"s\",\
                  \"timestamp\":\"2025-01-01T00:00:00.000Z\",\"cwd\":\"/tmp\"}\n";
    fs::write(&file, header).unwrap();

    let mut mgr = SessionManager::open(env(), &file, None, None).unwrap();
    let mut message = assistant("later");
    message
        .as_object_mut()
        .unwrap()
        .insert("timestamp".into(), 1_700_000_123_456_i64.into());
    mgr.append_message(message).unwrap();

    let env_box = TestEnv("/nonexistent-agent-dir".into());
    let info = list_sessions(&env_box, "/tmp", Some(&path)).unwrap();
    assert_eq!(info[0].modified, Some(1_700_000_123_456));
    assert_eq!(info[0].created, Some(1_735_689_600_000));
}

fn tool_result(text: &str) -> JsonValue {
    let block = json_obj([("type", "text".into()), ("text", text.into())]);
    json_obj([
        ("role", "toolResult".into()),
        ("toolCallId", "call-1".into()),
        ("toolName", "read".into()),
        ("content", JsonValue::Array(vec![block])),
        ("details", json_obj([("path", "large.txt".into())])),
        ("isError", true.into()),
        ("timestamp", 1.into()),
    ])
}

#[test]
fn context_edits_omit_and_latest_wins() {
    let mut chain = Chain::default();
    chain.message(user("request"));
    let asst_id = chain.message(assistant("partial"));
    let res_id = chain.message(tool_result("raw output"));
    chain.edit(&asst_id, JsonValue::Null);
    chain.edit(&res_id, JsonValue::Null);

    let mgr = chain.manager();
    assert_eq!(
        mgr.branch_entries(None)
            .iter()
            .filter(|entry| field(entry, "type") == &JsonValue::from("message"))
            .count(),
        3
    );
    assert_eq!(roles(&mgr.build_session_projection().messages), ["user"]);
    assert_eq!(field(mgr.entry(&res_id).unwrap(), "message"), &tool_result("raw output"));

    let mut chain2 = Chain::default();
    let target = chain2.message(assistant("original"));
    let first_block = json_obj([("type", "text".into()), ("text", "first".into())]);
    let restored_block = json_obj([("type", "text".into()), ("text", "restored".into())]);
    chain2.edit(&target, json_obj([("content", JsonValue::Array(vec![first_block]))]));
    chain2.edit(&target, JsonValue::Null);
    chain2.edit(&target, json_obj([("content", JsonValue::Array(vec![restored_block]))]));

    let mgr2 = chain2.manager();
    let projected = &mgr2.build_session_projection().messages[0];
    assert_eq!(text_of(projected), "restored");
    assert_eq!(field(field(projected, "usage"), "totalTokens"), &JsonValue::from(2));
    assert_eq!(text_of(field(mgr2.entry(&target).unwrap(), "message")), "original");
}

#[test]
fn edits_are_branch_relative() {
    let mut chain = Chain::default();
    let target = chain.message(user("original"));
    chain.edit(&target, json_obj([("content", "edited".into())]));
    let mut mgr = chain.manager();
    assert_eq!(text_of(&mgr.build_session_projection().messages[0]), "edited");
    mgr.branch(&target).unwrap();
    assert_eq!(text_of(&mgr.build_session_projection().messages[0]), "original");

    let mut chain2 = Chain::default();
    chain2.message(user("summarized"));
    let kept = chain2.message(user("original retained"));
    chain2.compaction("summary", Some(&kept));
    chain2.edit(&kept, json_obj([("content", "edited retained".into())]));
    let shown: Vec<String> = chain2
        .manager()
        .build_session_projection()
        .messages
        .iter()
        .map(|msg| {
            msg.get("summary")
                .and_then(JsonValue::as_str)
                .map_or_else(|| text_of(msg), str::to_string)
        })
        .collect();
    assert_eq!(shown, ["summary", "edited retained"]);
}

#[test]
fn repeated_compactions_show_newest() {
    let mut chain = Chain::default();
    chain.message(user("discarded"));
    chain.compaction("exact handoff", None);
    chain.message(user("after"));
    let shown: Vec<String> = chain
        .manager()
        .build_session_projection()
        .messages
        .iter()
        .map(|msg| {
            msg.get("summary")
                .and_then(JsonValue::as_str)
                .map_or_else(|| text_of(msg), str::to_string)
        })
        .collect();
    assert_eq!(shown, ["exact handoff", "after"]);

    let mut chain2 = Chain::default();
    chain2.message(user("summarized first"));
    let kept = chain2.message(user("retained"));
    chain2.compaction("first summary", Some(&kept));
    chain2.message(assistant("after first compaction"));
    chain2.compaction("second summary", Some(&kept));
    let summaries: Vec<JsonValue> = chain2
        .manager()
        .build_session_projection()
        .messages
        .iter()
        .filter_map(|msg| msg.get("summary").cloned())
        .collect();
    assert_eq!(summaries, [JsonValue::from("second summary")]);
}

#[test]
fn listing_orders_by_locale_compare() {
    // ICU sorts "_" before "-", so descending is a-b, a_b. Equal activity keeps that order.
    let (_dir, path) = tmp("locale");
    let header = "{\"type\":\"session\",\"version\":3,\"id\":\"s\",\
                  \"timestamp\":\"2025-01-01T00:00:00.000Z\",\"cwd\":\"/tmp\"}\n";
    for name in ["a_b.jsonl", "a-b.jsonl"] {
        fs::write(format!("{path}/{name}"), header).unwrap();
    }
    let env_box = TestEnv("/nonexistent-agent-dir".into());
    let names: Vec<String> = list_sessions(&env_box, "/tmp", Some(&path))
        .unwrap()
        .into_iter()
        .map(|info| info.path.rsplit('/').next().unwrap().to_string())
        .collect();
    assert_eq!(names, ["a-b.jsonl", "a_b.jsonl"]);
}

#[test]
fn mtime_fallback_uses_node_mtime_ms() {
    // Node's mtimeMs is sec * 1e3 + nsec / 1e6, which TimeClip truncates to ...000.
    let (_dir, path) = tmp("mtime");
    let file = format!("{path}/s.jsonl");
    let header = "{\"type\":\"session\",\"version\":3,\"id\":\"s\",\
                  \"timestamp\":\"not a date\",\"cwd\":\"/tmp\"}\n";
    fs::write(&file, header).unwrap();

    let when = UNIX_EPOCH + Duration::new(1_735_689_600, 999_810);
    fs::File::options()
        .write(true)
        .open(&file)
        .unwrap()
        .set_modified(when)
        .unwrap();

    let env_box = TestEnv("/nonexistent-agent-dir".into());
    let info = list_sessions(&env_box, "/tmp", Some(&path)).unwrap();
    assert_eq!(info[0].modified, Some(1_735_689_600_000));
}

/// An [`Env`] with its own home and cwd.
struct Placed;

impl Env for Placed {
    fn now_ms(&mut self) -> i64 {
        SystemEnv.now_ms()
    }

    fn random_uuid(&mut self) -> String {
        SystemEnv.random_uuid()
    }

    fn session_id(&mut self) -> String {
        SystemEnv.session_id()
    }

    fn agent_dir(&self) -> String {
        "/nonexistent-agent-dir".into()
    }

    fn home(&self) -> String {
        "/env-home".into()
    }

    fn cwd(&self) -> String {
        "/env-cwd".into()
    }
}

#[test]
fn paths_resolve_against_env_home_cwd() {
    assert_eq!(
        session_file::default_session_dir_path(&Placed, "proj", "~/agent"),
        "/env-home/agent/sessions/--env-cwd-proj--"
    );
}
