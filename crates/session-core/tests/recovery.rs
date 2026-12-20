//! Recovery of a session whose worker died mid-run (crate::recovery). The crashed journals are written by the
//! same run journal the worker uses (session_journal::run), stopped where a SIGKILL would leave them; settling
//! must leave a journal that reopens idle, keeps every committed entry, settles in-flight work as the TypeScript
//! harness does (`drive/recovery.ts`: interrupted assistant from the committed frame prefix, no provider call, no
//! cell replay) and hands back queued messages.

use crate::common::JsonExt;
use ultron_json::{JsonValue as Value};
use session_core::recovery::{
    CONTINUE_PROMPT, INTERRUPTED_ASSISTANT, INTERRUPTED_CELL, MAX_RECOVERY_DEPTH, RECOVERY_DEPTH, Recovered,
    interrupted_assistant, reduce_frames, settle,
};
use session_journal::ns::LANE_STATE;
use session_journal::ns::{OP_META, OP_RESULT, OP_STATE, OP_TOOL_ARGS, PENDING_ENTRY, PENDING_FRAMES};
use session_journal::run::Run;
use session_journal::run::{self};
use session_journal::{Session, SessionRepo, TestClock, Write};

fn repo(dir: &std::path::Path) -> SessionRepo {
    SessionRepo::new(dir, TestClock::shared(1_790_000_000_000, 1))
}

fn user(text: &str) -> Value {
    json!({"role": "user", "content": [{"type": "text", "text": text}], "timestamp": 1})
}

fn admit(session: &mut Session, prompt: Value) -> Run {
    let config = run::lane_config("anthropic", "claude-sonnet-4-5", "medium", &["rlm"]);
    Run::admit(session, config, run::default_settings(), prompt).unwrap()
}

fn partial(content: Value) -> Value {
    json!({"role": "assistant", "content": content, "api": "anthropic-messages", "provider": "anthropic",
        "model": "claude-sonnet-4-5", "usage": {"input": 3, "output": 1}, "stopReason": "pending", "timestamp": 2})
}

/// The messages of the session's `main` branch, in order.
fn branch(session: &Session) -> Vec<Value> {
    session
        .branch_entries("main")
        .unwrap()
        .into_iter()
        .map(|e| e.at("message").clone())
        .collect()
}

fn reopened(dir: &std::path::Path, session: &Session) -> Session {
    repo(dir).open(session.metadata()).unwrap()
}

#[test]
fn session_core_recovery_settles_an_interrupted_stream_from_its_committed_frames() {
    let dir = crate::common::tempdir().unwrap();
    let mut session = repo(dir.path()).create("/w", None, None).unwrap();
    let mut run = admit(&mut session, user("hi"));
    run.begin_assistant(&mut session, 1000, 200_000).unwrap();
    let text = |t: &str| json!([{"type": "text", "text": t}]);
    for event in [
        json!({"type": "start", "partial": partial(json!([]))}),
        json!({"type": "text_start", "contentIndex": 0, "partial": partial(text(""))}),
        json!({"type": "text_delta", "contentIndex": 0, "delta": "Hel", "partial": partial(text("Hel"))}),
        json!({"type": "text_delta", "contentIndex": 0, "delta": "lo", "partial": partial(text("Hello"))}),
    ] {
        run.stream_event(&mut session, &event).unwrap();
    }
    // The held delta frame's window passed: its owner committed it (`flush_held`).
    run.flush_held(&mut session).unwrap();
    let operation = run.operation_id().to_string();
    // The worker died here (SIGKILL: nothing else is written).
    drop(run);
    let mut session = reopened(dir.path(), &session);
    let recovered = settle(&mut session).unwrap();
    assert_eq!(
        recovered,
        Recovered {
            operation_id: Some(operation.clone()),
            status: Some("failed".into()),
            resume: true,
            depth: 0,
            interrupted_calls: 0,
            queued: Vec::new(),
        }
    );
    let messages = branch(&session);
    assert_eq!(messages.len(), 2);
    assert_eq!(messages[0].at("content").idx(0).at("text").as_str(), Some("hi"));
    let assistant = &messages[1];
    assert_eq!(*(assistant.at("content")), json!([{"type": "text", "text": "Hello"}]));
    assert_eq!(assistant.at("stopReason").as_str(), Some("error"));
    assert_eq!(assistant.at("errorMessage").as_str(), Some(INTERRUPTED_ASSISTANT));
    assert_eq!(assistant.at("usage").at("totalTokens").as_u64(), Some(0));
    assert_eq!(assistant.at("provider").as_str(), Some("anthropic"));
    let result = session.value(OP_RESULT, &operation).unwrap();
    assert_eq!(result.at("status").as_str(), Some("failed"));
    assert_eq!(result.at("error").at("code").as_str(), Some("interrupted"));
    assert!(session.value(OP_META, &operation).is_none());
    assert!(session.value(OP_STATE, &operation).is_none());
    assert!(
        session.state().lists().iter().all(|(ns, _, _)| ns != PENDING_FRAMES),
        "the frames are dropped with the settled response"
    );
    assert_eq!(
        session.value(LANE_STATE, "main").unwrap(),
        &json!({"currentOperationId": null, "lastOperationId": operation, "inbox": []})
    );
    // The settled journal reopens idle and settling again finds nothing.
    let mut again = reopened(dir.path(), &session);
    assert_eq!(branch(&again).len(), 2);
    assert_eq!(settle(&mut again).unwrap(), Recovered::default());
}

#[test]
fn session_core_recovery_gives_running_cells_unknown_outcomes_and_keeps_finished_ones() {
    let dir = crate::common::tempdir().unwrap();
    let mut session = repo(dir.path()).create("/w", None, None).unwrap();
    let mut run = admit(&mut session, user("work"));
    run.begin_assistant(&mut session, 1000, 200_000).unwrap();
    let calls = json!([
        {"type": "text", "text": "Two cells."},
        {"type": "toolCall", "id": "call_a", "name": "rlm", "arguments": {"code": "1"}},
        {"type": "toolCall", "id": "call_b", "name": "rlm", "arguments": {"code": "2"}},
    ]);
    let mut answer = partial(calls);
    answer.set("stopReason", json!("toolUse"));
    assert!(run.commit_assistant(&mut session, answer).unwrap());
    run.tool_started(&mut session, "call_a", json!({"code": "1"})).unwrap();
    run.tool_started(&mut session, "call_b", json!({"code": "2"})).unwrap();
    let done = json!({"role": "toolResult", "toolCallId": "call_a", "toolName": "rlm",
        "content": [{"type": "text", "text": "1"}], "isError": false, "timestamp": 3});
    run.tool_finished(&mut session, "call_a", done.clone()).unwrap();
    let operation = run.operation_id().to_string();
    drop(run);
    let mut session = reopened(dir.path(), &session);
    let recovered = settle(&mut session).unwrap();
    assert_eq!(recovered.interrupted_calls, 1);
    assert!(recovered.resume);
    let messages = branch(&session);
    let roles: Vec<&str> = messages.iter().map(|m| m.at("role").as_str().unwrap()).collect();
    assert_eq!(roles, ["user", "assistant", "toolResult", "toolResult"]);
    assert_eq!(messages[2], done, "a cell that finished keeps its result");
    let lost = &messages[3];
    assert_eq!(lost.at("toolCallId").as_str(), Some("call_b"));
    assert_eq!(lost.at("toolName").as_str(), Some("rlm"));
    assert_eq!(lost.at("isError").as_bool(), Some(true));
    assert_eq!(*(lost.at("content")), json!([{"type": "text", "text": INTERRUPTED_CELL}]));
    assert!(session.state().scan_values(PENDING_ENTRY, "").is_empty());
    assert!(session.state().scan_values(OP_TOOL_ARGS, &operation).is_empty());
    assert_eq!(
        session.branch_tip("main").flatten(),
        session.state().entries().last().unwrap().at("id")
            .as_str()
            .map(str::to_string)
    );
}

#[test]
fn session_core_recovery_completes_an_answered_run_and_aborts_a_cancelled_one() {
    let dir = crate::common::tempdir().unwrap();
    // The final answer committed; only the terminal transaction was lost.
    let mut session = repo(dir.path()).create("/w", None, None).unwrap();
    let mut run = admit(&mut session, user("q"));
    run.begin_assistant(&mut session, 1000, 200_000).unwrap();
    let mut answer = partial(json!([{"type": "text", "text": "A."}]));
    answer.set("stopReason", json!("stop"));
    assert!(!run.commit_assistant(&mut session, answer).unwrap());
    let operation = run.operation_id().to_string();
    drop(run);
    let recovered = settle(&mut session).unwrap();
    assert_eq!(recovered.status.as_deref(), Some("completed"));
    assert!(!recovered.resume);
    let result = session.value(OP_RESULT, &operation).unwrap();
    assert_eq!(result.at("status").as_str(), Some("completed"));
    assert!(result.get("error").is_none());
    assert_eq!(branch(&session).len(), 2);

    // A cancel request was journaled before the worker died.
    let other = crate::common::tempdir().unwrap();
    let mut cancelled = repo(other.path()).create("/w", None, None).unwrap();
    let mut run = admit(&mut cancelled, user("stop me"));
    run.begin_assistant(&mut cancelled, 1000, 200_000).unwrap();
    run.request_cancel(&mut cancelled, 5).unwrap();
    drop(run);
    let recovered = settle(&mut cancelled).unwrap();
    assert_eq!(recovered.status.as_deref(), Some("aborted"));
    assert!(!recovered.resume);
    // The in-flight request still becomes an (empty) interrupted message.
    let messages = branch(&cancelled);
    assert_eq!(messages[1].at("errorMessage").as_str(), Some(INTERRUPTED_ASSISTANT));
    assert_eq!(*(messages[1].at("content")), json!([]));
    assert_eq!(messages[1].at("model").as_str(), Some("claude-sonnet-4-5"));
}

#[test]
fn session_core_recovery_hands_back_queued_messages_and_stops_resuming_after_repeated_crashes() {
    let dir = crate::common::tempdir().unwrap();
    let mut session = repo(dir.path()).create("/w", None, None).unwrap();
    let mut prompt = user(CONTINUE_PROMPT);
    prompt.set(RECOVERY_DEPTH, json!(MAX_RECOVERY_DEPTH));
    let mut run = admit(&mut session, prompt);
    // A follow-up waits in the lane's inbox, as the session actor enqueues it.
    let follow = user("and then this");
    let mut lane = session.value(LANE_STATE, "main").unwrap().clone();
    lane.set("inbox", json!([{"entryId": "q-1", "kind": "followUp"}]));
    run.set_inbox(lane.at("inbox").clone());
    session
        .commit(&[
            Write::set(PENDING_ENTRY, "q-1", json!({"type": "message", "payload": follow})),
            Write::set(LANE_STATE, "main", lane),
        ])
        .unwrap();
    drop(run);
    let recovered = settle(&mut session).unwrap();
    assert_eq!(recovered.depth, MAX_RECOVERY_DEPTH);
    assert_eq!(recovered.status.as_deref(), Some("failed"));
    assert!(
        !recovered.resume,
        "a continuation interrupted again is not continued again"
    );
    assert_eq!(recovered.queued.len(), 1);
    assert_eq!(recovered.queued[0].entry_id, "q-1");
    assert_eq!(recovered.queued[0].kind, "followUp");
    assert_eq!(recovered.queued[0].message, follow);
    assert_eq!(
        *session.value(LANE_STATE, "main").unwrap().at("inbox"),
        json!([{"entryId": "q-1", "kind": "followUp"}]),
        "the inbox keeps the waiting message"
    );
    assert!(session.value(PENDING_ENTRY, "q-1").is_some());
}

/// The worker's own run journal joins a block's consecutive deltas into one frame (a frame per token was most of a
/// long session's journal): the frames committed before the kill replay to the same partial answer.
#[test]
fn session_core_recovery_settles_a_stream_whose_deltas_were_joined() {
    let dir = crate::common::tempdir().unwrap();
    let mut session = repo(dir.path()).create("/w", None, None).unwrap();
    let config = run::lane_config("anthropic", "claude-sonnet-4-5", "medium", &["rlm"]);
    let mut run = Run::admit(&mut session, config, run::default_settings(), user("hi")).unwrap();
    run.begin_assistant(&mut session, 1000, 200_000).unwrap();
    let text = |t: &str| json!([{"type": "text", "text": t}]);
    let both = |t: &str| json!([{"type": "text", "text": t}, {"type": "thinking", "thinking": ""}]);
    for event in [
        json!({"type": "start", "partial": partial(json!([]))}),
        json!({"type": "text_start", "contentIndex": 0, "partial": partial(text(""))}),
        json!({"type": "text_delta", "contentIndex": 0, "delta": "Hel", "partial": partial(text("Hel"))}),
        json!({"type": "text_delta", "contentIndex": 0, "delta": "lo", "partial": partial(text("Hello"))}),
        json!({"type": "text_delta", "contentIndex": 0, "delta": " you", "partial": partial(text("Hello you"))}),
        json!({"type": "thinking_start", "contentIndex": 1, "partial": partial(both("Hello you"))}),
    ] {
        run.stream_event(&mut session, &event).unwrap();
    }
    let frames: Vec<Value> = session
        .state()
        .lists()
        .iter()
        .filter(|(ns, _, _)| ns == PENDING_FRAMES)
        .flat_map(|(_, _, items)| items.iter().map(|e| e.value.clone()))
        .collect();
    let kinds: Vec<&str> = frames.iter().map(|f| f.at("type").as_str().unwrap()).collect();
    assert_eq!(kinds, ["start", "text_start", "text_delta", "thinking_start"]);
    assert_eq!(frames[2].at("delta").as_str(), Some("Hello you"));
    // The worker died here.
    drop(run);
    let mut session = reopened(dir.path(), &session);
    settle(&mut session).unwrap();
    let messages = branch(&session);
    assert_eq!(*(messages[1].at("content").idx(0)), json!({"type": "text", "text": "Hello you"}));
    assert_eq!(messages[1].at("errorMessage").as_str(), Some(INTERRUPTED_ASSISTANT));
}

/// A stream that stalls mid-answer leaves its last deltas held; the worker flushes them when they are due, so a
/// kill during the stall keeps the text the user saw.
#[test]
fn session_core_recovery_keeps_held_deltas_flushed_during_a_stall() {
    let dir = crate::common::tempdir().unwrap();
    let mut session = repo(dir.path()).create("/w", None, None).unwrap();
    let config = run::lane_config("anthropic", "claude-sonnet-4-5", "medium", &["rlm"]);
    let mut run = Run::admit(&mut session, config, run::default_settings(), user("hi")).unwrap();
    run.begin_assistant(&mut session, 1000, 200_000).unwrap();
    let text = |t: &str| json!([{"type": "text", "text": t}]);
    assert_eq!(run.held_until(), None);
    for event in [
        json!({"type": "start", "partial": partial(json!([]))}),
        json!({"type": "text_start", "contentIndex": 0, "partial": partial(text(""))}),
        json!({"type": "text_delta", "contentIndex": 0, "delta": "Here is", "partial": partial(text("Here is"))}),
        json!({"type": "text_delta", "contentIndex": 0, "delta": " the plan", "partial": partial(text("Here is the plan"))}),
    ] {
        run.stream_event(&mut session, &event).unwrap();
    }
    assert!(run.held_until().is_some(), "the deltas are held");
    run.flush_held(&mut session).unwrap();
    assert_eq!(run.held_until(), None);
    // The worker died during the stall.
    drop(run);
    let mut session = reopened(dir.path(), &session);
    settle(&mut session).unwrap();
    let messages = branch(&session);
    assert_eq!(*(messages[1].at("content").idx(0)), json!({"type": "text", "text": "Here is the plan"})
    );
}

#[test]
fn session_core_recovery_reduces_frames_to_text_and_thinking() {
    let frames = [
        json!({"type": "start", "partial": {"role": "assistant", "content": [], "provider": "p", "model": "m"}}),
        json!({"type": "thinking_start", "contentIndex": 0, "content": {"type": "thinking", "thinking": ""}}),
        json!({"type": "thinking_delta", "contentIndex": 0, "delta": "hm"}),
        json!({"type": "thinking_end", "contentIndex": 0, "content": "hmm"}),
        json!({"type": "text_start", "contentIndex": 1, "content": {"type": "text", "text": ""}}),
        json!({"type": "text_delta", "contentIndex": 1, "delta": "a"}),
        json!({"type": "text_delta", "contentIndex": 1, "delta": "b"}),
        json!({"type": "toolcall_start", "contentIndex": 2, "toolCall": {"type": "toolCall", "id": "c"}}),
    ];
    let reduced = reduce_frames(&frames).unwrap();
    assert_eq!(*(reduced.at("content")), json!([{"type": "thinking", "thinking": "hmm"}, {"type": "text", "text": "ab"}])
    );
    assert_eq!(reduce_frames(&frames[1..]), None, "no start frame, no partial");
    let empty = interrupted_assistant(&json!({"provider": "p", "modelId": "m"}), None);
    assert_eq!(
        (empty.at("provider"), empty.at("model"), empty.at("api"), empty.at("content")),
        (&json!("p"), &json!("m"), &json!("unknown"), &json!([]))
    );
}

/// The error answer a run ends with commits when it arrives (`assistant.failed`): a worker killed before the run's
/// terminal transaction leaves that answer and a failed run, not an interrupted partial that is resumed.
#[test]
fn session_core_recovery_keeps_the_error_answer_a_run_ended_with() {
    let dir = crate::common::tempdir().unwrap();
    let mut session = repo(dir.path()).create("/w", None, None).unwrap();
    let mut run = admit(&mut session, user("q"));
    run.begin_assistant(&mut session, 1000, 200_000).unwrap();
    let mut answer = partial(json!([]));
    answer.set("stopReason", json!("error"));
    answer.set("errorMessage", json!("401 invalid key"));
    assert!(!run.commit_assistant(&mut session, answer).unwrap());
    let operation = run.operation_id().to_string();
    assert_eq!(session.value(OP_STATE, &operation).unwrap().at("at").as_str(), Some("assistant.failed"));
    drop(run);
    let mut session = reopened(dir.path(), &session);
    let recovered = settle(&mut session).unwrap();
    assert_eq!(recovered.status.as_deref(), Some("failed"));
    assert!(!recovered.resume, "a run that failed on its answer is not continued");
    let messages = branch(&session);
    assert_eq!(messages.len(), 2);
    assert_eq!(messages[1].at("errorMessage").as_str(), Some("401 invalid key"));
    let result = session.value(OP_RESULT, &operation).unwrap();
    assert_eq!(*(result.at("error")), json!({"code": "assistant_error", "message": "401 invalid key"})
    );
}

/// A live run that ends on its error answer leaves the same journal: the answer is the tip, the run failed.
#[test]
fn session_core_recovery_an_error_answer_is_the_tip_of_the_run_that_ends_with_it() {
    let dir = crate::common::tempdir().unwrap();
    let mut session = repo(dir.path()).create("/w", None, None).unwrap();
    let mut run = admit(&mut session, user("q"));
    run.begin_assistant(&mut session, 1000, 200_000).unwrap();
    let mut answer = partial(json!([]));
    answer.set("stopReason", json!("error"));
    answer.set("errorMessage", json!("boom"));
    run.commit_assistant(&mut session, answer).unwrap();
    let operation = run.operation_id().to_string();
    let answer_id = session.branch_tip("main").flatten().unwrap();
    run.finish(&mut session, Some(("assistant_error", "boom"))).unwrap();
    let result = session.value(OP_RESULT, &operation).unwrap();
    assert_eq!(result.at("status").as_str(), Some("failed"));
    assert_eq!(result.at("tipId").as_str(), Some(answer_id.as_str()));
    assert_eq!(branch(&session)[1].at("errorMessage").as_str(), Some("boom"));
}

/// Every state the writers produce is named by `OpAt`; a state this build does not know is settled `failed`
/// without resuming (it may have had work in flight that recovery cannot see).
#[test]
fn session_core_recovery_does_not_resume_an_operation_in_an_unknown_state() {
    for at in run::OpAt::ALL {
        assert_eq!(run::OpAt::parse(at.as_str()), Some(at));
    }
    let dir = crate::common::tempdir().unwrap();
    let mut session = repo(dir.path()).create("/w", None, None).unwrap();
    let run = admit(&mut session, user("q"));
    let operation = run.operation_id().to_string();
    let mut state = session.value(OP_STATE, &operation).unwrap().clone();
    state.set("at", json!("assistant.someday"));
    session.commit(&[Write::set(OP_STATE, &operation, state)]).unwrap();
    drop(run);
    let recovered = settle(&mut session).unwrap();
    assert_eq!(recovered.status.as_deref(), Some("failed"));
    assert!(!recovered.resume);
    let error = session.value(OP_RESULT, &operation).unwrap().at("error");
    assert_eq!(error.at("code").as_str(), Some("interrupted"));
    assert!(
        error.at("message").as_str().unwrap().contains("assistant.someday"),
        "{error}"
    );
}

/// A run that finished and was compacting at its last (may-finish) checkpoint when the worker died had nothing left
/// to do: it ends `completed` and is not resumed, its compaction's preparation dropped (root-run spec,
/// `NotFailedWhenFinished`).
#[test]
fn session_core_recovery_completes_a_finished_run_that_died_in_its_last_compaction() {
    let dir = crate::common::tempdir().unwrap();
    let mut session = repo(dir.path()).create("/w", None, None).unwrap();
    let mut run = admit(&mut session, user("q"));
    run.begin_assistant(&mut session, 1000, 200_000).unwrap();
    let mut answer = partial(json!([{"type": "text", "text": "A."}]));
    answer.set("stopReason", json!("stop"));
    assert!(!run.commit_assistant(&mut session, answer).unwrap());
    run.begin_compaction(&mut session, "threshold", json!({"kind": "compaction"}), None)
        .unwrap();
    let operation = run.operation_id().to_string();
    assert_eq!(session.value(OP_STATE, &operation).unwrap().at("at").as_str(), Some("summary.deciding"));
    drop(run);
    let mut session = reopened(dir.path(), &session);
    let recovered = settle(&mut session).unwrap();
    assert_eq!(recovered.status.as_deref(), Some("completed"));
    assert!(!recovered.resume);
    assert!(session.value(OP_RESULT, &operation).unwrap().get("error").is_none());
    assert!(
        session
            .state()
            .scan_values(session_journal::ns::OP_PREPARATION, "")
            .is_empty()
    );
}

fn read_only(path: &std::path::Path, read_only: bool) {
    let mut permissions = std::fs::metadata(path).unwrap().permissions();
    permissions.set_readonly(read_only);
    std::fs::set_permissions(path, permissions).unwrap();
}

/// A run ends exactly once (root-run spec, `EndsOnce`): after a journal write failed, its end still commits the
/// terminal transaction (failed, with the write error) instead of leaving the operation open for a successor to end
/// again; a terminal transaction that fails can be committed again, and then commits once.
#[test]
fn session_core_recovery_a_run_whose_journal_write_failed_still_ends_once() {
    use session_core::journal::RunJournal;
    let dir = crate::common::tempdir().unwrap();
    let mut session = repo(dir.path()).create("/w", None, None).unwrap();
    let config = run::lane_config("anthropic", "claude-sonnet-4-5", "medium", &["rlm"]);
    let mut journal = RunJournal::admit(
        Some(&mut session),
        config,
        user("q"),
        (1000, 200_000),
        run::default_settings(),
        &[],
        json!([]),
    )
    .unwrap();
    let operation = journal.run().unwrap().operation_id().to_string();
    let path = session.metadata().path.clone();
    // The disk refuses a write: the journal stops writing.
    read_only(&path, true);
    journal.event(&mut session, &agent::AgentEvent::TurnStart);
    assert!(journal.error().is_some());
    // The terminal transaction fails too; the operation stays open and the end can be tried again.
    assert!(journal.finish(Some(&mut session), None).is_err());
    assert!(session.value(OP_META, &operation).is_some());
    read_only(&path, false);
    journal.finish(Some(&mut session), None).unwrap();
    let session = reopened(dir.path(), &session);
    let result = session.value(OP_RESULT, &operation).unwrap();
    assert_eq!(result.at("status").as_str(), Some("failed"));
    assert_eq!(result.at("error").at("code").as_str(), Some("journal_write_failed"));
    assert!(session.value(OP_META, &operation).is_none());
    assert_eq!(
        *session.value(LANE_STATE, "main").unwrap().at("currentOperationId"),
        Value::Null
    );
    let mut session = session;
    assert_eq!(
        settle(&mut session).unwrap(),
        Recovered::default(),
        "nothing is left to end again"
    );
}

/// A root the ledger folded into its history is not a ledger root again on the next read (it was put back from the
/// stored document and folded once more on every write); a root only the journal wrote stays.
#[test]
fn session_core_usage_store_does_not_put_back_a_root_the_ledger_folded() {
    use kernel::store::DocumentStore;
    
    let dir = crate::common::tempdir().unwrap();
    let session = repo(dir.path()).create("/w", None, None).unwrap();
    let session = std::sync::Arc::new(std::sync::Mutex::new(session));
    let store = session_core::subagents::SessionUsageStore::new(session.clone());
    let root = |id: &str| json!({"rootId": id, "startedAt": 1, "deadlineAt": null, "reservations": [], "calls": []});
    store
        .write(&json!({"version": 1, "roots": {"job:a": root("job:a"), "job:b": root("job:b")}}))
        .unwrap();
    {
        let mut journal = session.lock().unwrap();
        let writes = session_journal::ledger::root_writes(&journal, "turn:x", root("turn:x"));
        journal.commit(&writes).unwrap();
    }
    let ids = |document: &ultron_json::JsonValue| -> Vec<String> {
        document.at("roots").as_object().unwrap().keys().cloned().collect()
    };
    // The ledger read before the journal's root was written, then folds job:a.
    store
        .write(&json!({"version": 1, "roots": {"job:b": root("job:b")}, "history": {"roots": 1}}))
        .unwrap();
    let read = store.read().unwrap().unwrap();
    assert_eq!(ids(&read), ["job:b", "turn:x"]);
    assert_eq!(read.at("history").at("roots").as_u64(), Some(1));
    let all = session_journal::ledger::read_all(&session.lock().unwrap()).unwrap();
    assert_eq!(ids(&all), ["job:a", "job:b", "turn:x"]);
}
