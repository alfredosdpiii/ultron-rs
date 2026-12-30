//! Summary request attempts (`summary.ready`, `summary.effect_pending`, `summary.retry_wait`)
//! over `&dyn SessionStoragePort`.

use super::OpAt;
use crate::storage_port::ns::OP_STATE;
use crate::storage_port::{SessionStoragePort, StorageWriteOp};
use serde_json::{Map, Value, json};

fn summary_stream_options() -> Value {
    let mut options = super::stream_options();
    options["deferred"] = false.into();
    options
}

pub struct SummaryScope {
    pub operation_id: String,
    pub base: Map<String, Value>,
    pub task: Value,
}

impl SummaryScope {
    pub fn state(&self, at: OpAt, fields: Vec<(&str, Value)>) -> Value {
        let mut state = self.base.clone();
        state.insert("at".into(), at.into());
        if !self.task.is_null() {
            state.insert("task".into(), self.task.clone());
        }
        for (key, value) in fields {
            state.insert(key.into(), value);
        }
        Value::Object(state)
    }

    fn write(&self, at: OpAt, fields: Vec<(&str, Value)>) -> StorageWriteOp {
        StorageWriteOp::set_value(OP_STATE, &self.operation_id, self.state(at, fields))
    }
}

#[derive(Clone, Debug)]
pub struct PortSummaryAttempt {
    context: Value,
    attempt: u64,
    usage_id: Option<String>,
}

impl PortSummaryAttempt {
    pub fn new(result_entry_id: &str, configuration: Value, retry_policy: Value) -> PortSummaryAttempt {
        PortSummaryAttempt {
            context: json!({
                "resultEntryId": result_entry_id,
                "configuration": configuration,
                "streamOptions": summary_stream_options(),
                "retryPolicy": retry_policy,
            }),
            attempt: 1,
            usage_id: None,
        }
    }

    pub fn attempt(&self) -> u64 {
        self.attempt
    }

    pub fn start(&mut self, storage: &dyn SessionStoragePort, scope: &SummaryScope) -> Result<(), String> {
        self.usage_id = None;
        storage
            .commit(&[scope.write(
                OpAt::SummaryReady,
                vec![
                    ("summaryContext", self.context.clone()),
                    ("nextAttempt", json!(self.attempt)),
                ],
            )])
            .map_err(|e| e.to_string())?;
        storage
            .commit(&[scope.write(OpAt::SummaryEffectPending, self.pending_fields())])
            .map_err(|e| e.to_string())?;
        let usage_id = storage.next_id();
        let mut requested = self.pending_fields();
        requested.push(("request", json!({"index": 0, "usageId": usage_id})));
        storage
            .commit(&[scope.write(OpAt::SummaryEffectPending, requested)])
            .map_err(|e| e.to_string())?;
        self.usage_id = Some(usage_id);
        Ok(())
    }

    pub fn retry(&mut self, storage: &dyn SessionStoragePort, scope: &SummaryScope) -> Result<(), String> {
        self.attempt += 1;
        self.start(storage, scope)
    }

    pub fn retry_wait(
        &self,
        scope: &SummaryScope,
        usage: Option<&Value>,
        error: &str,
        not_before: i64,
    ) -> Vec<StorageWriteOp> {
        let mut writes: Vec<StorageWriteOp> = usage.and_then(|usage| self.usage_row(usage)).into_iter().collect();
        writes.push(scope.write(
            OpAt::SummaryRetryWait,
            vec![
                ("summaryContext", self.context.clone()),
                ("nextAttempt", json!(self.attempt + 1)),
                ("notBefore", json!(not_before)),
                ("errorMessage", json!(error)),
            ],
        ));
        writes
    }

    pub fn record_usage(&self, scope: &SummaryScope, usage: &Value) -> Vec<StorageWriteOp> {
        match self.usage_row(usage) {
            Some(row) => vec![row, scope.write(OpAt::SummaryEffectPending, self.pending_fields())],
            None => Vec::new(),
        }
    }

    pub fn pending(&self, scope: &SummaryScope) -> Value {
        scope.state(OpAt::SummaryEffectPending, self.pending_fields())
    }

    fn pending_fields(&self) -> Vec<(&'static str, Value)> {
        vec![
            ("summaryContext", self.context.clone()),
            ("attempt", json!(self.attempt)),
            ("usageIds", json!(self.usage_id.iter().collect::<Vec<_>>())),
        ]
    }

    fn usage_row(&self, usage: &Value) -> Option<StorageWriteOp> {
        Some(StorageWriteOp::usage_row(
            self.usage_id.as_deref()?,
            usage.clone(),
            None,
            false,
            None,
        ))
    }
}

use super::journal::{PortRun, RunCompaction, commit_writes};
use crate::storage_port::MAIN_LANE;
use crate::storage_port::ns::{
    BRANCH_TIP, LANE_STATE, OP_META, OP_PREPARATION, OP_RESULT, OP_TOOL_ARGS, PENDING_ENTRY, PENDING_TOOL_OUTPUT,
};

const FIELD_BOUNDARY: &str = "boundary";
const CONTINUATION_NEED_ASSISTANT: &str = "need_assistant";

impl PortRun {
    /// The checkpoint the operation is at: its continuation and trigger entry (`resumeAfter` of a compaction).
    pub fn checkpoint_resume(&self, storage: &dyn SessionStoragePort) -> Value {
        let state = storage.value(OP_STATE, &self.operation_id).ok().flatten();
        if let Some(resume_after) = state
            .as_ref()
            .map(|state| &state["task"]["boundary"]["resumeAfter"])
            .filter(|resume_after| resume_after.is_object())
        {
            return resume_after.clone();
        }
        let continuation = state
            .and_then(|state| state.get("continuation").cloned())
            .unwrap_or_else(|| json!({"kind": "need_assistant", "overflowRecoveryUsed": false}));
        json!({"continuation": continuation, "triggerEntryId": self.trigger})
    }

    /// The entry the current checkpoint follows.
    pub fn trigger(&self) -> &str {
        &self.trigger
    }

    /// The generation follows an overflow compaction (another overflow fails the run).
    pub fn overflow_recovery_used(&self) -> bool {
        self.overflow_recovery_used
    }

    fn task(&self, storage: &dyn SessionStoragePort, reason: &str, resume_after: Value) -> Value {
        json!({
            "taskId": storage.next_id(), "reason": reason,
            "boundary": {"kind": "resume_checkpoint", "resumeAfter": resume_after},
        })
    }

    pub(super) fn prepare_compaction(&mut self, task: &Value, prepared: Value) -> StorageWriteOp {
        let key = format!("{}:{}", self.operation_id, task["taskId"].as_str().unwrap_or_default());
        self.preparations.push(key.clone());
        StorageWriteOp::set_value(OP_PREPARATION, &key, prepared)
    }

    /// Where the compaction's `summary.*` states go.
    pub(super) fn summary_scope(&self) -> SummaryScope {
        SummaryScope {
            operation_id: self.operation_id.clone(),
            base: self.base(),
            task: self.compaction.as_ref().map_or(Value::Null, |c| c.task.clone()),
        }
    }

    /// The overflowed answer the next [`Run::commit_assistant`] commits starts a compaction (`reason` overflow)
    /// with `prepared` (`ultron.op.preparation`): the request is retried once it completes.
    pub fn compact_with_answer(&mut self, storage: &dyn SessionStoragePort, prepared: Value) {
        let resume_after = json!({
            "continuation": {"kind": "need_assistant", "overflowRecoveryUsed": true},
            "triggerEntryId": self.generation_trigger.as_ref().unwrap_or(&self.trigger),
        });
        let task = self.task(storage, "overflow", resume_after);
        self.compaction_with_answer = Some((task, prepared));
    }

    /// A compaction at the current checkpoint (`reason` threshold, or an overflow compaction a dead worker left,
    /// resuming its `resume_after`): its preparation and `summary.deciding`.
    pub fn begin_compaction(
        &mut self,
        storage: &dyn SessionStoragePort,
        reason: &str,
        prepared: Value,
        resume_after: Option<Value>,
    ) -> Result<(), String> {
        let resume_after = resume_after.unwrap_or_else(|| self.checkpoint_resume(storage));
        let task = self.task(storage, reason, resume_after);
        let preparation = self.prepare_compaction(&task, prepared);
        self.compaction = Some(RunCompaction { task, summary: None });
        let deciding = self.summary_scope().state(OpAt::SummaryDeciding, vec![]);
        commit_writes(
            storage,
            &[
                preparation,
                StorageWriteOp::set_value(OP_STATE, &self.operation_id, deciding),
                StorageWriteOp::set_value(LANE_STATE, MAIN_LANE, self.lane_state(true)),
            ],
        )
    }

    /// The summary request is prepared: `summary.ready`, `summary.effect_pending`, then the request with its usage
    /// id. Returns the compaction entry's id.
    pub fn compaction_request(
        &mut self,
        storage: &dyn SessionStoragePort,
        retry_policy: Value,
    ) -> Result<String, String> {
        let result_entry_id = storage.next_id();
        let mut attempt = PortSummaryAttempt::new(&result_entry_id, self.config.clone(), retry_policy);
        attempt.start(storage, &self.summary_scope())?;
        if let Some(compaction) = self.compaction.as_mut() {
            compaction.summary = Some(attempt);
        }
        Ok(result_entry_id)
    }

    pub fn compaction_task_id(&self) -> Option<String> {
        self.compaction.as_ref()?.task["taskId"].as_str().map(str::to_string)
    }

    fn summary_attempt(&self) -> Option<&PortSummaryAttempt> {
        self.compaction.as_ref()?.summary.as_ref()
    }

    /// A retryable failed attempt: its response's usage row (when it reported one) and `summary.retry_wait` until
    /// `not_before` with the next attempt and the error (`publishAttemptResult`).
    pub fn compaction_retry_wait(
        &mut self,
        storage: &dyn SessionStoragePort,
        usage: Option<&Value>,
        error: &str,
        not_before: i64,
    ) -> Result<(), String> {
        let Some(attempt) = self.summary_attempt() else {
            return Ok(());
        };
        let writes = attempt.retry_wait(&self.summary_scope(), usage, error, not_before);
        commit_writes(storage, &writes)
    }

    /// The wait ended: the next attempt (`runStructuralRetryWait`).
    pub fn compaction_retry(&mut self, storage: &dyn SessionStoragePort) -> Result<(), String> {
        let scope = self.summary_scope();
        match self.compaction.as_mut().and_then(|c| c.summary.as_mut()) {
            Some(attempt) => attempt.retry(storage, &scope),
            None => Ok(()),
        }
    }

    /// The compaction's state before it commits: `summary.effect_pending` once requested, else `summary.deciding`.
    fn summary_current(&self) -> Value {
        let scope = self.summary_scope();
        match self.summary_attempt() {
            Some(attempt) => attempt.pending(&scope),
            None => scope.state(OpAt::SummaryDeciding, vec![]),
        }
    }

    /// The summary response arrived: its usage row, with the state that lists it.
    pub fn compaction_usage(&mut self, storage: &dyn SessionStoragePort, usage: &Value) -> Result<(), String> {
        let Some(attempt) = self.summary_attempt() else {
            return Ok(());
        };
        let writes = attempt.record_usage(&self.summary_scope(), usage);
        if writes.is_empty() {
            return Ok(());
        }
        commit_writes(storage, &writes)
    }

    /// The state a compaction resumes its checkpoint with: the next generation's `assistant.ready` (its state
    /// carries the summary's fields, as `assistantReadyAtBoundary` spreads the scope it is given) when the
    /// checkpoint needs an answer, else the checkpoint itself (the run may finish).
    fn resumed_state(&mut self, storage: &dyn SessionStoragePort, current: Value) -> Value {
        let task = self.compaction.as_ref().map_or(Value::Null, |c| c.task.clone());
        let resume_after = &task["boundary"]["resumeAfter"];
        let continuation = &resume_after["continuation"];
        if continuation["kind"] == CONTINUATION_NEED_ASSISTANT {
            self.overflow_recovery_used = continuation["overflowRecoveryUsed"] == true;
            self.generation_trigger = resume_after["triggerEntryId"]
                .as_str()
                .map(str::to_string)
                .filter(|t| *t != self.trigger);
            self.step_id = storage.next_id();
            self.ready_written = true;
            let mut ready = current.as_object().cloned().unwrap_or_default();
            ready.insert("at".into(), OpAt::AssistantReady.into());
            ready.insert("generationContext".into(), self.generation_context());
            ready.insert("nextAttempt".into(), 1.into());
            return Value::Object(ready);
        }
        let mut state = self.scope(OpAt::Checkpoint);
        state.insert("continuation".into(), continuation.clone());
        state.insert("triggerEntryId".into(), resume_after["triggerEntryId"].clone());
        Value::Object(state)
    }

    fn commit_compaction_entry(
        &mut self,
        storage: &dyn SessionStoragePort,
        result_entry_id: &str,
        entry: Map<String, Value>,
        mut writes: Vec<StorageWriteOp>,
    ) -> Result<(), String> {
        let tip = storage.branch_tip(MAIN_LANE).ok().flatten().flatten();
        let current = self.summary_current();
        let resumed = self.resumed_state(storage, current);
        self.compaction = None;
        writes.extend([
            StorageWriteOp::entry(result_entry_id, tip.as_deref(), entry),
            StorageWriteOp::set_value(BRANCH_TIP, MAIN_LANE, result_entry_id.into()),
            StorageWriteOp::set_value(OP_STATE, &self.operation_id, resumed),
            StorageWriteOp::set_value(LANE_STATE, MAIN_LANE, self.lane_state(true)),
        ]);
        commit_writes(storage, &writes)
    }

    pub fn complete_compaction(
        &mut self,
        storage: &dyn SessionStoragePort,
        result_entry_id: &str,
        entry: Map<String, Value>,
    ) -> Result<(), String> {
        self.commit_compaction_entry(storage, result_entry_id, entry, Vec::new())
    }

    pub fn complete_compaction_from_hook(
        &mut self,
        storage: &dyn SessionStoragePort,
        entry: Map<String, Value>,
        usage: Option<Value>,
    ) -> Result<String, String> {
        let result_entry_id = storage.next_id();
        let writes: Vec<StorageWriteOp> = usage
            .map(|usage| StorageWriteOp::usage_row(&storage.next_id(), usage, None, false, None))
            .into_iter()
            .collect();
        self.commit_compaction_entry(storage, &result_entry_id, entry, writes)?;
        Ok(result_entry_id)
    }

    /// A `before_compaction` hook declined the threshold compaction: the checkpoint resumes without one (a run that
    /// may finish just finishes).
    /// Returns whether the checkpoint resumed (its boundary: `placement`, the entries waiting for it, commits with
    /// the next generation's `assistant.ready`).
    pub fn decline_compaction(
        &mut self,
        storage: &dyn SessionStoragePort,
        placement: Vec<StorageWriteOp>,
    ) -> Result<bool, String> {
        let needs_answer = self.compaction.as_ref().is_some_and(|c| {
            c.task[FIELD_BOUNDARY]["resumeAfter"]["continuation"]["kind"] == CONTINUATION_NEED_ASSISTANT
        });
        if !needs_answer {
            self.compaction = None;
            return Ok(false);
        }
        let current = self.summary_current();
        let resumed = self.resumed_state(storage, current);
        self.compaction = None;
        let mut writes = placement;
        writes.extend([
            StorageWriteOp::set_value(OP_STATE, &self.operation_id, resumed),
            StorageWriteOp::set_value(LANE_STATE, MAIN_LANE, self.lane_state(true)),
        ]);
        commit_writes(storage, &writes)?;
        Ok(true)
    }

    /// The compaction failed: nothing more is written until the run ends (failed).
    pub fn abandon_compaction(&mut self) {
        self.compaction = None;
    }

    pub(super) fn tools_state(&self) -> Value {
        let calls: Vec<Value> = self
            .calls
            .iter()
            .map(|c| {
                let mut call = Map::new();
                call.insert("status".into(), c.status.into());
                call.insert("sourceIndex".into(), c.source_index.into());
                call.insert("resultEntryId".into(), c.result_entry_id.clone().into());
                match c.status {
                    "effect_pending" => {
                        call.insert("replay".into(), "never".into());
                    }
                    "outcome_ready" | "completed" => {
                        call.insert("terminate".into(), false.into());
                    }
                    _ => {}
                }
                Value::Object(call)
            })
            .collect();
        let mut state = self.scope(OpAt::Tools);
        state.insert(
            "batch".into(),
            json!({
                "assistantEntryId": self.assistant_entry_id, "configuration": self.config, "turnId": self.step_id,
                "calls": calls,
            }),
        );
        Value::Object(state)
    }

    fn call_index(&self, call_id: &str) -> Option<usize> {
        self.calls.iter().position(|c| c.call_id == call_id)
    }

    /// A tool call starts: its arguments and `effect_pending` (never replayed).
    pub fn tool_started(&mut self, storage: &dyn SessionStoragePort, call_id: &str, args: Value) -> Result<(), String> {
        let Some(i) = self.call_index(call_id) else {
            return Ok(());
        };
        self.calls[i].status = "effect_pending";
        let key = format!("{}:{}:{}", self.operation_id, self.step_id, self.calls[i].source_index);
        commit_writes(
            storage,
            &[
                StorageWriteOp::set_value(OP_TOOL_ARGS, &key, args),
                StorageWriteOp::set_value(OP_STATE, &self.operation_id, self.tools_state()),
            ],
        )?;
        Ok(())
    }

    /// A tool call's result message: pending until every call of the batch has one, then the results are
    /// committed as entries in source order and the run checkpoints for the next response.
    pub fn tool_finished(
        &mut self,
        storage: &dyn SessionStoragePort,
        call_id: &str,
        mut result: Value,
    ) -> Result<(), String> {
        let Some(i) = self.call_index(call_id) else {
            return Ok(());
        };
        if result["isError"] == true && result.get("details") == Some(&json!({})) {
            result.as_object_mut().map(|m| m.shift_remove("details"));
        }
        self.calls[i].status = "outcome_ready";
        self.calls[i].result = Some(result.clone());
        let result_id = self.calls[i].result_entry_id.clone();
        commit_writes(
            storage,
            &[
                StorageWriteOp::set_value(PENDING_ENTRY, &result_id, json!({"type": "message", "payload": result})),
                StorageWriteOp::delete_value(PENDING_TOOL_OUTPUT, format!("{}:{}", self.operation_id, result_id)),
                StorageWriteOp::set_value(OP_STATE, &self.operation_id, self.tools_state()),
            ],
        )?;
        if self.calls.iter().any(|c| c.result.is_none()) {
            return Ok(());
        }
        let mut writes = Vec::new();
        let mut tip = storage.branch_tip(MAIN_LANE).ok().flatten().flatten();
        for call in &self.calls {
            writes.push(StorageWriteOp::message_entry(
                &call.result_entry_id,
                tip.as_deref(),
                call.result.clone().unwrap_or_default(),
            ));
            writes.push(StorageWriteOp::delete_value(PENDING_ENTRY, &call.result_entry_id));
            tip = Some(call.result_entry_id.clone());
        }
        let last = tip.unwrap_or_default();
        writes.push(StorageWriteOp::set_value(BRANCH_TIP, MAIN_LANE, last.clone().into()));
        for call in &self.calls {
            let key = format!("{}:{}:{}", self.operation_id, self.step_id, call.source_index);
            writes.push(StorageWriteOp::delete_value(OP_TOOL_ARGS, &key));
        }
        self.trigger = last;
        self.calls.clear();
        writes.push(StorageWriteOp::set_value(
            OP_STATE,
            &self.operation_id,
            self.checkpoint(json!({"kind": "need_assistant", "overflowRecoveryUsed": false})),
        ));
        commit_writes(storage, &writes)?;
        Ok(())
    }

    /// A cancel request (`requestCancel`): the operation's control becomes `cancel_requested` in its current state
    /// and every later state; the lane's state is rewritten with it.
    pub fn request_cancel(&mut self, storage: &dyn SessionStoragePort, requested_at: i64) -> Result<(), String> {
        self.control = json!({"status": "cancel_requested", "requestedAt": requested_at});
        let mut state = storage
            .value(OP_STATE, &self.operation_id)
            .ok()
            .flatten()
            .unwrap_or_else(|| Value::Object(self.scope(OpAt::Checkpoint)));
        state["control"] = self.control.clone();
        commit_writes(
            storage,
            &[
                StorageWriteOp::set_value(OP_STATE, &self.operation_id, state),
                StorageWriteOp::set_value(LANE_STATE, MAIN_LANE, self.lane_state(true)),
            ],
        )?;
        Ok(())
    }

    /// The terminal transaction of a run that ended because it was cancelled: status `aborted`.
    pub fn finish_aborted(&self, storage: &dyn SessionStoragePort) -> Result<(), String> {
        self.finish_as(storage, "aborted", None, None)
    }

    /// `prepareGeneration`'s `configuration_failure` (generation.ts): the generation's `assistant.ready` commits
    /// (its context names the configuration), then the run fails with `code`, `message` and `details` before any
    /// request.
    pub fn fail_configuration(
        mut self,
        storage: &dyn SessionStoragePort,
        code: &str,
        message: &str,
        details: Value,
    ) -> Result<(), String> {
        self.attempt = 1;
        self.generation_trigger = None;
        self.step_id = storage.next_id();
        self.commit_ready(storage, Vec::new())?;
        self.finish_as(storage, "failed", Some((code, message)), Some(details))
    }

    /// The terminal transaction: the operation is removed, its result recorded and the lane idle again.
    /// `error` is `(code, message)` for a failed run. It changes nothing in memory: after a failed commit the same
    /// terminal transaction can be committed again.
    pub fn finish(&self, storage: &dyn SessionStoragePort, error: Option<(&str, &str)>) -> Result<(), String> {
        let status = if error.is_some() { "failed" } else { "completed" };
        self.finish_as(storage, status, error, None)
    }

    fn finish_as(
        &self,
        storage: &dyn SessionStoragePort,
        status: &str,
        error: Option<(&str, &str)>,
        details: Option<Value>,
    ) -> Result<(), String> {
        let ended_at = storage.now_ms();
        let mut result = Map::new();
        result.insert("operationId".into(), self.operation_id.clone().into());
        result.insert("kind".into(), "run".into());
        result.insert("status".into(), status.into());
        if let Some((code, message)) = error {
            let mut error = json!({"code": code, "message": message});
            if let Some(details) = details {
                error["details"] = details;
            }
            result.insert("error".into(), error);
        }
        result.insert(
            "fromTipId".into(),
            self.source_tip.clone().map_or(Value::Null, Value::from),
        );
        let tip = storage.branch_tip(MAIN_LANE).ok().flatten().flatten();
        result.insert("tipId".into(), tip.map_or(Value::Null, Value::from));
        result.insert("startedAt".into(), self.started_at.into());
        result.insert("endedAt".into(), ended_at.into());
        let mut writes = vec![
            StorageWriteOp::delete_value(OP_META, &self.operation_id),
            StorageWriteOp::delete_value(OP_STATE, &self.operation_id),
        ];
        writes.extend(
            self.preparations
                .iter()
                .map(|key| StorageWriteOp::delete_value(OP_PREPARATION, key)),
        );
        writes.extend([
            StorageWriteOp::set_value(OP_RESULT, &self.operation_id, Value::Object(result)),
            StorageWriteOp::set_value(LANE_STATE, MAIN_LANE, self.lane_state(false)),
        ]);
        commit_writes(storage, &writes)?;
        Ok(())
    }
}
