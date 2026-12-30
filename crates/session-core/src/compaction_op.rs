//! A manual compaction or a tree navigation as the harness journals its operation (`runtime/lane.ts`
//! `acceptCompaction` / `acceptNavigation`, `runtime/drive/structural.ts`): the preparation and the operation in
//! `summary.deciding`, `summary.ready`, `summary.effect_pending` (before the request, with the request, then with
//! its usage row), and the terminal transaction that commits the compaction entry (or the branch summary), moves
//! the tip and records the result. A navigation without a summary is admitted at `navigation.ready_to_commit` and
//! committed by its own terminal transaction (`commitNavigation`).

use crate::storage_port::MAIN_LANE;
use crate::storage_port::ns::{
    BRANCH_TIP, ENTRY_LABEL, LANE_CONFIG, LANE_STATE, OP_META, OP_PREPARATION, OP_RESULT, OP_STATE,
};
use crate::storage_port::run::summary::{PortSummaryAttempt as SummaryAttempt, SummaryScope as Scope};
use crate::storage_port::run::{OpAt, default_settings};
use crate::storage_port::{SessionStoragePort, StorageWriteOp};
use ai::retry::RetryPolicy;
use serde_json::{Map, Value, json};

fn mint(storage: &dyn SessionStoragePort) -> String {
    storage.next_id()
}

fn now(storage: &dyn SessionStoragePort) -> i64 {
    storage.now_ms()
}

fn commit_op(storage: &dyn SessionStoragePort, writes: &[StorageWriteOp]) -> Result<(), String> {
    storage.commit(writes).map(|_| ()).map_err(|err| err.to_string())
}

/// A compaction's durable preparation (`ultron.op.preparation`): what it summarizes, keeps, and the settings it ran with.
pub fn prepared_value(
    preparation: &compaction::CompactionPreparation,
    retained_tail: &[Value],
    settings: &Value,
) -> Value {
    let file_ops = &preparation.file_ops;
    json!({
        "kind": "compaction",
        "messagesToSummarize": preparation.messages_to_summarize,
        "turnPrefixMessages": preparation.turn_prefix_messages,
        "retainedTail": retained_tail,
        "isSplitTurn": preparation.is_split_turn,
        "tokensBefore": preparation.tokens_before,
        "fileOps": {"read": file_ops.read, "written": file_ops.written, "edited": file_ops.edited},
        "settings": settings,
    })
}

/// One structural operation in progress: a compaction, or a navigation (with or without a branch summary).
pub struct CompactionOp {
    /// `compaction` or `navigation` (the intent and the result's kind).
    kind: &'static str,
    /// A navigation's target (`None`: the root) and the label it sets.
    target: Option<String>,
    label: Option<String>,
    /// Where a navigation without a summary puts its label: the selected entry (AgentSession `navigateTree`).
    label_entry: Option<String>,
    operation_id: String,
    task_id: String,
    pub result_entry_id: String,
    /// The summary request, once made, and the policy it retries under.
    summary: Option<SummaryAttempt>,
    retry: RetryPolicy,
    source_tip: Option<String>,
    started_at: i64,
    last_operation_id: Value,
    inbox: Value,
    task: Value,
}

impl CompactionOp {
    fn preparation_key(&self) -> String {
        format!("{}:{}", self.operation_id, self.task_id)
    }

    pub fn operation_id(&self) -> &str {
        &self.operation_id
    }

    /// The fields every state starts with. The control is the stored one: a cancel request ([`request_cancel`],
    /// made on the actor while the summary runs off it) stays recorded in every later state, so a worker that dies
    /// after it is settled `aborted`.
    fn scope(&self, session: &dyn SessionStoragePort) -> Scope {
        let control = session
            .value(OP_STATE, &self.operation_id)
            .ok()
            .flatten()
            .map(|state| state["control"].clone())
            .filter(Value::is_object)
            .unwrap_or_else(|| json!({"status": "running"}));
        let mut base = Map::new();
        base.insert("control".into(), control);
        base.insert("settings".into(), default_settings());
        base.insert("latestAssistantEntryId".into(), Value::Null);
        Scope {
            operation_id: self.operation_id.clone(),
            base,
            task: self.task.clone(),
        }
    }

    fn state(&self, session: &dyn SessionStoragePort, at: OpAt, extra: Vec<(&str, Value)>) -> Value {
        self.scope(session).state(at, extra)
    }

    fn lane_state(&self, running: bool) -> Value {
        if running {
            json!({"currentOperationId": self.operation_id, "lastOperationId": self.last_operation_id, "inbox": self.inbox})
        } else {
            json!({"currentOperationId": null, "lastOperationId": self.operation_id, "inbox": self.inbox})
        }
    }

    /// Admit the operation with its preparation (`retained_tail`: the kept messages): `summary.deciding`, where the
    /// `session_before_compact` hook decides before any request ([`CompactionOp::request`]).
    pub fn begin(
        session: &dyn SessionStoragePort,
        preparation: &compaction::CompactionPreparation,
        retained_tail: &[Value],
        custom_instructions: Option<&str>,
    ) -> Result<CompactionOp, String> {
        let operation_id = mint(session);
        let task_id = mint(session);
        let lane = session
            .value(LANE_STATE, MAIN_LANE)
            .ok()
            .flatten()
            .unwrap_or(Value::Null);
        let mut task = json!({"taskId": task_id, "reason": "manual"});
        let mut intent = json!({"kind": "compaction"});
        if let Some(instructions) = custom_instructions {
            task["customInstructions"] = json!(instructions);
            intent["customInstructions"] = json!(instructions);
        }
        task["boundary"] = json!({"kind": "finish"});
        let op = CompactionOp {
            kind: "compaction",
            target: None,
            label: None,
            label_entry: None,
            source_tip: session.branch_tip(MAIN_LANE).ok().flatten().flatten(),
            started_at: now(session),
            last_operation_id: lane["lastOperationId"].clone(),
            inbox: lane.get("inbox").cloned().unwrap_or_else(|| json!([])),
            task,
            result_entry_id: String::new(),
            summary: None,
            retry: RetryPolicy::default(),
            operation_id,
            task_id,
        };
        let prepared = prepared_value(preparation, retained_tail, &default_settings()["compaction"]);
        let meta = json!({
            "operationId": op.operation_id, "lane": MAIN_LANE, "sourceTipId": op.source_tip, "startedAt": op.started_at,
            "intent": intent,
        });
        commit_op(
            session,
            &[
                StorageWriteOp::set_value(OP_PREPARATION, op.preparation_key(), prepared),
                StorageWriteOp::set_value(OP_META, &op.operation_id, meta),
                StorageWriteOp::set_value(
                    OP_STATE,
                    &op.operation_id,
                    op.state(session, OpAt::SummaryDeciding, vec![]),
                ),
                StorageWriteOp::set_value(LANE_STATE, MAIN_LANE, op.lane_state(true)),
            ],
        )?;
        Ok(op)
    }

    fn navigation(
        session: &dyn SessionStoragePort,
        target: Option<&str>,
        label: Option<&str>,
        task: Value,
    ) -> CompactionOp {
        let lane = session
            .value(LANE_STATE, MAIN_LANE)
            .ok()
            .flatten()
            .unwrap_or(Value::Null);
        CompactionOp {
            kind: "navigation",
            target: target.map(str::to_string),
            label: label.map(str::to_string),
            label_entry: target.map(str::to_string),
            source_tip: session.branch_tip(MAIN_LANE).ok().flatten().flatten(),
            started_at: now(session),
            last_operation_id: lane["lastOperationId"].clone(),
            inbox: lane.get("inbox").cloned().unwrap_or_else(|| json!([])),
            task,
            result_entry_id: String::new(),
            summary: None,
            retry: RetryPolicy::default(),
            operation_id: String::new(),
            task_id: String::new(),
        }
    }

    fn navigation_meta(&self, summarize: bool, custom_instructions: Option<&str>) -> Value {
        let mut intent = json!({"kind": "navigation", "targetId": self.target, "summarize": summarize});
        if let Some(label) = &self.label {
            intent["label"] = json!(label);
        }
        if let Some(instructions) = custom_instructions {
            intent["customInstructions"] = json!(instructions);
        }
        json!({
            "operationId": self.operation_id, "lane": MAIN_LANE, "sourceTipId": self.source_tip,
            "startedAt": self.started_at, "intent": intent,
        })
    }

    /// The navigation task's `commit_navigation` boundary, with the instructions and label it runs with.
    fn navigation_task(&self, custom_instructions: Option<&str>) -> Value {
        let mut task = json!({"taskId": self.task_id});
        if let Some(instructions) = custom_instructions {
            task["customInstructions"] = json!(instructions);
        }
        let mut boundary = json!({"kind": "commit_navigation", "targetId": self.target});
        if let Some(label) = &self.label {
            boundary["label"] = json!(label);
        }
        task["boundary"] = boundary;
        task
    }

    /// Admit a summarized navigation to `target` with its preparation (`preparation`: the branch left, as
    /// `prepareBranchEntries` reduces it): `summary.deciding` with a `commit_navigation` boundary, where the
    /// `session_before_tree` hook decides before any request.
    pub fn begin_navigation(
        session: &dyn SessionStoragePort,
        target: Option<&str>,
        preparation: &compaction::BranchPreparation,
        custom_instructions: Option<&str>,
        label: Option<&str>,
    ) -> Result<CompactionOp, String> {
        let mut op = CompactionOp::navigation(session, target, label, Value::Null);
        op.operation_id = mint(session);
        op.task_id = mint(session);
        op.task = op.navigation_task(custom_instructions);
        let ops = &preparation.file_ops;
        let prepared = json!({
            "kind": "branch_summary", "messages": preparation.messages,
            "fileOps": {"read": ops.read, "written": ops.written, "edited": ops.edited},
            "totalTokens": preparation.total_tokens,
        });
        commit_op(
            session,
            &[
                StorageWriteOp::set_value(OP_PREPARATION, op.preparation_key(), prepared),
                StorageWriteOp::set_value(OP_META, &op.operation_id, op.navigation_meta(true, custom_instructions)),
                StorageWriteOp::set_value(
                    OP_STATE,
                    &op.operation_id,
                    op.state(session, OpAt::SummaryDeciding, vec![]),
                ),
                StorageWriteOp::set_value(LANE_STATE, MAIN_LANE, op.lane_state(true)),
            ],
        )?;
        Ok(op)
    }

    /// Admit a navigation without a summary: `navigation.ready_to_commit` ([`CompactionOp::commit_navigation`]);
    /// its label goes on `label_entry` (default: the target).
    pub fn begin_direct_navigation(
        session: &dyn SessionStoragePort,
        target: Option<&str>,
        label: Option<&str>,
        label_entry: Option<&str>,
    ) -> Result<CompactionOp, String> {
        let mut op = CompactionOp::navigation(session, target, label, Value::Null);
        op.label_entry = label_entry.map(str::to_string).or_else(|| op.target.clone());
        op.operation_id = mint(session);
        let mut extra = vec![("targetId", json!(op.target))];
        if let Some(label) = &op.label {
            extra.push(("label", json!(label)));
            if op.label_entry != op.target {
                extra.push(("labelEntryId", json!(op.label_entry)));
            }
        }
        commit_op(
            session,
            &[
                StorageWriteOp::set_value(OP_META, &op.operation_id, op.navigation_meta(false, None)),
                StorageWriteOp::set_value(
                    OP_STATE,
                    &op.operation_id,
                    op.state(session, OpAt::NavigationReadyToCommit, extra),
                ),
                StorageWriteOp::set_value(LANE_STATE, MAIN_LANE, op.lane_state(true)),
            ],
        )?;
        Ok(op)
    }

    /// Commit a navigation without a summary: the tip moves to the target (labelled) and the operation ends.
    pub fn commit_navigation(self, session: &dyn SessionStoragePort) -> Result<Option<String>, String> {
        let mut writes = vec![StorageWriteOp::set_value(
            BRANCH_TIP,
            MAIN_LANE,
            self.target.clone().map_or(Value::Null, Value::from),
        )];
        if let (Some(entry), Some(label)) = (&self.label_entry, &self.label) {
            writes.push(StorageWriteOp::set_value(ENTRY_LABEL, entry, label.clone().into()));
        }
        writes.extend(self.terminal(session, "completed", self.target.as_deref(), None));
        commit_op(session, &writes)?;
        Ok(self.target)
    }

    /// Commit the branch summary `entry` (without id, parent and `fromId`) under the target as the new tip, its
    /// label on the summary (AgentSession `navigateTree`), and end the operation; `usage`: a hook's summary usage,
    /// recorded as a usage row (a model summary's row was recorded with its response).
    pub fn complete_navigation(
        mut self,
        session: &dyn SessionStoragePort,
        mut entry: Map<String, Value>,
        hook_usage: Option<Value>,
    ) -> Result<String, String> {
        if self.result_entry_id.is_empty() {
            self.result_entry_id = mint(session);
        }
        let mut writes: Vec<StorageWriteOp> = hook_usage
            .map(|usage| StorageWriteOp::usage_row(&mint(session), usage, None, false, None))
            .into_iter()
            .collect();
        let id = self.result_entry_id.clone();
        let target = self.target.clone().map_or(Value::Null, Value::from);
        let mut fields = Map::new();
        fields.insert("type".into(), "branch_summary".into());
        fields.insert(
            "fromId".into(),
            self.source_tip.clone().map_or(Value::Null, Value::from),
        );
        fields.append(&mut entry);
        writes.extend([
            StorageWriteOp::set_value(BRANCH_TIP, MAIN_LANE, target),
            StorageWriteOp::entry(&id, self.target.as_deref(), fields),
            StorageWriteOp::set_value(BRANCH_TIP, MAIN_LANE, id.clone().into()),
        ]);
        if let Some(label) = &self.label {
            writes.push(StorageWriteOp::set_value(ENTRY_LABEL, &id, label.clone().into()));
        }
        writes.extend(self.terminal(session, "completed", Some(&id), None));
        commit_op(session, &writes)?;
        Ok(id)
    }

    /// End the operation `declined` (a `session_before_tree` hook cancelled the navigation); the branch is
    /// unchanged.
    pub fn decline(self, session: &dyn SessionStoragePort) -> Result<(), String> {
        let writes = self.terminal(session, "declined", self.source_tip.as_deref(), None);
        commit_op(session, &writes)
    }

    /// Prepare the summary request under `retry`: `summary.ready`, `summary.effect_pending`, and the request with
    /// its usage id.
    pub fn request(&mut self, session: &dyn SessionStoragePort, retry: RetryPolicy) -> Result<(), String> {
        self.result_entry_id = mint(session);
        self.retry = retry;
        let configuration = session
            .value(LANE_CONFIG, MAIN_LANE)
            .ok()
            .flatten()
            .unwrap_or(Value::Null);
        let mut attempt = SummaryAttempt::new(&self.result_entry_id, configuration, retry.journal_value());
        let scope = self.scope(session);
        attempt.start(session, &scope)?;
        self.summary = Some(attempt);
        Ok(())
    }

    /// The summary task's id (the harness's retry `step`).
    pub fn task_id(&self) -> &str {
        &self.task_id
    }

    /// The summary attempt in progress (1-based).
    pub fn attempt(&self) -> u64 {
        self.summary.as_ref().map_or(1, SummaryAttempt::attempt)
    }

    /// A retryable failed attempt (`publishAttemptResult`): its response's usage row (when it reported one) and
    /// `summary.retry_wait` until `not_before` with the next attempt and the error.
    pub fn retry_wait(
        &mut self,
        session: &dyn SessionStoragePort,
        usage: Option<&Value>,
        error: &str,
        not_before: i64,
    ) -> Result<(), String> {
        let Some(attempt) = &self.summary else {
            return Ok(());
        };
        let writes = attempt.retry_wait(&self.scope(session), usage, error, not_before);
        commit_op(session, &writes)
    }

    /// The wait ended (`runStructuralRetryWait`): the next attempt's `summary.ready`, `summary.effect_pending` and
    /// request.
    pub fn retry(&mut self, session: &dyn SessionStoragePort) -> Result<(), String> {
        let scope = self.scope(session);
        match self.summary.as_mut() {
            Some(attempt) => attempt.retry(session, &scope),
            None => Ok(()),
        }
    }

    /// The summary response arrived: its usage row, with the state that lists it.
    pub fn record_usage(&self, session: &dyn SessionStoragePort, usage: &Value) -> Result<(), String> {
        let Some(attempt) = &self.summary else {
            return Ok(());
        };
        let writes = attempt.record_usage(&self.scope(session), usage);
        if writes.is_empty() {
            return Ok(());
        }
        commit_op(session, &writes)
    }

    fn terminal(
        &self,
        session: &dyn SessionStoragePort,
        status: &str,
        tip: Option<&str>,
        error: Option<&str>,
    ) -> Vec<StorageWriteOp> {
        let mut result = json!({
            "operationId": self.operation_id, "kind": self.kind, "status": status, "fromTipId": self.source_tip,
            "tipId": tip, "startedAt": self.started_at, "endedAt": now(session),
        });
        if let Some(message) = error {
            let code = if self.kind == "compaction" {
                "compaction_failed"
            } else {
                "summarization_failed"
            };
            result["error"] = json!({"code": code, "message": message});
        }
        let mut writes = vec![
            StorageWriteOp::delete_value(OP_META, &self.operation_id),
            StorageWriteOp::delete_value(OP_STATE, &self.operation_id),
        ];
        if !self.task.is_null() {
            writes.push(StorageWriteOp::delete_value(OP_PREPARATION, self.preparation_key()));
        }
        writes.extend([
            StorageWriteOp::set_value(OP_RESULT, &self.operation_id, result),
            StorageWriteOp::set_value(LANE_STATE, MAIN_LANE, self.lane_state(false)),
        ]);
        writes
    }

    /// Commit the compaction entry (`entry` without id and parent) as the new tip and end the operation.
    pub fn complete(self, session: &dyn SessionStoragePort, entry: Map<String, Value>) -> Result<String, String> {
        let id = self.result_entry_id.clone();
        let mut writes = vec![
            StorageWriteOp::entry(&id, self.source_tip.as_deref(), entry),
            StorageWriteOp::set_value(BRANCH_TIP, MAIN_LANE, id.clone().into()),
        ];
        writes.extend(self.terminal(session, "completed", Some(&id), None));
        commit_op(session, &writes)?;
        Ok(id)
    }

    /// End the operation as aborted (a cancel request, or a hook that cancelled it); the branch is unchanged.
    pub fn abort(self, session: &dyn SessionStoragePort) -> Result<(), String> {
        let writes = self.terminal(session, "aborted", self.source_tip.as_deref(), None);
        commit_op(session, &writes)
    }

    /// End the operation as failed; the branch is unchanged.
    pub fn fail(self, session: &dyn SessionStoragePort, message: &str) -> Result<(), String> {
        let writes = self.terminal(session, "failed", self.source_tip.as_deref(), Some(message));
        commit_op(session, &writes)
    }
}

/// A cancel request for the lane's compaction or navigation operation in progress (`requestOperationAbort`): its state's control
/// becomes `cancel_requested`, so a worker that dies before the terminal transaction is settled `aborted`.
pub fn request_cancel(session: &dyn SessionStoragePort, requested_at: i64) -> Result<(), String> {
    let Some(operation) = session
        .value(LANE_STATE, MAIN_LANE)
        .ok()
        .flatten()
        .and_then(|lane| lane["currentOperationId"].as_str().map(str::to_string))
    else {
        return Ok(());
    };
    if session
        .value(OP_META, &operation)
        .ok()
        .flatten()
        .is_none_or(|meta| !matches!(meta["intent"]["kind"].as_str(), Some("compaction" | "navigation")))
    {
        return Ok(());
    }
    let Some(mut state) = session.value(OP_STATE, &operation).ok().flatten() else {
        return Ok(());
    };
    if state["control"]["status"] == "cancel_requested" {
        return Ok(());
    }
    state["control"] = json!({"status": "cancel_requested", "requestedAt": requested_at});
    commit_op(session, &[StorageWriteOp::set_value(OP_STATE, &operation, state)])
}
