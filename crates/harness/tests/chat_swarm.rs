//! The swarm items (rewriteplan "Swarm design items") as durable host operations: persistent children
//! (`rlm.spawn(keep=True)` + `rlm.ask`), the agent registry and routing, durable peer messages, and the session's
//! task board and notes. Operations are called the way a cell's host requests reach them; durability is checked
//! across reopen on SQLite and JSONL.

use crate::chat_support;
use crate::support;
use crate::support::JsonAt;

use std::sync::{Arc, Mutex};

use ai_types::Message;
use chat_support::*;
use durable::{ConversationId, ConversationOwnership, SubmissionStatus, TaskId, TaskStatus};
use harness::chat::faux::{FauxStep, rlm_call, text_message};
use harness::chat::host_ops::HostOps;
use harness::chat::{CellCall, CellResult, ChatHarness, SubmissionDraft};
use harness::scheduler::Cancel;
use support::*;
use ultron_json::{JsonMap as Map, JsonValue as Value};

fn op(ops: &HostOps, kind: &str, value: Value, call: &CellCall) -> Result<Value, String> {
    let payload: Map = value.as_object().unwrap().clone();
    ops.handle(kind, &payload, call, &Cancel::new())
        .expect("a host operation")
}

/// A request as the cell of `conversation` makes it.
fn call_from(conversation: ConversationId) -> CellCall {
    CellCall {
        conversation_id: conversation,
        task_id: TaskId(0),
        call_id: "c".into(),
        name: "rlm".into(),
        arguments: json!({ "code": "" }),
    }
}

fn route_message(
    context: &ai_types::TranscriptContext,
    answer: fn(&str) -> String,
) -> Result<ai_types::AssistantMessage, harness::scheduler::HarnessError> {
    let users: Vec<String> = context
        .messages
        .iter()
        .filter(|message| matches!(message, Message::User(_)))
        .filter_map(text_of)
        .collect();
    let answered = context
        .messages
        .iter()
        .any(|message| matches!(message, Message::ToolResult(_)));
    if users.first().map(String::as_str) == Some("go") {
        return Ok(if answered {
            text_message("done")
        } else {
            rlm_call("delegate", "c1")
        });
    }
    let last = users.last().map_or_default(String::as_str);
    Ok(text_message(&answer(last)))
}

/// Faux responses routed by conversation: the root (first user `go`) runs `delegate` then says `done`; a child
/// answers its brief and each follow-up with `answer(question)`.
fn route(setup: &Setup, answer: fn(&str) -> String) {
    let steps = (0..60)
        .map(|_| FauxStep::factory(move |context, _, _| route_message(context, answer)))
        .collect();
    setup.faux.set_responses(steps);
}

fn child_answer(question: &str) -> String {
    match question {
        "You own the parser." => "I know the parser.".into(),
        other => format!("re: {other}"),
    }
}

fn delegate(
    setup: &Setup,
    body: impl Fn(&HostOps, &CellCall, &Cancel) -> Result<CellResult, String> + Send + Sync + 'static,
) {
    setup.cells.script(
        "delegate",
        Script {
            body: Some(Arc::new(body)),
            ..Script::default()
        },
    );
}

fn spawn_kept(setup: &Setup, handle: Arc<Mutex<Option<Value>>>) {
    delegate(setup, move |ops, call, signal| {
        let payload = |value: Value| value.as_object().unwrap().clone();
        let spawn_args = payload(json!({
            "prompt": "You own the parser.",
            "kwargs": { "name": "parser" },
            "keep": true
        }));
        let spawned = ops.handle("rlm.spawn", &spawn_args, call, signal).unwrap()?;
        let collected = ops
            .handle(
                "rlm.collect",
                &payload(json!({ "selectors": [spawned.at("rlm_child_id")] })),
                call,
                signal,
            )
            .unwrap()?;
        *handle.lock().unwrap() = Some(spawned);
        Ok(CellResult::text(collected.to_string()))
    });
}

fn child_task(handle: &Arc<Mutex<Option<Value>>>) -> TaskId {
    TaskId(
        handle
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .at("rlm_child_id")
            .as_str()
            .unwrap()
            .parse()
            .unwrap(),
    )
}

#[test]
fn persistent_child_reopen() {
    {
        let backend = Backend::Replay;
        let storage = Controlled::new(backend);
        let setup = Setup::new();
        route(&setup, child_answer);
        let handle: Arc<Mutex<Option<Value>>> = Arc::default();
        spawn_kept(&setup, handle.clone());

        let (chat, root) = open_chat(storage.clone(), &setup);
        assert_eq!(
            root.submit(SubmissionDraft::input("go"))
                .unwrap()
                .wait(&bg())
                .unwrap()
                .status,
            SubmissionStatus::Done
        );

        let child = child_task(&handle);
        // The kept child answered its brief and stays alive as a background task of the root conversation.
        let record = chat.get_task(child).unwrap().unwrap();
        assert!(record.background);
        assert_eq!(record.owner, None);
        let result = json!({ "status": "succeeded", "value": "I know the parser." });
        assert_matches(
            &js(&record.state),
            json!({
                "status": "running",
                "checkpoint": { "phase": "idle", "result": result }
            }),
        );

        chat.wait_for_idle(&bg()).unwrap();
        let ops = HostOps::new(chat.clone());
        let asked = op(
            &ops,
            "rlm.ask",
            json!({ "child": child.0.to_string(), "question": "And the lexer?" }),
            &call_from(root.id),
        )
        .unwrap();
        assert_eq!(
            asked,
            json!({ "id": child.0.to_string(), "status": "succeeded", "value": "re: And the lexer?" })
        );
        chat.close().unwrap();

        // After a restart the child is still there, with its context: the follow-up is its third user message.
        let (chat, root) = open_chat(storage.reopen(), &setup);
        chat.resume().unwrap();
        let ops = HostOps::new(chat.clone());
        let asked = op(
            &ops,
            "rlm.ask",
            json!({ "child": child.0.to_string(), "question": "Still there?" }),
            &call_from(root.id),
        )
        .unwrap();
        assert_eq!(asked.at("value").as_str(), Some("re: Still there?"));
        let conversation = ConversationId(
            js(&chat.get_task(child).unwrap().unwrap().state)
                .at("checkpoint")
                .at("conversation")
                .as_u64()
                .unwrap(),
        );
        let child_conversation = chat.conversation(conversation).unwrap().unwrap();
        assert_eq!(
            transcript(&child_conversation.entries().unwrap()),
            [
                "ultron.user:You own the parser.",
                "ultron.assistant:I know the parser.",
                "ultron.user:And the lexer?",
                "ultron.assistant:re: And the lexer?",
                "ultron.user:Still there?",
                "ultron.assistant:re: Still there?",
            ]
        );
        // The caller's context grew only by its own turn; the child's transcript stays in the child.
        assert!(
            !transcript(&root.entries().unwrap())
                .iter()
                .any(|entry| entry.contains("lexer"))
        );
        // Cancelling ends it.
        assert_eq!(
            op(
                &ops,
                "rlm.cancel",
                json!({ "selector": child.0.to_string() }),
                &call_from(root.id)
            )
            .unwrap(),
            json!({ "cancelled": true })
        );
        assert_eq!(
            chat.wait_for_task(child, &bg()).unwrap().state.status(),
            TaskStatus::Terminal
        );
        let ended = op(
            &ops,
            "rlm.ask",
            json!({ "child": child.0.to_string(), "question": "?" }),
            &call_from(root.id),
        );
        assert_eq!(
            ended.unwrap_err(),
            format!("Subagent {} has ended", child.0)
        );
        chat.close().unwrap();
    }
}

fn route_stuck_message(
    context: &ai_types::TranscriptContext,
    signal: &Cancel,
) -> Result<ai_types::AssistantMessage, harness::scheduler::HarnessError> {
    let users: Vec<String> = context
        .messages
        .iter()
        .filter(|message| matches!(message, Message::User(_)))
        .filter_map(text_of)
        .collect();
    let answered = context
        .messages
        .iter()
        .any(|message| matches!(message, Message::ToolResult(_)));
    if users.first().map(String::as_str) == Some("go") {
        return Ok(if answered {
            text_message("done")
        } else {
            rlm_call("delegate", "c1")
        });
    }
    let last = users.last().map_or_default(String::as_str);
    if last == "Stuck?" {
        return Err(signal.wait());
    }
    Ok(text_message(&child_answer(last)))
}

#[test]
fn ask_timeout_when_child_hangs() {
    let setup = Setup::new();
    // As `route`, but the follow-up "Stuck?" is never answered: the request blocks until it is cancelled.
    let steps = (0..20)
        .map(|_| FauxStep::factory(move |context, _, signal| route_stuck_message(context, signal)))
        .collect();
    setup.faux.set_responses(steps);
    let handle: Arc<Mutex<Option<Value>>> = Arc::default();
    spawn_kept(&setup, handle.clone());
    let (chat, root) = open_chat(Controlled::new(Backend::Replay), &setup);
    root.submit(SubmissionDraft::input("go"))
        .unwrap()
        .wait(&bg())
        .unwrap();
    let child = child_task(&handle);
    chat.wait_for_idle(&bg()).unwrap();
    let ops = HostOps::new(chat.clone());
    let started = std::time::Instant::now();
    let asked = op(
        &ops,
        "rlm.ask",
        json!({ "child": child.0.to_string(), "question": "Stuck?", "timeout_ms": 200 }),
        &call_from(root.id),
    )
    .unwrap();
    // Well under the default ask timeout: the call's own `timeout_ms` bounded the wait.
    assert!(started.elapsed() < HANG_GUARD);
    assert_eq!(asked.at("status").as_str(), Some("timeout"), "{asked}");
    assert_eq!(asked.at("id").as_str(), Some(child.0.to_string().as_str()));
    assert!(
        asked
            .at("error")
            .as_str()
            .unwrap()
            .contains("it is still working on the question"),
        "{asked}"
    );
    // It names the call that stops the child (`rlm.cancel(id)` from Python is a cell cancel, not a child's).
    assert!(
        asked.at("error").as_str().unwrap().ends_with(&format!(
            "or stop it with `await rlm.delete_subagent(\"{}\")`.",
            child.0
        )),
        "{asked}"
    );
    // Only the wait ended: the child is still running, with the question in its conversation.
    assert_ne!(
        chat.get_task(child).unwrap().unwrap().state.status(),
        TaskStatus::Terminal
    );
    // The suggested call stops it (`rlm.delete_subagent(selector)` sends `{"selector": id}`).
    op(
        &ops,
        "rlm.delete_subagent",
        json!({ "selector": child.0.to_string() }),
        &call_from(root.id),
    )
    .unwrap();
    chat.wait_for_task(child, &bg()).unwrap();
    chat.close().unwrap();
}

#[test]
fn refuses_to_ask_ordinary_child() {
    each_backend(|backend| {
        let setup = Setup::new();
        route(&setup, child_answer);
        let asked: Arc<Mutex<Option<String>>> = Arc::default();
        let sink = asked.clone();
        delegate(&setup, move |ops, call, signal| {
            let payload = |value: Value| value.as_object().unwrap().clone();
            let spawned = ops
                .handle(
                    "rlm.spawn",
                    &payload(json!({ "prompt": "brief", "kwargs": { "name": "once" } })),
                    call,
                    signal,
                )
                .unwrap()?;
            let error = ops
                .handle(
                    "rlm.ask",
                    &payload(json!({ "child": spawned.at("rlm_child_id"), "question": "more?" })),
                    call,
                    signal,
                )
                .unwrap()
                .unwrap_err();
            *sink.lock().unwrap() = Some(error);
            Ok(CellResult::text("ok"))
        });
        let (chat, root) = open_chat(Controlled::new(backend), &setup);
        root.submit(SubmissionDraft::input("go"))
            .unwrap()
            .wait(&bg())
            .unwrap();
        let error = asked.lock().unwrap().clone().unwrap();
        assert!(
            error.ends_with("is not persistent; spawn it with keep=True to ask it follow-ups"),
            "{error}"
        );
        chat.close().unwrap();
    });
}

fn conversations(chat: &ChatHarness, count: usize) -> Vec<ConversationId> {
    (0..count)
        .map(|_| {
            chat.create_conversation(ConversationOwnership::Ownerless, None)
                .unwrap()
                .id
        })
        .collect()
}

#[test]
fn registers_agents_and_routes() {
    {
        let backend = Backend::Replay;
        let storage = Controlled::new(backend);
        let setup = Setup::new();
        setup.fix_clock(5);
        let (chat, _) = open_chat(storage.clone(), &setup);
        let ops = HostOps::new(chat.clone());
        let [lexer, docs] = conversations(&chat, 2)[..] else {
            unreachable!()
        };
        op(
            &ops,
            "swarm.register",
            json!({
                "name": "lexer-agent",
                "topics": ["tokenizer", "lexer"],
                "files": ["src/lexer.rs"],
                "work": "fixed the string escape bug"
            }),
            &call_from(lexer),
        )
        .unwrap();
        op(
            &ops,
            "swarm.register",
            json!({ "name": "docs-agent", "topics": ["documentation"], "files": ["README.md"] }),
            &call_from(docs),
        )
        .unwrap();
        // A second registration merges.
        let merged = op(
            &ops,
            "swarm.register",
            json!({ "topics": ["lexer", "unicode"], "work": "audited unicode identifiers" }),
            &call_from(lexer),
        )
        .unwrap();
        assert_eq!(
            merged,
            json!({
                "name": "lexer-agent",
                "agent": {
                    "topics": ["tokenizer", "lexer", "unicode"],
                    "files": ["src/lexer.rs"],
                    "recent": ["fixed the string escape bug", "audited unicode identifiers"],
                    "conversation": lexer.0,
                    "updatedAt": 5,
                },
            })
        );
        chat.close().unwrap();

        let (chat, root) = open_chat(storage.reopen(), &setup);
        let ops = HostOps::new(chat.clone());
        let routed = op(
            &ops,
            "swarm.route",
            json!({ "query": "Why does src/lexer.rs reject unicode?" }),
            &call_from(root.id),
        )
        .unwrap();
        let names: Vec<&str> = routed
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| entry.at("name").as_str().unwrap())
            .collect();
        assert_eq!(names, ["lexer-agent"]);
        // src/lexer.rs is a file (2), unicode a topic (2) and recent work (1).
        assert_eq!(routed.idx(0).at("score").as_u64(), Some(5));
        let routed = op(
            &ops,
            "swarm.route",
            json!({ "query": "update the documentation in README.md" }),
            &call_from(root.id),
        )
        .unwrap();
        assert_eq!(routed.idx(0).at("name").as_str(), Some("docs-agent"));
        assert_eq!(routed.as_array().unwrap().len(), 1);
        assert_eq!(
            op(
                &ops,
                "swarm.route",
                json!({ "query": "weather" }),
                &call_from(root.id)
            )
            .unwrap(),
            json!([])
        );
        chat.close().unwrap();
    }
}

#[test]
fn registers_children_with_brief() {
    each_backend(|backend| {
        let setup = Setup::new();
        route(&setup, child_answer);
        let handle: Arc<Mutex<Option<Value>>> = Arc::default();
        spawn_kept(&setup, handle.clone());

        let (chat, root) = open_chat(Controlled::new(backend), &setup);
        root.submit(SubmissionDraft::input("go"))
            .unwrap()
            .wait(&bg())
            .unwrap();

        let ops = HostOps::new(chat.clone());
        let agents = op(&ops, "swarm.agents", json!({}), &call_from(root.id)).unwrap();
        let child = child_task(&handle);
        assert_matches(
            agents.at("parser"),
            json!({ "recent": ["You own the parser."], "child": child.0.to_string() }),
        );
        let routed = op(
            &ops,
            "swarm.route",
            json!({ "query": "who owns the parser" }),
            &call_from(root.id),
        )
        .unwrap();
        assert_eq!(routed.idx(0).at("name").as_str(), Some("parser"));
        op(
            &ops,
            "rlm.cancel",
            json!({ "selector": child.0.to_string() }),
            &call_from(root.id),
        )
        .unwrap();
        chat.close().unwrap();
    });
}

#[test]
fn delivers_peer_messages() {
    {
        let backend = Backend::Replay;
        let storage = Controlled::new(backend);
        let setup = Setup::new();
        setup.fix_clock(9);
        let (chat, root) = open_chat(storage.clone(), &setup);
        let ops = HostOps::new(chat.clone());
        let [a, b] = conversations(&chat, 2)[..] else {
            unreachable!()
        };
        op(
            &ops,
            "swarm.register",
            json!({ "name": "alice" }),
            &call_from(a),
        )
        .unwrap();
        op(
            &ops,
            "swarm.register",
            json!({ "name": "bob" }),
            &call_from(b),
        )
        .unwrap();
        assert_eq!(
            op(
                &ops,
                "swarm.send",
                json!({ "to": "bob", "text": "lexer is yours" }),
                &call_from(a)
            )
            .unwrap(),
            json!({ "id": 1, "woke": false })
        );
        op(
            &ops,
            "swarm.send",
            json!({ "to": "bob", "text": "ping" }),
            &call_from(root.id),
        )
        .unwrap();
        chat.close().unwrap();

        let (chat, _) = open_chat(storage.reopen(), &setup);
        let ops = HostOps::new(chat.clone());
        assert_eq!(
            op(&ops, "swarm.inbox", json!({}), &call_from(b)).unwrap(),
            json!([
                { "id": 1, "from": "alice", "text": "lexer is yours", "at": 9, "read": false },
                { "id": 2, "from": "root", "text": "ping", "at": 9, "read": false },
            ])
        );
        // Read once: they are marked read in the same commit.
        assert_eq!(
            op(&ops, "swarm.inbox", json!({}), &call_from(b)).unwrap(),
            json!([])
        );
        assert_eq!(
            op(&ops, "swarm.inbox", json!({ "all": true }), &call_from(b))
                .unwrap()
                .as_array()
                .unwrap()
                .len(),
            2
        );
        assert_eq!(
            op(&ops, "swarm.inbox", json!({}), &call_from(a)).unwrap(),
            json!([])
        );
        chat.close().unwrap();
    }
}

#[test]
fn wakes_persistent_child() {
    each_backend(|backend| {
        let setup = Setup::new();
        route(&setup, child_answer);
        let handle: Arc<Mutex<Option<Value>>> = Arc::default();
        spawn_kept(&setup, handle.clone());
        let (chat, root) = open_chat(Controlled::new(backend), &setup);
        root.submit(SubmissionDraft::input("go"))
            .unwrap()
            .wait(&bg())
            .unwrap();
        let ops = HostOps::new(chat.clone());
        assert_eq!(
            op(
                &ops,
                "swarm.send",
                json!({ "to": "parser", "text": "rebase on main", "wake": true }),
                &call_from(root.id)
            )
            .unwrap(),
            json!({ "id": 1, "woke": true })
        );
        let child = child_task(&handle);
        let conversation = ConversationId(
            js(&chat.get_task(child).unwrap().unwrap().state)
                .at("checkpoint")
                .at("conversation")
                .as_u64()
                .unwrap(),
        );
        let child_conversation = chat.conversation(conversation).unwrap().unwrap();
        child_conversation.wait_for_idle(&bg()).unwrap();
        let entries = transcript(&child_conversation.entries().unwrap());
        assert_eq!(
            entries[entries.len() - 2..],
            [
                "ultron.user:Message from root: rebase on main",
                "ultron.assistant:re: Message from root: rebase on main"
            ]
        );
        op(
            &ops,
            "rlm.cancel",
            json!({ "selector": child.0.to_string() }),
            &call_from(root.id),
        )
        .unwrap();
        chat.close().unwrap();
    });
}

#[test]
fn durable_board_exclusive_claims() {
    {
        let backend = Backend::Replay;
        let storage = Controlled::new(backend);
        let setup = Setup::new();
        setup.fix_clock(3);
        let (chat, root) = open_chat(storage.clone(), &setup);
        let ops = HostOps::new(chat.clone());
        let [a, b] = conversations(&chat, 2)[..] else {
            unreachable!()
        };
        op(
            &ops,
            "swarm.register",
            json!({ "name": "alice" }),
            &call_from(a),
        )
        .unwrap();
        op(
            &ops,
            "swarm.register",
            json!({ "name": "bob" }),
            &call_from(b),
        )
        .unwrap();
        assert_eq!(
            op(
                &ops,
                "board.add",
                json!({ "title": "fix lexer", "detail": "escapes" }),
                &call_from(root.id)
            )
            .unwrap(),
            json!({
                "id": 1,
                "title": "fix lexer",
                "status": "open",
                "by": "root",
                "notes": [],
                "updatedAt": 3,
                "detail": "escapes"
            })
        );
        op(
            &ops,
            "board.add",
            json!({ "title": "write docs" }),
            &call_from(root.id),
        )
        .unwrap();
        assert_matches(
            &op(&ops, "board.claim", json!({ "id": 1 }), &call_from(a)).unwrap(),
            json!({ "status": "claimed", "owner": "alice" }),
        );
        assert_eq!(
            op(&ops, "board.claim", json!({ "id": 1 }), &call_from(b)).unwrap_err(),
            "Board task 1 is claimed by alice"
        );
        chat.close().unwrap();

        let (chat, root) = open_chat(storage.reopen(), &setup);
        let ops = HostOps::new(chat.clone());
        assert_matches(
            &op(
                &ops,
                "board.update",
                json!({ "id": 1, "status": "done", "note": "merged" }),
                &call_from(a),
            )
            .unwrap(),
            json!({
                "status": "done",
                "owner": "alice",
                "notes": [{ "by": "alice", "text": "merged", "at": 3 }]
            }),
        );
        assert_eq!(
            op(&ops, "board.claim", json!({ "id": 1 }), &call_from(b)).unwrap_err(),
            "Board task 1 is done"
        );
        let open: Vec<Value> = op(
            &ops,
            "board.list",
            json!({ "status": "open" }),
            &call_from(root.id),
        )
        .unwrap()
        .as_array()
        .unwrap()
        .iter()
        .map(|task| task.at("title").clone())
        .collect();
        assert_eq!(open, [json!("write docs")]);
        assert_eq!(
            op(&ops, "board.list", json!({}), &call_from(root.id))
                .unwrap()
                .as_array()
                .unwrap()
                .len(),
            2
        );
        assert_eq!(
            op(
                &ops,
                "board.update",
                json!({ "id": 7 }),
                &call_from(root.id)
            )
            .unwrap_err(),
            "No board task 7"
        );
        chat.close().unwrap();
    }
}

/// Board moves follow one rule: `board.update` to `claimed` makes the caller the owner (it set no owner), only the
/// owner (or the root) releases, finishes or drops a claimed task, and a finished or dropped task stays so.
#[test]
fn board_status_transition_rule() {
    let storage = Controlled::new(Backend::Replay);
    let setup = Setup::new();
    setup.fix_clock(3);
    let (chat, root) = open_chat(storage, &setup);
    let ops = HostOps::new(chat.clone());
    let [a, b] = conversations(&chat, 2)[..] else {
        unreachable!()
    };
    op(
        &ops,
        "swarm.register",
        json!({ "name": "alice" }),
        &call_from(a),
    )
    .unwrap();
    op(
        &ops,
        "swarm.register",
        json!({ "name": "bob" }),
        &call_from(b),
    )
    .unwrap();
    for title in ["one", "two", "three"] {
        op(
            &ops,
            "board.add",
            json!({ "title": title }),
            &call_from(root.id),
        )
        .unwrap();
    }
    let update = |id: u64, status: &str, from: ConversationId| {
        op(
            &ops,
            "board.update",
            json!({ "id": id, "status": status }),
            &call_from(from),
        )
    };
    // A claim through `board.update` has an owner.
    assert_matches(
        &update(1, "claimed", a).unwrap(),
        json!({ "status": "claimed", "owner": "alice" }),
    );
    // Another agent can neither finish, drop, release nor take it.
    for status in ["done", "dropped", "open", "claimed"] {
        assert_eq!(
            update(1, status, b).unwrap_err(),
            "Board task 1 is claimed by alice",
            "{status}"
        );
    }
    // The owner finishes it; a finished task is not reopened or claimed again, by anyone.
    assert_matches(
        &update(1, "done", a).unwrap(),
        json!({ "status": "done", "owner": "alice" }),
    );
    for (status, from) in [("open", a), ("claimed", b), ("dropped", root.id)] {
        assert_eq!(
            update(1, status, from).unwrap_err(),
            "Board task 1 is done",
            "{status}"
        );
    }
    // A dropped task stays dropped.
    update(2, "dropped", b).unwrap();
    assert_eq!(
        update(2, "claimed", a).unwrap_err(),
        "Board task 2 is dropped"
    );
    // The root settles a claim its holder left; a release clears the owner.
    op(&ops, "board.claim", json!({ "id": 3 }), &call_from(b)).unwrap();
    let released = update(3, "open", root.id).unwrap();
    assert_eq!(released.at("status").as_str(), Some("open"));
    assert!(released.get("owner").is_none(), "{released}");
    chat.close().unwrap();
}

#[test]
fn shared_notes_refuses_stale_writer() {
    {
        let backend = Backend::Replay;
        let storage = Controlled::new(backend);
        let setup = Setup::new();
        let (chat, root) = open_chat(storage.clone(), &setup);
        let ops = HostOps::new(chat.clone());
        let [a] = conversations(&chat, 1)[..] else {
            unreachable!()
        };
        op(
            &ops,
            "swarm.register",
            json!({ "name": "alice" }),
            &call_from(a),
        )
        .unwrap();
        assert_eq!(
            op(&ops, "notes.read", json!({}), &call_from(root.id)).unwrap(),
            json!({ "text": "", "version": 0 })
        );
        op(
            &ops,
            "notes.append",
            json!({ "text": "plan: split the lexer" }),
            &call_from(root.id),
        )
        .unwrap();
        assert_eq!(
            op(
                &ops,
                "notes.append",
                json!({ "text": "lexer split done" }),
                &call_from(a)
            )
            .unwrap(),
            json!({ "version": 2 })
        );
        chat.close().unwrap();

        let (chat, root) = open_chat(storage.reopen(), &setup);
        let ops = HostOps::new(chat.clone());
        assert_eq!(
            op(&ops, "notes.read", json!({}), &call_from(root.id)).unwrap(),
            json!({ "text": "[root] plan: split the lexer\n[alice] lexer split done\n", "version": 2 })
        );
        assert_eq!(
            op(
                &ops,
                "notes.write",
                json!({ "text": "rewritten", "expect_version": 1 }),
                &call_from(root.id)
            )
            .unwrap_err(),
            "The notes changed (version 2, expected 1); read them again"
        );
        assert_eq!(
            op(
                &ops,
                "notes.write",
                json!({ "text": "rewritten", "expect_version": 2 }),
                &call_from(root.id)
            )
            .unwrap(),
            json!({ "version": 3 })
        );
        assert_eq!(
            op(&ops, "notes.read", json!({}), &call_from(root.id))
                .unwrap()
                .at("text")
                .as_str(),
            Some("rewritten")
        );
        chat.close().unwrap();
    }
}

/// `rlm.spawn(keep=True, ...)` as `swarm_api.py` sends it (`keep` at the payload's top level): a persistent child is
/// a child conversation in the session's directory, so `worktree=`, `worktree_setup=`, `depth=`, `fork=` and `cwd=` are
/// refused with what to do instead, never silently dropped (the handle used to say `"worktree": null`), and no child
/// is started; their unset values (False, None, 0) are accepted.
fn keep_option_cases() -> [Value; 7] {
    [
        json!({ "name": "w", "worktree": true }),
        json!({ "name": "w", "worktree": "auto" }),
        json!({ "name": "w", "worktree_setup": { "link": [] } }),
        json!({ "name": "w", "depth": 1 }),
        json!({ "name": "w", "fork": true }),
        json!({ "name": "w", "cwd": "repo" }),
        json!({
            "name": "ok",
            "worktree": false,
            "depth": 0,
            "fork": false,
            "worktree_setup": null
        }),
    ]
}

#[test]
fn refuses_unsupported_keep_options() {
    each_backend(|backend| {
        let setup = Setup::new();
        route(&setup, child_answer);
        let seen: Arc<Mutex<Vec<Result<Value, String>>>> = Arc::default();
        let sink = seen.clone();
        delegate(&setup, move |ops, call, signal| {
            for kwargs in keep_option_cases() {
                let args = json!({
                    "prompt": "You own the parser.",
                    "kwargs": kwargs,
                    "keep": true
                });
                let map = args.as_object().unwrap();
                let spawned = ops.handle("rlm.spawn", map, call, signal).unwrap();
                sink.lock().unwrap().push(spawned);
            }
            let listed = ops
                .handle("rlm.list_subagents", &Map::new(), call, signal)
                .unwrap();
            sink.lock().unwrap().push(listed);

            Ok(CellResult::text("ok"))
        });

        let (chat, root) = open_chat(Controlled::new(backend), &setup);
        root.submit(SubmissionDraft::input("go"))
            .unwrap()
            .wait(&bg())
            .unwrap();
        let seen = seen.lock().unwrap().clone();
        assert_eq!(seen.len(), 8);
        for (result, key) in seen.iter().zip([
            "worktree",
            "worktree",
            "worktree_setup",
            "depth",
            "fork",
            "cwd",
        ]) {
            let expected = format!(
                concat!(
                    "rlm.spawn(keep=True) does not support {key}=: ",
                    "a persistent child works in the session's directory ",
                    "without a worktree, nested subagents or a forked conversation; ",
                    "drop {key}= or spawn without keep=True"
                ),
                key = key
            );
            assert_eq!(result.as_ref().unwrap_err(), &expected);
        }
        let accepted = seen[6].as_ref().unwrap();
        assert_eq!(accepted.at("name").as_str(), Some("ok"), "{accepted}");
        // Only the accepted spawn started a child.
        let listed = seen[7].as_ref().unwrap();
        let names: Vec<&Value> = listed
            .at("subagents")
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c.at("name"))
            .collect();
        assert_eq!(names, [&json!("ok")], "{listed}");
        chat.close().unwrap();
    });
}
