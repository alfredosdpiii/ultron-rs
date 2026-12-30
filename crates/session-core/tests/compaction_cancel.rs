//! A manual compaction's journal when it is cancelled (crate::compaction_op): the cancel request is journaled in the
//! operation's state (`control: cancel_requested`, harness `requestOperationAbort`) before its terminal transaction,
//! so a worker killed in between is settled `aborted` on reopen (`drive/reconcile.ts` `publishAbortedTerminal`),
//! with the branch unchanged and the preparation removed; a live cancel ends the operation `aborted` the same way.

use serde_json::{Map, Value, json};
use session_core::compaction_op::{self, CompactionOp};
use session_core::recovery::{Recovered, settle};
use session_core::storage_port::ns::{BRANCH_TIP, LANE_STATE, OP_META, OP_PREPARATION, OP_RESULT, OP_STATE};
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

fn preparation(first: &str) -> compaction::CompactionPreparation {
    compaction::CompactionPreparation {
        first_kept_entry_id: first.into(),
        messages_to_summarize: vec![json!({"role": "user", "content": "old", "timestamp": 1})],
        turn_prefix_messages: Vec::new(),
        is_split_turn: false,
        tokens_before: 1234,
        previous_summary: None,
        file_ops: Default::default(),
        settings: Default::default(),
    }
}

/// A session with two messages; the compaction keeps the second. Returns temp dir, session, tip, op, and op id.
fn start_compaction(
    extra: &[Value],
    custom: Option<&str>,
    start_request: bool,
) -> (TempDir, SharedSessionStorage, String, CompactionOp, String) {
    let dir = TempDir::new_in(test_temp_root()).unwrap();
    let session = repo(dir.path()).create("/w", None, None).unwrap();
    session
        .commit(&[StorageWriteOp::set_value(BRANCH_TIP, "main", Value::Null)])
        .unwrap();
    session
        .append_message("main", json!({"role": "user", "content": "old", "timestamp": 1}))
        .unwrap();
    let tip = session
        .append_message("main", json!({"role": "user", "content": "new", "timestamp": 2}))
        .unwrap();
    let mut op = CompactionOp::begin(session.as_ref(), &preparation(&tip), extra, custom).unwrap();
    if start_request {
        op.request(session.as_ref(), ai::retry::RetryPolicy::default()).unwrap();
    }
    let operation = current_operation(&session).as_str().unwrap().to_string();
    (dir, session, tip, op, operation)
}

fn kill_and_settle(dir: &Path, session: SharedSessionStorage) -> (SharedSessionStorage, Recovered) {
    let metadata = session.metadata();
    drop(session);
    let mut reopened = repo(dir).open(&SessionLocator::ByMetadata(metadata)).unwrap();
    let recovered = settle(&mut reopened).unwrap();
    (reopened, recovered)
}

fn val(session: &SharedSessionStorage, ns: &str, key: &str) -> Value {
    session.value(ns, key).unwrap().unwrap()
}

fn tip_id(session: &SharedSessionStorage) -> Option<String> {
    session.branch_tip("main").unwrap().flatten()
}

fn preparations(session: &SharedSessionStorage) -> usize {
    session.scan_values(OP_PREPARATION, "").unwrap().len()
}

fn current_operation(session: &SharedSessionStorage) -> Value {
    val(session, LANE_STATE, "main")["currentOperationId"].clone()
}

fn assert_idle_at_tip(session: &SharedSessionStorage, tip: &str) {
    assert_eq!(tip_id(session).as_deref(), Some(tip));
    assert_eq!(preparations(session), 0);
    assert_eq!(current_operation(session), Value::Null);
}

fn assert_aborted_compaction(session: &SharedSessionStorage, operation: &str, tip: &str) {
    let result = val(session, OP_RESULT, operation);
    assert_eq!(
        (&result["kind"], &result["status"]),
        (&json!("compaction"), &json!("aborted"))
    );
    assert_idle_at_tip(session, tip);
}

/// Kill point: after the cancel request was journaled during the summary request, before the terminal
/// transaction. The reopened session settles the operation `aborted`, keeps the branch, and leaves nothing open.
#[test]
fn session_core_compaction_cancel_journaled_before_a_kill_settles_aborted() {
    let (dir, session, tip, op, operation) = start_compaction(&[json!({"role": "user"})], None, true);
    compaction_op::request_cancel(session.as_ref(), 5).unwrap();
    let state = val(&session, OP_STATE, &operation);
    assert_eq!(state["at"], "summary.effect_pending");
    assert_eq!(
        state["control"],
        json!({"status": "cancel_requested", "requestedAt": 5})
    );
    // A second request changes nothing.
    compaction_op::request_cancel(session.as_ref(), 9).unwrap();
    assert_eq!(val(&session, OP_STATE, &operation)["control"]["requestedAt"], 5);
    // The worker died here (SIGKILL: nothing else is written).
    drop(op);
    let (session, recovered) = kill_and_settle(dir.path(), session);
    assert_eq!(
        (recovered.status.as_deref(), recovered.resume),
        (Some("aborted"), false)
    );
    let result = val(&session, OP_RESULT, &operation);
    assert_eq!(result["tipId"], tip.as_str());
    assert!(result.get("error").is_none());
    assert_aborted_compaction(&session, &operation, &tip);
    assert!(session.value(OP_META, &operation).unwrap().is_none());
    assert!(session.value(OP_STATE, &operation).unwrap().is_none());
}

/// Kill point without a cancel request: the compaction ends `failed` (`interrupted`), its preparation removed too.
#[test]
fn session_core_compaction_killed_without_a_cancel_settles_failed_and_drops_its_preparation() {
    let (dir, session, tip, op, operation) = start_compaction(&[], Some("short"), true);
    assert_eq!(preparations(&session), 1);
    drop(op);
    let (session, recovered) = kill_and_settle(dir.path(), session);
    assert_eq!(recovered.status.as_deref(), Some("failed"));
    assert_eq!(val(&session, OP_RESULT, &operation)["error"]["code"], "interrupted");
    assert_idle_at_tip(&session, &tip);
}

/// A live cancel (`abort` during the hook or the summary): the terminal transaction ends the operation `aborted`;
/// the branch is unchanged and nothing stays open. A cancel request for a run's operation is not a compaction's.
#[test]
fn session_core_compaction_cancelled_live_ends_aborted() {
    let (_dir, session, tip, op, operation) = start_compaction(&[], None, false);
    assert_eq!(val(&session, OP_STATE, &operation)["at"], "summary.deciding");
    compaction_op::request_cancel(session.as_ref(), 5).unwrap();
    op.abort(session.as_ref()).unwrap();
    assert_aborted_compaction(&session, &operation, &tip);
    assert!(session.entries().unwrap().iter().all(|e| e["type"] != "compaction"));
}

/// Kill point during the `session_before_compact` hook: `abort` journals the cancel request at
/// `summary.deciding` and gives the hook up; a worker killed before the terminal transaction is settled
/// `aborted` on reopen, the branch unchanged and nothing open.
#[test]
fn session_core_compaction_cancel_during_the_hook_then_a_kill_settles_aborted() {
    let (dir, session, tip, op, operation) = start_compaction(&[], None, false);
    compaction_op::request_cancel(session.as_ref(), 5).unwrap();
    let state = val(&session, OP_STATE, &operation);
    assert_eq!(
        (&state["at"], &state["control"]["status"]),
        (&json!("summary.deciding"), &json!("cancel_requested"))
    );
    drop(op);
    let (session, recovered) = kill_and_settle(dir.path(), session);
    assert_eq!(
        (recovered.status.as_deref(), recovered.resume),
        (Some("aborted"), false)
    );
    assert_aborted_compaction(&session, &operation, &tip);
}

/// pi-ai `retryDelayMs` and the harness's `normalizedRetryPolicy` from settings.json's `retry`: `baseDelayMs *
/// 2^(attempt-1)` capped at `maxAgentDelayMs`; `maxRetries + 1` attempts, one when retries are off.
#[test]
fn session_core_compaction_summary_retry_policy_matches_the_harness() {
    use ai::retry::RetryPolicy;
    let policy = RetryPolicy::default();
    assert_eq!(
        (
            policy.delay_ms(1),
            policy.delay_ms(2),
            policy.delay_ms(3),
            policy.delay_ms(6),
            policy.delay_ms(200)
        ),
        (2000, 4000, 8000, 60000, 60000)
    );
    assert_eq!(
        policy.journal_value(),
        json!({"maxAttempts": 4, "baseDelayMs": 2000, "maxAgentDelayMs": 60000})
    );
    assert_eq!(RetryPolicy::from_settings(&Value::Null, true), policy);
    let custom = RetryPolicy::from_settings(&json!({"maxRetries": 1, "baseDelayMs": 5, "maxAgentDelayMs": 7}), true);
    assert_eq!(
        (custom.max_attempts(), custom.delay_ms(1), custom.delay_ms(2)),
        (2, 5, 7)
    );
    assert_eq!(
        RetryPolicy::from_settings(&json!({"enabled": false}), true).max_attempts(),
        1
    );
    assert_eq!(RetryPolicy::from_settings(&json!({}), false).max_attempts(), 1);
}

/// A retryable failed attempt journals its usage row and `summary.retry_wait` (`nextAttempt`, `notBefore`,
/// `errorMessage`); the next attempt is `summary.ready` (`nextAttempt` 2) and `summary.effect_pending` (`attempt`
/// 2, no usage yet, a fresh request), which completes. A worker killed during the wait settles `failed`
/// (`interrupted`), or `aborted` after a cancel request, with nothing moved and the preparation removed.
#[test]
fn session_core_compaction_retry_wait_journal_and_kill() {
    let (_dir, session, _tip, mut op, operation) = start_compaction(&[], None, true);
    let first_usage = val(&session, OP_STATE, &operation)["request"]["usageId"].clone();
    op.retry_wait(session.as_ref(), Some(&json!({"totalTokens": 0})), "Overloaded", 1234)
        .unwrap();
    let state = val(&session, OP_STATE, &operation);
    assert_eq!(
        (
            &state["at"],
            &state["nextAttempt"],
            &state["notBefore"],
            &state["errorMessage"]
        ),
        (
            &json!("summary.retry_wait"),
            &json!(2),
            &json!(1234),
            &json!("Overloaded")
        )
    );
    assert_eq!(state["summaryContext"]["retryPolicy"]["maxAttempts"], 4);
    assert_eq!(session.usage_rows().unwrap()[0]["id"], first_usage);
    op.retry(session.as_ref()).unwrap();
    let state = val(&session, OP_STATE, &operation);
    assert_eq!(
        (&state["at"], &state["attempt"], &state["usageIds"]),
        (&json!("summary.effect_pending"), &json!(2), &json!([]))
    );
    assert_ne!(state["request"]["usageId"], first_usage);
    assert_eq!(op.attempt(), 2);
    let path = session.metadata().backing_path.unwrap();
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(
        text.contains(r#""nextAttempt":2"#),
        "summary.ready for the second attempt"
    );
    op.record_usage(session.as_ref(), &json!({"totalTokens": 5})).unwrap();
    assert_eq!(val(&session, OP_STATE, &operation)["attempt"], 2);
    let mut entry = Map::new();
    entry.insert("type".into(), "compaction".into());
    entry.insert("summary".into(), "After a retry.".into());
    let id = op.complete(session.as_ref(), entry).unwrap();
    assert_eq!(tip_id(&session).as_deref(), Some(id.as_str()));

    for cancel in [false, true] {
        let (dir, session, tip, mut op, operation) = start_compaction(&[], None, true);
        op.retry_wait(session.as_ref(), None, "Overloaded", 1234).unwrap();
        if cancel {
            compaction_op::request_cancel(session.as_ref(), 5).unwrap();
        }
        drop(op);
        let (session, recovered) = kill_and_settle(dir.path(), session);
        assert_eq!(
            (recovered.status.as_deref(), recovered.resume),
            (Some(if cancel { "aborted" } else { "failed" }), false)
        );
        if !cancel {
            assert_eq!(val(&session, OP_RESULT, &operation)["error"]["code"], "interrupted");
        }
        assert_idle_at_tip(&session, &tip);
    }
}

/// A state written after the cancel request (the summary's usage, a retry wait, the next attempt) keeps it: every
/// state of the operation starts from the stored control, so a worker killed later still settles `aborted`.
#[test]
fn session_core_compaction_cancel_survives_the_states_written_after_it() {
    let (dir, session, _tip, mut op, operation) = start_compaction(&[], None, false);
    compaction_op::request_cancel(session.as_ref(), 5).unwrap();
    // The summary request was already on its way off the actor: its states commit after the cancel.
    op.request(session.as_ref(), ai::retry::RetryPolicy::default()).unwrap();
    op.retry_wait(session.as_ref(), None, "overloaded", 10).unwrap();
    let state = val(&session, OP_STATE, &operation);
    assert_eq!(state["at"], "summary.retry_wait");
    assert_eq!(
        state["control"],
        json!({"status": "cancel_requested", "requestedAt": 5})
    );
    drop(op);
    let (_session, recovered) = kill_and_settle(dir.path(), session);
    assert_eq!(
        (recovered.status.as_deref(), recovered.resume),
        (Some("aborted"), false)
    );
}
