//! Session names, the run journal's frame encoder, and the lane a resumed session keeps.

use crate::common::TempDir;
use session_journal::names::{self, auto_name, clean_title, normalize_session_name, resolve_resume};
use session_journal::run::{self, FrameEncoder};
use session_journal::{SessionRepo, TestClock};
use ultron_json::{JsonMap as Map, JsonValue as Value, json_object};

fn repo(dir: &std::path::Path) -> SessionRepo {
    SessionRepo::new(dir, TestClock::shared(1_790_000_000_000, 1))
}

#[test]
fn auto_name_rules() {
    assert_eq!(auto_name("Fix the login bug").as_deref(), Some("Fix the login bug"));
    assert_eq!(
        auto_name("\n\n   \n  second line wins\nthird").as_deref(),
        Some("second line wins")
    );
    assert_eq!(
        auto_name("/review @src/a.rs @b.md tighten   the\tparser").as_deref(),
        Some("tighten the parser")
    );
    assert_eq!(
        auto_name("## **Plan** the `migration` > now").as_deref(),
        Some("Plan the migration > now")
    );
    assert_eq!(
        auto_name("> - 1. quoted list item").as_deref(),
        Some("quoted list item")
    );
    let long_prompt =
        "Investigate why the session journal grows quadratically when frames are written";
    assert_eq!(
        auto_name(long_prompt).as_deref(),
        Some("Investigate why the session journal grows…")
    );
    let unbroken = "x".repeat(80);
    assert_eq!(auto_name(&unbroken), Some(format!("{}…", "x".repeat(50))));
    assert_eq!(
        auto_name("exactly fifty characters long, no cut needed here!"),
        Some("exactly fifty characters long, no cut needed here!".into())
    );
    assert_eq!(auto_name("/skill:diagram-it"), None);
    assert_eq!(auto_name("   \n\t"), None);
    assert_eq!(auto_name("@file.txt"), None);
}

#[test]
fn clean_title_rules() {
    assert_eq!(clean_title("\"Fix Login Tests.\"").as_deref(), Some("Fix Login Tests"));
    assert_eq!(
        clean_title("**Refactor the parser**\nextra").as_deref(),
        Some("Refactor the parser")
    );
    assert_eq!(
        clean_title("Title: Session journal port!").as_deref(),
        Some("Session journal port")
    );
    assert_eq!(clean_title("“Quoted   words”").as_deref(), Some("Quoted words"));
    let long = "word ".repeat(20);
    assert_eq!(clean_title(&long).map(|t| t.chars().count() <= 60), Some(true));
    assert_eq!(
        clean_title(&long).as_deref(),
        Some("word word word word word word word word word word word word")
    );
    assert_eq!(clean_title("  \n"), None);
    assert_eq!(clean_title("\"...\""), None);
    assert_eq!(normalize_session_name("  a  "), Some("a".into()));
    assert_eq!(normalize_session_name("\u{feff} \u{a0}"), None);
}

#[test]
fn user_name_wins_over_automatic() {
    let dir = TempDir::new("user-name");
    let repo = repo(dir.path());
    let mut session = repo.create("/w", None, None).unwrap();
    assert_eq!(
        names::apply_auto_name(&mut session, "Fix the cache")
            .unwrap()
            .as_deref(),
        Some("Fix the cache")
    );
    assert!(names::is_automatic(&session));
    assert!(names::replace_auto_name(&mut session, "Cache Fix").unwrap());
    assert_eq!(session.name().as_deref(), Some("Cache Fix"));
    assert!(names::is_automatic(&session));
    names::set_user_name(&mut session, Some("  Mine ")).unwrap();
    assert!(!names::is_automatic(&session));
    assert!(
        !names::replace_auto_name(&mut session, "Late Title").unwrap(),
        "a late title never replaces a user name"
    );
    assert_eq!(session.name().as_deref(), Some("Mine"));
    assert_eq!(names::apply_auto_name(&mut session, "another prompt").unwrap(), None);

    let mut other = repo.create("/w", None, None).unwrap();
    names::apply_auto_name(&mut other, "first").unwrap();
    other.set_name(Some("from typescript")).unwrap();
    assert!(!names::replace_auto_name(&mut other, "title").unwrap());

    let mut talked = repo.create("/w", None, None).unwrap();
    talked
        .commit(&[session_journal::Write::set("ultron.branch.tip", "main", Value::Null)])
        .unwrap();
    talked
        .append_message(
            "main",
            json_object!("role" => "user", "content" => "hi", "timestamp" => 1),
        )
        .unwrap();
    assert_eq!(names::apply_auto_name(&mut talked, "later prompt").unwrap(), None);

    drop((session, other, talked));
    let listed = names::list_sessions(dir.path(), "/w");
    let by_name: Vec<(Option<String>, bool)> = listed
        .iter()
        .map(|s| (s.name.clone(), s.automatic_name))
        .collect();
    assert!(by_name.contains(&(Some("Mine".into()), false)));
    assert!(by_name.contains(&(Some("from typescript".into()), false)));
    assert!(by_name.contains(&(None, false)));
}

#[test]
fn resume_selector_resolution() {
    let dir = TempDir::new("resume-sel");
    let repo = repo(dir.path());
    let make = |id: &str, name: Option<&str>| {
        let mut s = repo.create("/w", Some(id), None).unwrap();
        names::set_user_name(&mut s, name).unwrap();
    };
    make("aaaa-1", Some("Alpha"));
    make("bbbb-1", Some("beta"));
    make("bbbb-2", Some("Beta"));
    make("cccc-1", None);

    let mut sessions = names::list_sessions(dir.path(), "/w");
    sessions.sort_by_key(|s| std::cmp::Reverse(s.metadata.created_at));
    let id = |s: &str| resolve_resume(&sessions, s).map(|x| x.metadata.id.clone());
    assert_eq!(id("cccc-1"), Ok("cccc-1".into()));
    assert_eq!(id("alpha"), Ok("aaaa-1".into()));
    assert_eq!(id("BETA"), Ok("bbbb-2".into()), "most recent of two equal names");
    assert_eq!(id("al"), Ok("aaaa-1".into()));
    assert_eq!(id("cc"), Ok("cccc-1".into()));
    assert_eq!(
        id("b"),
        Err("Session selector 'b' is ambiguous; matches: bbbb-2 (Beta), bbbb-1 (beta)".into())
    );
    let expected_err = concat!(
        "No session found matching 'zeta' in this directory. ",
        "Named sessions: bbbb-2 (Beta), bbbb-1 (beta), aaaa-1 (Alpha)",
    );
    assert_eq!(id("zeta"), Err(expected_err.into()));
}

fn push_content(message: &mut Value, item: Value) {
    message
        .get_mut("content")
        .unwrap()
        .as_array_mut()
        .unwrap()
        .push(item);
}

fn replay(frames: &[Value]) -> Value {
    let mut message = Value::Null;
    let mut json_args: Vec<String> = Vec::new();
    for frame in frames {
        let index = frame.get("contentIndex").and_then(Value::as_u64).unwrap_or(0) as usize;
        match frame.get("type").and_then(Value::as_str).unwrap() {
            "start" => message = frame.get("partial").cloned().unwrap(),
            "text_start" | "thinking_start" => {
                push_content(&mut message, frame.get("content").cloned().unwrap());
            }
            "text_delta" => {
                let item = message.get_mut("content").unwrap().as_array_mut().unwrap();
                let slot = item[index].as_object_mut().unwrap();
                let text = slot.get("text").and_then(Value::as_str).unwrap().to_string();
                let delta = frame.get("delta").and_then(Value::as_str).unwrap();
                slot.insert("text".into(), Value::from(text + delta));
            }
            "text_end" => {
                let item = message.get_mut("content").unwrap().as_array_mut().unwrap();
                let slot = item[index].as_object_mut().unwrap();
                slot.insert("text".into(), frame.get("content").cloned().unwrap());
            }
            "toolcall_start" => {
                push_content(&mut message, frame.get("toolCall").cloned().unwrap());
                json_args.resize(index + 1, String::new());
            }
            "toolcall_delta" => {
                json_args[index].push_str(frame.get("delta").and_then(Value::as_str).unwrap());
            }
            "toolcall_end" => {
                let args = frame.get("arguments").unwrap();
                assert_eq!(&ultron_json::parse(&json_args[index]).unwrap(), args);
                let item = message.get_mut("content").unwrap().as_array_mut().unwrap();
                item[index]
                    .as_object_mut()
                    .unwrap()
                    .insert("arguments".into(), args.clone());
            }
            other => panic!("unexpected frame {other}"),
        }
    }
    message
}

#[test]
fn frames_replay_to_message() {
    let partial = |content: Value| {
        json_object!(
            "role" => "assistant",
            "content" => content,
            "api" => "anthropic-messages",
            "provider" => "anthropic",
            "model" => "m",
            "usage" => json_object!("input" => 1),
            "stopReason" => "stop",
            "timestamp" => 5,
        )
    };
    let call = |args: Value| {
        json_object!("type" => "toolCall", "id" => "c1", "name" => "rlm", "arguments" => args)
    };
    let text_part = |t: &str| json_object!("type" => "text", "text" => t);
    let empty_arr = || Value::Array(Vec::new());
    let events = [
        json_object!("type" => "start", "partial" => partial(empty_arr())),
        json_object!(
            "type" => "text_start",
            "contentIndex" => 0,
            "partial" => partial(Value::Array(vec![text_part("")])),
        ),
        json_object!(
            "type" => "text_delta",
            "contentIndex" => 0,
            "delta" => "Hel",
            "partial" => partial(Value::Array(vec![text_part("Hel")])),
        ),
        json_object!(
            "type" => "text_delta",
            "contentIndex" => 0,
            "delta" => "lo",
            "partial" => partial(Value::Array(vec![text_part("Hello")])),
        ),
        json_object!(
            "type" => "text_end",
            "contentIndex" => 0,
            "content" => "Hello",
            "partial" => partial(Value::Array(vec![text_part("Hello")])),
        ),
        json_object!(
            "type" => "toolcall_start",
            "contentIndex" => 1,
            "partial" => partial(Value::Array(vec![text_part("Hello"), call(Value::Object(Map::new()))])),
        ),
        json_object!(
            "type" => "toolcall_delta",
            "contentIndex" => 1,
            "delta" => "{\"code\":",
            "partial" => partial(empty_arr()),
        ),
        json_object!(
            "type" => "toolcall_delta",
            "contentIndex" => 1,
            "delta" => "",
            "partial" => partial(empty_arr()),
        ),
        json_object!(
            "type" => "toolcall_delta",
            "contentIndex" => 1,
            "delta" => "\"1+1\"}",
            "partial" => partial(empty_arr()),
        ),
        json_object!(
            "type" => "toolcall_end",
            "contentIndex" => 1,
            "toolCall" => call(json_object!("code" => "1+1")),
            "partial" => partial(empty_arr()),
        ),
        json_object!("type" => "done", "reason" => "toolUse", "message" => partial(empty_arr())),
    ];
    let mut encoder = FrameEncoder::default();
    let frames: Vec<Value> = events.iter().filter_map(|e| encoder.encode(e)).collect();
    assert_eq!(frames.len(), 9, "frames: {frames:#?}");
    assert_eq!(
        frames[0].get("partial").and_then(|p| p.get("stopReason")),
        Some(&Value::from("pending"))
    );
    let message = replay(&frames);
    assert_eq!(
        message.get("content"),
        Some(&Value::Array(vec![
            text_part("Hello"),
            call(json_object!("code" => "1+1")),
        ]))
    );
    assert_eq!(FrameEncoder::default().encode(&events[2]), None);
}

#[test]
fn ensure_lane_keeps_resumed_lane() {
    let dir = TempDir::new("ensure-lane");
    let repo = repo(dir.path());
    let mut session = repo.create("/w", None, None).unwrap();
    let first = run::lane_config("anthropic", "a", "high", &["rlm"]);
    assert_eq!(run::ensure_lane(&mut session, &first).unwrap(), first);
    let path = session.metadata().path.clone();
    let lines = || std::fs::read_to_string(&path).unwrap().lines().count();
    let before = lines();
    let other = run::lane_config("groq", "b", "off", &["rlm"]);
    assert_eq!(run::ensure_lane(&mut session, &other).unwrap(), first);
    assert_eq!(lines(), before);
    let tools = run::lane_config("groq", "b", "off", &["rlm", "extra"]);
    let config = run::ensure_lane(&mut session, &tools).unwrap();
    assert_eq!(config, run::lane_config("anthropic", "a", "high", &["rlm", "extra"]));
    assert_eq!(lines(), before + 1);
}

#[test]
fn record_turn_writes_one_root() {
    let dir = TempDir::new("record-turn");
    let mut session = repo(dir.path()).create("/w", None, None).unwrap();
    let call = json_object!(
        "kind" => "model",
        "taskId" => "t",
        "usage" => json_object!("totalTokens" => 1200, "cost" => 0.01),
        "settledAt" => 5,
    );

    let roots: Map = (0..300)
        .map(|i| {
            let id = format!("job:{i:04}");
            let root = json_object!(
                "rootId" => id.as_str(),
                "startedAt" => 1,
                "deadlineAt" => Value::Null,
                "reservations" => Value::Array(Vec::new()),
                "calls" => Value::Array(vec![call.clone(), call.clone(), call.clone()]),
            );
            (id, root)
        })
        .collect();

    session
        .commit(&[session_journal::Write::set(
            "ultron.usage",
            "root",
            json_object!("version" => 1, "roots" => Value::Object(roots)),
        )])
        .unwrap();

    let config = run::lane_config("anthropic", "a", "high", &["rlm"]);
    let prompt = json_object!(
        "role" => "user",
        "content" => Value::Array(vec![json_object!("type" => "text", "text" => "hi")]),
        "timestamp" => 1,
    );
    let mut run = run::Run::admit(&mut session, config, run::default_settings(), prompt).unwrap();

    let path = session.metadata().path.clone();
    let size = || std::fs::metadata(&path).unwrap().len();
    let message = json_object!(
        "role" => "assistant",
        "usage" => json_object!("totalTokens" => 10, "cost" => json_object!("total" => 0.5)),
    );
    run.record_turn(&mut session, &message).unwrap();

    let before = size();
    for _ in 1..20 {
        run.record_turn(&mut session, &message).unwrap();
    }
    let per_response = (size() - before) / 19;
    assert!(per_response < 1000, "{per_response} bytes appended per response");

    let reopened = repo(dir.path()).open(session.metadata()).unwrap();
    let document = session_journal::ledger::read(&reopened).unwrap();
    let roots_obj = document.get("roots").unwrap().as_object().unwrap();
    let ids: Vec<&String> = roots_obj.keys().collect();
    assert_eq!(ids.len(), 301);
    assert_eq!((ids[0].as_str(), ids[299].as_str()), ("job:0000", "job:0299"));
    assert!(ids[300].starts_with("turn:"), "{}", ids[300]);
    assert_eq!(
        roots_obj.get("job:0123").unwrap().get("calls"),
        Some(&Value::Array(vec![call.clone(), call.clone(), call]))
    );
    let turn_turns = roots_obj.get(ids[300].as_str()).unwrap().get("turns").unwrap();
    assert_eq!(turn_turns.get("count"), Some(&Value::from(20)));
    assert_eq!(turn_turns.get("cost").and_then(Value::as_f64), Some(10.0));
    assert_eq!(
        reopened.value("ultron.usage", "root"),
        Some(&json_object!("version" => 1, "roots" => Value::Object(Map::new())))
    );
}

#[test]
fn ledger_appends_call_and_folds_root() {
    use session_journal::ledger;
    let dir = TempDir::new("ledger-fold");
    let mut session = repo(dir.path()).create("/w", None, None).unwrap();
    let call = |i: usize| {
        json_object!(
            "kind" => "model",
            "taskId" => format!("t{i}"),
            "usage" => json_object!("totalTokens" => 1200),
        )
    };
    let root = |calls: usize| {
        json_object!(
            "rootId" => "job:a",
            "startedAt" => 1,
            "deadlineAt" => Value::Null,
            "reservations" => Value::Array(Vec::new()),
            "calls" => Value::Array((0..calls).map(call).collect()),
        )
    };
    let document = |calls: usize| {
        json_object!(
            "version" => 1,
            "roots" => json_object!("job:a" => root(calls), "job:b" => root(2)),
        )
    };
    let none = std::collections::BTreeSet::new();
    let path = session.metadata().path.clone();
    let size = || std::fs::metadata(&path).unwrap().len();
    let mut grew = Vec::new();
    for calls in [200, 201, 202] {
        let before = size();
        let writes = ledger::writes(&session, &document(calls), &none);
        session.commit(&writes).unwrap();
        grew.push(size() - before);
    }
    assert!(grew[0] > 10_000 && grew[1] < 300 && grew[2] < 300, "{grew:?}");
    assert_eq!(ledger::read(&session).unwrap(), document(202));

    let after = json_object!(
        "version" => 1,
        "roots" => json_object!("job:b" => root(2)),
        "history" => json_object!("roots" => 1),
    );
    let writes = ledger::writes(&session, &after, &["job:a".to_string()].into());
    session.commit(&writes).unwrap();
    let reopened = repo(dir.path()).open(session.metadata()).unwrap();
    assert_eq!(ledger::read(&reopened).unwrap(), after);
    let all = ledger::read_all(&reopened).unwrap();
    let all_roots = all.get("roots").unwrap().as_object().unwrap();
    assert_eq!(all_roots.get("job:a"), Some(&root(202)));
    assert_eq!(all_roots.keys().collect::<Vec<_>>(), ["job:a", "job:b"]);
}
