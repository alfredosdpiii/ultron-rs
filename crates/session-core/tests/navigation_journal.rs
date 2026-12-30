//! A tree navigation's journal (crate::compaction_op), as the harness journals it (`runtime/lane.ts`
//! `acceptNavigation`, `runtime/drive/structural.ts`): a summarized navigation is admitted at `summary.deciding` with
//! its `branch_summary` preparation and a `commit_navigation` boundary; one without a summary at
//! `navigation.ready_to_commit`. The kill points settle on reopen (crate::recovery): an admitted navigation without a
//! summary commits (`commitNavigation` makes no external call), a cancel request ends either `aborted`, and an
//! interrupted summary ends `failed` (`interrupted`) with its preparation removed; the branch only moves when the
//! navigation commits.

use serde_json::{Map, Value, json};
use session_core::compaction_op::{CompactionOp, request_cancel};
use session_core::recovery::{Recovered, settle};
use session_core::storage_port::ns::{
    BRANCH_TIP, ENTRY_LABEL, LANE_STATE, OP_META, OP_PREPARATION, OP_RESULT, OP_STATE,
};
use session_core::storage_port::{
    JournalSessionRepositoryAdapter, SessionLocator, SessionRepositoryPort, SharedSessionStorage, StorageWriteOp,
};
use session_journal::TestClock;
use std::path::{Path, PathBuf};
use tempfile::TempDir;

fn test_temp_root() -> PathBuf {
    let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
    std::fs::create_dir_all(&path).expect("mkdir target tmp");
    path
}

fn repo(dir: &Path) -> JournalSessionRepositoryAdapter {
    JournalSessionRepositoryAdapter::with_clock(dir, TestClock::shared(1_790_000_000_000, 1))
}

fn preparation() -> compaction::BranchPreparation {
    compaction::prepare_branch_entries(
        &[json!({"type": "message", "id": "x", "message": {"role": "user", "content": "second", "timestamp": 3}})],
        0,
    )
}

/// `first` -> `answer` -> `second`: returns temp dir, session, first answer (target), and tip.
fn make_session() -> (TempDir, SharedSessionStorage, String, String) {
    let dir = TempDir::new_in(test_temp_root()).unwrap();
    let session = repo(dir.path()).create("/w", None, None).unwrap();
    session
        .commit(&[StorageWriteOp::set_value(BRANCH_TIP, "main", Value::Null)])
        .unwrap();
    session
        .append_message("main", json!({"role": "user", "content": "first", "timestamp": 1}))
        .unwrap();
    let target = session
        .append_message(
            "main",
            json!({"role": "assistant", "content": [{"type": "text", "text": "answer"}], "timestamp": 2}),
        )
        .unwrap();
    let tip = session
        .append_message("main", json!({"role": "user", "content": "second", "timestamp": 3}))
        .unwrap();
    (dir, session, target, tip)
}

fn begin_summarized(
    custom: Option<&str>,
    label: Option<&str>,
) -> (TempDir, SharedSessionStorage, String, String, CompactionOp, String) {
    let (dir, session, target, tip) = make_session();
    let op = CompactionOp::begin_navigation(session.as_ref(), Some(&target), &preparation(), custom, label).unwrap();
    let operation = op.operation_id().to_string();
    (dir, session, target, tip, op, operation)
}

fn begin_direct(
    label: Option<&str>,
    label_target_tip: bool,
) -> (TempDir, SharedSessionStorage, String, String, CompactionOp, String) {
    let (dir, session, target, tip) = make_session();
    let label_id = label_target_tip.then_some(tip.as_str());
    let op = CompactionOp::begin_direct_navigation(session.as_ref(), Some(&target), label, label_id).unwrap();
    let operation = op.operation_id().to_string();
    (dir, session, target, tip, op, operation)
}

fn val(session: &SharedSessionStorage, ns: &str, key: &str) -> Value {
    session.value(ns, key).unwrap().unwrap()
}

fn tip_id(session: &SharedSessionStorage) -> Option<String> {
    session.branch_tip("main").unwrap().flatten()
}

fn current_operation(session: &SharedSessionStorage) -> Value {
    val(session, LANE_STATE, "main")["currentOperationId"].clone()
}

fn kill_and_settle(dir: &Path, session: SharedSessionStorage) -> (SharedSessionStorage, Recovered) {
    let metadata = session.metadata();
    drop(session);
    let mut reopened = repo(dir).open(&SessionLocator::ByMetadata(metadata)).unwrap();
    let recovered = settle(&mut reopened).unwrap();
    (reopened, recovered)
}

fn assert_unchanged_without_summary(session: &SharedSessionStorage, tip: &str) {
    assert_eq!(tip_id(session).as_deref(), Some(tip));
    assert!(session.entries().unwrap().iter().all(|e| e["type"] != "branch_summary"));
    assert!(session.scan_values(OP_PREPARATION, "").unwrap().is_empty());
    assert_eq!(current_operation(session), Value::Null);
}

/// Admission of a summarized navigation: the `branch_summary` preparation, the intent and `summary.deciding` with a
/// `commit_navigation` boundary carrying the label, the task the custom instructions.
#[test]
fn session_core_navigation_journal_admits_a_summarized_navigation_at_deciding() {
    let (_dir, session, target, tip, _op, operation) = begin_summarized(Some("focus"), Some("here"));
    assert_eq!(current_operation(&session), json!(operation));
    let meta = val(&session, OP_META, &operation);
    assert_eq!(
        meta["intent"],
        json!({"kind": "navigation", "targetId": target, "summarize": true, "label": "here", "customInstructions": "focus"})
    );
    assert_eq!(meta["sourceTipId"], tip.as_str());
    let state = val(&session, OP_STATE, &operation);
    assert_eq!(state["at"], "summary.deciding");
    assert_eq!(state["task"]["customInstructions"], "focus");
    assert_eq!(
        state["task"]["boundary"],
        json!({"kind": "commit_navigation", "targetId": target, "label": "here"})
    );
    let prepared = session.scan_values(OP_PREPARATION, &format!("{operation}:")).unwrap();
    assert_eq!(prepared.len(), 1);
    assert_eq!(prepared[0].value["kind"], "branch_summary");
    assert_eq!(prepared[0].value["messages"][0]["content"], "second");
    assert!(prepared[0].value["totalTokens"].as_u64().unwrap() > 0);
}

/// The summary commits in one transaction: the tip passes the target, the `branch_summary` entry (from the old
/// tip) becomes the tip, its label is set, the operation ends `completed` and its preparation goes.
#[test]
fn session_core_navigation_journal_commits_the_summary_under_the_target() {
    let (_dir, session, target, tip, mut op, operation) = begin_summarized(Some("names"), Some("checkpoint"));
    op.request(session.as_ref(), ai::retry::RetryPolicy::default()).unwrap();
    let state = val(&session, OP_STATE, &operation);
    assert_eq!(state["at"], "summary.effect_pending");
    assert_eq!(state["task"]["customInstructions"], "names");
    assert_eq!(state["task"]["boundary"]["label"], "checkpoint");
    let usage = json!({"input": 3, "output": 2, "totalTokens": 5});
    op.record_usage(session.as_ref(), &usage).unwrap();
    let mut entry = Map::new();
    entry.insert("summary".into(), "Left a branch.".into());
    entry.insert("fromHook".into(), false.into());
    let id = op.complete_navigation(session.as_ref(), entry, None).unwrap();
    let committed = session.entry(&id).unwrap().unwrap();
    assert_eq!(
        (&committed["type"], &committed["parentId"], &committed["fromId"]),
        (&json!("branch_summary"), &json!(target), &json!(tip))
    );
    assert_eq!(tip_id(&session).as_deref(), Some(id.as_str()));
    assert_eq!(session.value(ENTRY_LABEL, &id).unwrap(), Some(json!("checkpoint")));
    let result = val(&session, OP_RESULT, &operation);
    assert_eq!(
        (&result["kind"], &result["status"], &result["tipId"]),
        (&json!("navigation"), &json!("completed"), &json!(id))
    );
    assert_eq!(session.usage_rows().unwrap().len(), 1);
    assert!(session.scan_values(OP_PREPARATION, "").unwrap().is_empty());
    assert_eq!(current_operation(&session), Value::Null);
}

/// A hook's summary commits from `summary.deciding` with its usage row; a hook's cancel ends the operation
/// `declined` with the branch unchanged.
#[test]
fn session_core_navigation_journal_hook_summary_and_decline() {
    let (_dir, session, _target, _tip, op, _operation) = begin_summarized(None, None);
    let mut entry = Map::new();
    entry.insert("summary".into(), "From the hook.".into());
    entry.insert("fromHook".into(), true.into());
    let usage = json!({"input": 4, "output": 2, "totalTokens": 6});
    let id = op
        .complete_navigation(session.as_ref(), entry, Some(usage.clone()))
        .unwrap();
    assert_eq!(session.entry(&id).unwrap().unwrap()["fromHook"], true);
    assert_eq!(session.usage_rows().unwrap()[0]["usage"], usage);
    let path = session.metadata().backing_path.unwrap();
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(!text.contains("summary.ready"), "no request state for a hook's summary");

    let (_dir, session, _target, tip, op, operation) = begin_summarized(None, None);
    op.decline(session.as_ref()).unwrap();
    let result = val(&session, OP_RESULT, &operation);
    assert_eq!((&result["status"], &result["tipId"]), (&json!("declined"), &json!(tip)));
    assert_unchanged_without_summary(&session, &tip);
}

/// Kill point after admission of a navigation without a summary: on reopen it commits (the harness drives
/// `navigation.ready_to_commit` to `commitNavigation`), its label set; with a cancel request it ends `aborted`.
#[test]
fn session_core_navigation_journal_ready_to_commit_then_a_kill_commits() {
    let (dir, session, target, _tip, op, operation) = begin_direct(Some("here"), false);
    let state = val(&session, OP_STATE, &operation);
    assert_eq!(
        (&state["at"], &state["targetId"], &state["label"]),
        (&json!("navigation.ready_to_commit"), &json!(target), &json!("here"))
    );
    assert!(state.get("task").is_none());
    drop(op);
    let (session, recovered) = kill_and_settle(dir.path(), session);
    assert_eq!(
        (recovered.status.as_deref(), recovered.resume),
        (Some("completed"), false)
    );
    assert_eq!(tip_id(&session).as_deref(), Some(target.as_str()));
    assert_eq!(session.value(ENTRY_LABEL, &target).unwrap(), Some(json!("here")));
    let result = val(&session, OP_RESULT, &operation);
    assert_eq!(
        (&result["kind"], &result["tipId"]),
        (&json!("navigation"), &json!(target))
    );
    assert_eq!(current_operation(&session), Value::Null);

    let (dir, session, _target, tip, op, _operation) = begin_direct(None, false);
    request_cancel(session.as_ref(), 5).unwrap();
    drop(op);
    let (session, recovered) = kill_and_settle(dir.path(), session);
    assert_eq!(recovered.status.as_deref(), Some("aborted"));
    assert_eq!(tip_id(&session).as_deref(), Some(tip.as_str()));
}

/// The direct navigation's own commit: the tip moves, the label is set, and the operation ends `completed`.
#[test]
fn session_core_navigation_journal_direct_navigation_commits_live() {
    let (_dir, session, target, _tip, op, operation) = begin_direct(Some("here"), false);
    assert_eq!(
        op.commit_navigation(session.as_ref()).unwrap().as_deref(),
        Some(target.as_str())
    );
    assert_eq!(tip_id(&session).as_deref(), Some(target.as_str()));
    assert_eq!(session.value(ENTRY_LABEL, &target).unwrap(), Some(json!("here")));
    assert_eq!(val(&session, OP_RESULT, &operation)["status"], "completed");
    assert_eq!(current_operation(&session), Value::Null);
}

/// Kill points of a summarized navigation: during the summary request it ends `failed` (`interrupted`), with a
/// cancel request (during the hook or the summary) `aborted`; either way the branch is unchanged, no summary entry
/// exists and the preparation is gone.
#[test]
fn session_core_navigation_journal_interrupted_summary_settles_without_moving() {
    for cancel in [false, true] {
        let (dir, session, _target, tip, mut op, operation) = begin_summarized(None, None);
        if cancel {
            request_cancel(session.as_ref(), 5).unwrap();
            assert_eq!(
                val(&session, OP_STATE, &operation)["control"]["status"],
                "cancel_requested"
            );
        } else {
            op.request(session.as_ref(), ai::retry::RetryPolicy::default()).unwrap();
        }
        drop(op);
        let (session, recovered) = kill_and_settle(dir.path(), session);
        let result = val(&session, OP_RESULT, &operation);
        if cancel {
            assert_eq!(recovered.status.as_deref(), Some("aborted"));
        } else {
            assert_eq!(recovered.status.as_deref(), Some("failed"));
            assert_eq!(result["error"]["code"], "interrupted");
        }
        assert!(!recovered.resume);
        assert_eq!(result["kind"], "navigation");
        assert_unchanged_without_summary(&session, &tip);
    }
}

/// A summarized navigation retries like a compaction: `summary.retry_wait` then attempt 2, which commits the
/// summary; killed during the wait it settles `failed` (`interrupted`) without moving.
#[test]
fn session_core_navigation_journal_retry_wait_then_retry_or_kill() {
    use ai::retry::RetryPolicy;
    let (_dir, session, _target, _tip, mut op, operation) = begin_summarized(None, None);
    op.request(session.as_ref(), RetryPolicy::default()).unwrap();
    op.retry_wait(session.as_ref(), None, "Overloaded", 99).unwrap();
    let state = val(&session, OP_STATE, &operation);
    assert_eq!(
        (&state["at"], &state["task"]["boundary"]["kind"]),
        (&json!("summary.retry_wait"), &json!("commit_navigation"))
    );
    op.retry(session.as_ref()).unwrap();
    let mut entry = Map::new();
    entry.insert("summary".into(), "Second attempt.".into());
    let id = op.complete_navigation(session.as_ref(), entry, None).unwrap();
    assert_eq!(tip_id(&session).as_deref(), Some(id.as_str()));
    assert_eq!(val(&session, OP_RESULT, &operation)["status"], "completed");

    let (dir, session, _target, tip, mut op, operation) = begin_summarized(None, None);
    op.request(session.as_ref(), RetryPolicy::default()).unwrap();
    op.retry_wait(session.as_ref(), None, "Overloaded", 99).unwrap();
    drop(op);
    let (session, recovered) = kill_and_settle(dir.path(), session);
    assert_eq!(recovered.status.as_deref(), Some("failed"));
    let result = val(&session, OP_RESULT, &operation);
    assert_eq!(
        (&result["kind"], &result["error"]["code"]),
        (&json!("navigation"), &json!("interrupted"))
    );
    assert_unchanged_without_summary(&session, &tip);
}

/// A selected user message's navigation without a summary goes to its parent and labels the message itself
/// (AgentSession `navigateTree`): `navigation.ready_to_commit` records `labelEntryId`, and a reopened session
/// commits the label there.
#[test]
fn session_core_navigation_journal_labels_the_selected_entry_on_recovery() {
    let (dir, session, target, tip, op, operation) = begin_direct(Some("here"), true);
    assert_eq!(val(&session, OP_STATE, &operation)["labelEntryId"], tip.as_str());
    drop(op);
    let (session, recovered) = kill_and_settle(dir.path(), session);
    assert_eq!(recovered.status.as_deref(), Some("completed"));
    assert_eq!(tip_id(&session).as_deref(), Some(target.as_str()));
    assert_eq!(session.value(ENTRY_LABEL, &tip).unwrap(), Some(json!("here")));
    assert_eq!(session.value(ENTRY_LABEL, &target).unwrap(), None);
}
