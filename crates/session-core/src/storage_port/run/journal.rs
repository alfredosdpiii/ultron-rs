//! Core operation journal lifecycle for one run on lane `main` over `&dyn SessionStoragePort`.

use super::{FrameEncoder, OpAt, retry_policy, stream_options};
use crate::storage_port::MAIN_LANE;
use crate::storage_port::ns::{BRANCH_TIP, LANE_CONFIG, LANE_STATE, OP_META, OP_STATE, PENDING_ENTRY, PENDING_FRAMES};
use crate::storage_port::{SessionStoragePort, StorageWriteOp};
use jsrt::json::number as num;
use serde_json::{Map, Value, json};
use std::time::{Duration, Instant};

const FRAME_WINDOW: Duration = Duration::from_millis(100);
const BLOCK_TYPE_TOOL_CALL: &str = "toolCall";

fn value_opt_str(value: &Value) -> Option<String> {
    value.as_str().map(str::to_string)
}

fn non_null_or(value: &Value, default: impl FnOnce() -> Value) -> Value {
    if value.is_null() { default() } else { value.clone() }
}

pub(super) fn commit_writes(storage: &dyn SessionStoragePort, writes: &[StorageWriteOp]) -> Result<(), String> {
    storage.commit(writes).map(|_| ()).map_err(|e| e.to_string())
}

#[derive(Clone, Debug)]
pub(super) struct RunToolCallState {
    pub(super) source_index: usize,
    pub(super) call_id: String,
    pub(super) result_entry_id: String,
    pub(super) status: &'static str,
    pub(super) result: Option<Value>,
}

/// One open operation's journal writer. Some transitions change their fields before their commit: after a method
/// returns an error the stored state is behind the fields, so the run is not written again (the session's
/// `RunJournal` stops at its first write error and leaves the operation open for recovery).
pub struct PortRun {
    pub(super) operation_id: String,
    pub(super) config: Value,
    pub(super) settings: Value,
    pub(super) source_tip: Option<String>,
    pub(super) started_at: i64,
    pub(super) last_operation_id: Value,
    pub(super) latest_assistant: Option<String>,
    pub(super) trigger: String,
    pub(super) step_id: String,
    pub(super) response_entry_id: String,
    pub(super) usage_id: String,
    pub(super) calls: Vec<RunToolCallState>,
    pub(super) assistant_entry_id: String,
    pub(super) encoder: FrameEncoder,
    /// A text, thinking or tool-call delta frame not committed yet, and when it began: the deltas of one block that
    /// arrive within [`FRAME_WINDOW`] commit as one frame (see [`Run::stream_event`]).
    pub(super) held: Option<(Value, Instant)>,
    /// The operation's control state: running, or cancel requested (`{status, requestedAt}`).
    pub(super) control: Value,
    /// The lane's queued messages (`ultron.lane.state` `inbox`) while the run is current.
    pub(super) inbox: Value,
    /// The entry the current generation answers when it took queued messages (else the run's trigger).
    pub(super) generation_trigger: Option<String>,
    /// The generation follows an overflow compaction: another overflow fails the run (`overflowRecoveryUsed`).
    pub(super) overflow_recovery_used: bool,
    /// The compaction running at this checkpoint (the operation's `summary.*` states).
    pub(super) compaction: Option<RunCompaction>,
    /// An overflowed answer commits with the compaction it starts: `(task, preparation)`.
    pub(super) compaction_with_answer: Option<(Value, Value)>,
    /// `ultron.op.preparation` keys this operation wrote; its terminal transaction deletes them.
    pub(super) preparations: Vec<String>,
    /// The next generation's `assistant.ready` was committed with the compaction before it (its step id is set).
    pub(super) ready_written: bool,
    /// The generation's retry policy (`generationContext.retryPolicy`, `normalizedRetryPolicy` of settings.json's
    /// `retry`).
    pub(super) retry_policy: Value,
    /// The generations' `streamOptions` (`providerRequestOptions`; see [`Run::set_stream_options`]).
    pub(super) stream_options: Value,
    /// The generation's attempt in progress (1-based).
    pub(super) attempt: u64,
    /// The next error answer is retried: it commits with `assistant.retry_wait` until `(notBefore, error)`.
    pub(super) retry_next: Option<(i64, String)>,
    /// The operation waits to retry: the attempt that comes next.
    pub(super) retry_waiting: Option<u64>,
}

/// A compaction inside a run (packages/agent/src/harness/runtime/drive/structural.ts): its task (id, reason and the
/// checkpoint it resumes) and, once requested, its summary attempt.
pub(super) struct RunCompaction {
    pub(super) task: Value,
    pub(super) summary: Option<super::summary::PortSummaryAttempt>,
}

/// The compaction a checkpoint left in progress when its worker died: the task as its state stored it.
pub struct PortOpenCompaction {
    pub task_id: String,
    pub reason: String,
    /// `{continuation, triggerEntryId}`: the checkpoint the compaction resumes.
    pub resume_after: Value,
}

impl PortRun {
    /// Admit a run: the prompt entry, the operation and the lane's current operation, then the first checkpoint.
    pub fn admit(
        storage: &dyn SessionStoragePort,
        config: Value,
        settings: Value,
        prompt: Value,
    ) -> Result<PortRun, String> {
        PortRun::admit_with(storage, config, settings, prompt, &[], json!([]))
    }

    /// [`Run::admit`] that also places `captured` (`(entryId, message)` of the inbox items the admission takes) on
    /// the branch before the prompt, in the admission transaction, deletes their pending entries and leaves `inbox`
    /// (the items it did not take) in the lane's state (`selectAcceptedInbox` then the acceptance commit of lane.ts).
    pub fn admit_with(
        storage: &dyn SessionStoragePort,
        config: Value,
        settings: Value,
        prompt: Value,
        captured: &[(String, Value)],
        inbox: Value,
    ) -> Result<PortRun, String> {
        let started_at = prompt
            .get("timestamp")
            .and_then(Value::as_i64)
            .unwrap_or_else(|| storage.now_ms());
        let operation_id = storage.next_id();
        let prompt_id = storage.next_id();
        let source_tip = storage.branch_tip(MAIN_LANE).ok().flatten().flatten();
        let last_operation_id = storage
            .value(LANE_STATE, MAIN_LANE)
            .ok()
            .flatten()
            .and_then(|s| s.get("lastOperationId").cloned())
            .unwrap_or(Value::Null);
        let run = PortRun {
            operation_id: operation_id.clone(),
            config,
            settings,
            source_tip: source_tip.clone(),
            started_at,
            last_operation_id,
            latest_assistant: None,
            trigger: prompt_id.clone(),
            step_id: String::new(),
            response_entry_id: String::new(),
            usage_id: String::new(),
            calls: Vec::new(),
            assistant_entry_id: String::new(),
            encoder: FrameEncoder::default(),
            held: None,
            control: json!({"status": "running"}),
            inbox,
            generation_trigger: None,
            overflow_recovery_used: false,
            compaction: None,
            compaction_with_answer: None,
            preparations: Vec::new(),
            ready_written: false,
            retry_policy: retry_policy(),
            stream_options: stream_options(),
            attempt: 1,
            retry_next: None,
            retry_waiting: None,
        };
        {
            let mut writes = Vec::new();
            let mut parent = source_tip.clone();
            for (id, message) in captured {
                writes.push(StorageWriteOp::message_entry(id, parent.as_deref(), message.clone()));
                parent = Some(id.clone());
            }
            writes.push(StorageWriteOp::message_entry(&prompt_id, parent.as_deref(), prompt));
            writes.extend(
                captured
                    .iter()
                    .map(|(id, _)| StorageWriteOp::delete_value(PENDING_ENTRY, id)),
            );
            writes.extend([
                StorageWriteOp::set_value(BRANCH_TIP, MAIN_LANE, prompt_id.clone().into()),
                StorageWriteOp::set_value(
                    OP_META,
                    &operation_id,
                    json!({
                        "operationId": operation_id, "lane": MAIN_LANE, "sourceTipId": source_tip, "startedAt": started_at,
                        "intent": {"kind": "run", "promptEntryIds": [prompt_id]},
                    }),
                ),
                StorageWriteOp::set_value(
                    OP_STATE,
                    &operation_id,
                    json!({
                        "at": OpAt::Starting.as_str(), "control": {"status": "running"}, "settings": run.settings, "latestAssistantEntryId": null,
                    }),
                ),
                StorageWriteOp::set_value(LANE_STATE, MAIN_LANE, run.lane_state(true)),
            ]);
            commit_writes(storage, &writes)?;
        }
        let checkpoint = run.checkpoint(json!({"kind": "need_assistant", "overflowRecoveryUsed": false}));
        commit_writes(
            storage,
            &[StorageWriteOp::set_value(OP_STATE, &run.operation_id, checkpoint)],
        )?;
        Ok(run)
    }

    pub fn operation_id(&self) -> &str {
        &self.operation_id
    }

    fn reopen_tool_calls(
        storage: &dyn SessionStoragePort,
        batch: &Value,
        assistant_entry_id: &str,
    ) -> Vec<RunToolCallState> {
        let content = storage
            .entry(assistant_entry_id)
            .ok()
            .flatten()
            .map_or(Value::Null, |entry| entry["message"]["content"].clone());
        batch["calls"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|call| {
                let source_index = call["sourceIndex"].as_u64().unwrap_or(0) as usize;
                let result_entry_id = call["resultEntryId"].as_str().unwrap_or_default().to_string();
                let result = storage
                    .value(PENDING_ENTRY, &result_entry_id)
                    .ok()
                    .flatten()
                    .map(|pending| pending["payload"].clone());
                let status = match (call["status"].as_str(), &result) {
                    (_, Some(_)) => "outcome_ready",
                    (Some("effect_pending"), None) => "effect_pending",
                    _ => "planned",
                };
                RunToolCallState {
                    source_index,
                    call_id: content[source_index]["id"].as_str().unwrap_or_default().to_string(),
                    result_entry_id,
                    status,
                    result,
                }
            })
            .collect()
    }

    /// The open operation `operation_id` as its stored state left it: meta, state and lane state give the source
    /// tip, the control, the step and response ids, and the tool batch (each call's id from the assistant entry,
    /// each reported result from its pending entry).
    pub fn reopen(storage: &dyn SessionStoragePort, operation_id: &str) -> Result<PortRun, String> {
        let meta = storage
            .value(OP_META, operation_id)
            .ok()
            .flatten()
            .ok_or_else(|| format!("Operation {operation_id} is not open"))?;
        let state = storage
            .value(OP_STATE, operation_id)
            .ok()
            .flatten()
            .unwrap_or(Value::Null);
        let lane = storage
            .value(LANE_STATE, MAIN_LANE)
            .ok()
            .flatten()
            .unwrap_or_else(|| json!({"inbox": []}));
        let assistant_entry_id = value_opt_str(&state["batch"]["assistantEntryId"]).unwrap_or_default();
        let calls = Self::reopen_tool_calls(storage, &state["batch"], &assistant_entry_id);
        let trigger = value_opt_str(&state["triggerEntryId"])
            .or_else(|| value_opt_str(&state["generationContext"]["triggerEntryId"]))
            .or_else(|| value_opt_str(&state["task"]["boundary"]["resumeAfter"]["triggerEntryId"]))
            .unwrap_or_else(|| {
                meta["intent"]["promptEntryIds"][0]
                    .as_str()
                    .unwrap_or_default()
                    .to_string()
            });
        let preparations =
            value_opt_str(&state["task"]["taskId"]).map_or_default(|task| vec![format!("{operation_id}:{task}")]);
        Ok(PortRun {
            operation_id: operation_id.to_string(),
            config: non_null_or(&state["generationContext"]["configuration"], || {
                storage
                    .value(LANE_CONFIG, MAIN_LANE)
                    .ok()
                    .flatten()
                    .unwrap_or(Value::Null)
            }),
            settings: state.get("settings").cloned().unwrap_or_else(super::default_settings),
            source_tip: value_opt_str(&meta["sourceTipId"]),
            started_at: meta["startedAt"].as_i64().unwrap_or(0),
            last_operation_id: lane.get("lastOperationId").cloned().unwrap_or(Value::Null),
            latest_assistant: value_opt_str(&state["latestAssistantEntryId"]),
            generation_trigger: value_opt_str(&state["generationContext"]["triggerEntryId"]).filter(|t| *t != trigger),
            trigger,
            step_id: value_opt_str(&state["generationContext"]["stepId"])
                .or_else(|| value_opt_str(&state["batch"]["turnId"]))
                .unwrap_or_default(),
            response_entry_id: value_opt_str(&state["responseEntryId"]).unwrap_or_default(),
            usage_id: value_opt_str(&state["usageId"]).unwrap_or_default(),
            calls,
            assistant_entry_id,
            encoder: FrameEncoder::default(),
            held: None,
            control: state.get("control").cloned().unwrap_or(json!({"status": "running"})),
            inbox: lane.get("inbox").cloned().unwrap_or(json!([])),
            overflow_recovery_used: state["generationContext"]["overflowRecoveryUsed"] == true
                || state["continuation"]["overflowRecoveryUsed"] == true,
            compaction: None,
            compaction_with_answer: None,
            preparations,
            ready_written: false,
            retry_policy: non_null_or(&state["generationContext"]["retryPolicy"], retry_policy),
            stream_options: non_null_or(&state["generationContext"]["streamOptions"], stream_options),
            attempt: state["attempt"]
                .as_u64()
                .or_else(|| state["nextAttempt"].as_u64())
                .unwrap_or(1),
            retry_next: None,
            retry_waiting: (OpAt::of(&state) == Some(OpAt::AssistantRetryWait))
                .then(|| state["nextAttempt"].as_u64())
                .flatten(),
        })
    }

    /// The stream options the generations run with (the settings' `providerRequestOptions`, and `transport`).
    pub fn set_stream_options(&mut self, options: Value) {
        self.stream_options = options;
    }

    /// The generation's retry policy from now on (`{maxAttempts, baseDelayMs, maxAgentDelayMs}`).
    pub fn set_retry_policy(&mut self, policy: Value) {
        self.retry_policy = policy;
    }

    /// The generation's attempt in progress (1-based).
    pub fn attempt(&self) -> u64 {
        self.attempt
    }

    /// The generation step (`generationContext.stepId`).
    pub fn step_id(&self) -> &str {
        &self.step_id
    }

    /// The operation waits to retry its generation: the attempt that comes next.
    pub fn retry_waiting(&self) -> Option<u64> {
        self.retry_waiting
    }

    /// The next error answer is retried (`assistant.retry_wait` until `not_before`, with `error`).
    pub fn schedule_retry(&mut self, not_before: i64, error: String) {
        self.retry_next = Some((not_before, error));
    }

    /// The compaction the stored state is in (`summary.*`), if the worker died during one.
    pub fn open_compaction(storage: &dyn SessionStoragePort, operation_id: &str) -> Option<PortOpenCompaction> {
        let state = storage.value(OP_STATE, operation_id).ok().flatten()?;
        let task = &state["task"];
        if !OpAt::of(&state).is_some_and(OpAt::is_summary) {
            return None;
        }
        Some(PortOpenCompaction {
            task_id: task["taskId"].as_str()?.to_string(),
            reason: task["reason"].as_str()?.to_string(),
            resume_after: task["boundary"]["resumeAfter"].clone(),
        })
    }

    /// Calls of the current batch whose result has not been reported.
    pub fn unreported_calls(&self) -> Vec<String> {
        self.calls
            .iter()
            .filter(|c| c.result.is_none())
            .map(|c| c.call_id.clone())
            .collect()
    }

    /// The prompt entry the operation started from.
    pub fn source_tip(&self) -> Option<&str> {
        self.source_tip.as_deref()
    }

    pub(super) fn lane_state(&self, running: bool) -> Value {
        if running {
            json!({"currentOperationId": self.operation_id, "lastOperationId": self.last_operation_id, "inbox": self.inbox})
        } else {
            let next_run: Vec<Value> = self
                .inbox
                .as_array()
                .into_iter()
                .flatten()
                .filter(|item| item["kind"] == "nextRun")
                .cloned()
                .collect();
            json!({"currentOperationId": null, "lastOperationId": self.operation_id, "inbox": next_run})
        }
    }

    /// The fields every state of the operation starts with.
    pub(super) fn base(&self) -> Map<String, Value> {
        let mut state = Map::new();
        state.insert("control".into(), self.control.clone());
        state.insert("settings".into(), self.settings.clone());
        state.insert(
            "latestAssistantEntryId".into(),
            self.latest_assistant.clone().map_or(Value::Null, Value::from),
        );
        state
    }

    pub(super) fn scope(&self, at: OpAt) -> Map<String, Value> {
        let mut state = self.base();
        state.insert("at".into(), at.into());
        state
    }

    pub(super) fn checkpoint(&self, continuation: Value) -> Value {
        let mut state = self.scope(OpAt::Checkpoint);
        state.insert("continuation".into(), continuation);
        state.insert("triggerEntryId".into(), self.trigger.clone().into());
        Value::Object(state)
    }

    pub(super) fn generation_context(&self) -> Value {
        json!({
            "stepId": self.step_id,
            "triggerEntryId": self.generation_trigger.as_ref().unwrap_or(&self.trigger),
            "configuration": self.config,
            "streamOptions": self.stream_options, "retryPolicy": self.retry_policy,
            "overflowRecoveryUsed": self.overflow_recovery_used,
        })
    }

    /// `assistant.ready` then `assistant.effect_pending` before the model request.
    pub fn begin_assistant(
        &mut self,
        storage: &dyn SessionStoragePort,
        max_tokens: u64,
        context_window: u64,
    ) -> Result<(), String> {
        self.begin_assistant_with(storage, max_tokens, context_window, Vec::new(), None)
    }

    /// The lane's queued messages as the run's lane state lists them (`inbox`).
    pub fn set_inbox(&mut self, inbox: Value) {
        self.inbox = inbox;
    }

    /// [`Run::begin_assistant`] with `before` committed in the `assistant.ready` transaction ahead of it: the
    /// queued (steering or follow-up) messages the generation takes, as the harness delivers its inbox; `trigger`
    /// is the last of them, the entry the generation answers.
    pub fn begin_assistant_with(
        &mut self,
        storage: &dyn SessionStoragePort,
        max_tokens: u64,
        context_window: u64,
        before: Vec<StorageWriteOp>,
        trigger: Option<String>,
    ) -> Result<(), String> {
        if let Some(next) = self.retry_waiting.take() {
            let mut ready = self.scope(OpAt::AssistantReady);
            ready.insert("generationContext".into(), self.generation_context());
            ready.insert("nextAttempt".into(), next.into());
            let mut writes = before;
            writes.push(StorageWriteOp::set_value(
                OP_STATE,
                &self.operation_id,
                Value::Object(ready),
            ));
            commit_writes(storage, &writes)?;
            self.attempt = next;
        } else if std::mem::take(&mut self.ready_written) {
            self.attempt = 1;
            if !before.is_empty() {
                commit_writes(storage, &before)?;
            }
        } else {
            self.attempt = 1;
            self.generation_trigger = trigger;
            self.step_id = storage.next_id();
            self.commit_ready(storage, before)?;
        }
        self.response_entry_id = storage.next_id();
        self.usage_id = storage.next_id();
        self.encoder = FrameEncoder::default();
        self.held = None;
        let pending = {
            let mut map = self.scope(OpAt::AssistantEffectPending);
            map.insert("generationContext".into(), self.generation_context());
            map.insert("attempt".into(), self.attempt.into());
            map.insert("responseEntryId".into(), self.response_entry_id.clone().into());
            map.insert("usageId".into(), self.usage_id.clone().into());
            map.insert("intendedOutputLimit".into(), max_tokens.into());
            map.insert("contextWindow".into(), context_window.into());
            Value::Object(map)
        };
        commit_writes(
            storage,
            &[StorageWriteOp::set_value(OP_STATE, &self.operation_id, pending)],
        )?;
        Ok(())
    }

    pub(super) fn commit_ready(
        &mut self,
        storage: &dyn SessionStoragePort,
        before: Vec<StorageWriteOp>,
    ) -> Result<(), String> {
        let mut ready = self.scope(OpAt::AssistantReady);
        let continuation = storage
            .value(OP_STATE, &self.operation_id)
            .ok()
            .flatten()
            .and_then(|state| state.get("continuation").cloned())
            .unwrap_or_else(|| json!({"kind": "need_assistant", "overflowRecoveryUsed": false}));
        ready.insert("continuation".into(), continuation);
        ready.insert("triggerEntryId".into(), self.trigger.clone().into());
        ready.insert("generationContext".into(), self.generation_context());
        ready.insert("nextAttempt".into(), 1.into());
        let mut writes = before;
        writes.push(StorageWriteOp::set_value(
            OP_STATE,
            &self.operation_id,
            Value::Object(ready),
        ));
        writes.push(StorageWriteOp::set_value(LANE_STATE, MAIN_LANE, self.lane_state(true)));
        commit_writes(storage, &writes)?;
        Ok(())
    }

    fn frames_key(&self) -> String {
        format!("{}:{}", self.operation_id, self.response_entry_id)
    }

    fn merge_held_frame(
        &mut self,
        frame: &mut Option<Value>,
        delta: bool,
        key: &str,
        writes: &mut Vec<StorageWriteOp>,
    ) -> bool {
        let Some((mut held, since)) = self.held.take() else {
            return false;
        };
        let same = |f: &mut Value| delta && f["type"] == held["type"] && f["contentIndex"] == held["contentIndex"];
        if let Some(next) = frame.take_if(same) {
            let joined = format!(
                "{}{}",
                held["delta"].as_str().unwrap_or(""),
                next["delta"].as_str().unwrap_or("")
            );
            held["delta"] = joined.into();
            if since.elapsed() < FRAME_WINDOW {
                self.held = Some((held, since));
                return true;
            }
        }
        writes.push(StorageWriteOp::append_list(PENDING_FRAMES, key, held));
        false
    }

    /// One stream event (`AssistantMessageEvent` JSON) as a progress frame, when it carries progress. Consecutive
    /// deltas of one block join into one frame until [`FRAME_WINDOW`] passes or another frame comes: recovery
    /// concatenates deltas, so the joined frame replays to the same text.
    pub fn stream_event(&mut self, storage: &dyn SessionStoragePort, event: &Value) -> Result<(), String> {
        let Some(frame) = self.encoder.encode(event) else {
            return Ok(());
        };
        let delta = matches!(
            frame["type"].as_str(),
            Some("text_delta" | "thinking_delta" | "toolcall_delta")
        );
        let key = self.frames_key();
        let mut writes = Vec::new();
        let mut frame = Some(frame);
        if self.merge_held_frame(&mut frame, delta, &key, &mut writes) {
            return Ok(());
        }
        match frame {
            Some(frame) if delta => self.held = Some((frame, Instant::now())),
            Some(frame) => writes.push(StorageWriteOp::append_list(PENDING_FRAMES, &key, frame)),
            None => {}
        }
        if !writes.is_empty() {
            commit_writes(storage, &writes)?;
        }
        Ok(())
    }

    /// When the held delta frame is due, if one is held: the run's owner flushes it then ([`Run::flush_held`]), so a
    /// stream that stalls mid-answer still has its text journaled within [`FRAME_WINDOW`].
    pub fn held_until(&self) -> Option<Instant> {
        self.held.as_ref().map(|(_, since)| *since + FRAME_WINDOW)
    }

    pub fn flush_held(&mut self, storage: &dyn SessionStoragePort) -> Result<(), String> {
        match self.held.take() {
            Some((held, _)) => commit_writes(
                storage,
                &[StorageWriteOp::append_list(PENDING_FRAMES, self.frames_key(), held)],
            )
            .map(|_| ()),
            None => Ok(()),
        }
    }

    /// Count the response in the Ultron usage ledger (`crate::ledger`, root `turn:<operation>`).
    pub fn record_turn(&mut self, storage: &dyn SessionStoragePort, message: &Value) -> Result<(), String> {
        let root_id = format!("turn:{}", self.operation_id);
        let mut root = crate::storage_port::ledger::root(storage, &root_id).unwrap_or_else(
            || json!({"rootId": root_id, "startedAt": null, "deadlineAt": null, "reservations": [], "calls": []}),
        );
        let turns = root
            .get("turns")
            .cloned()
            .unwrap_or(json!({"count": 0, "tokens": 0, "lastAt": 0}));
        let usage = &message["usage"];
        let known = |v: &Value| v.as_f64().filter(|f| f.is_finite() && *f >= 0.0);
        let tokens = known(&usage["totalTokens"]);
        let cost = known(&usage["cost"]["total"]);
        let f = |key: &str| turns.get(key).and_then(Value::as_f64).unwrap_or(0.0);
        root["turns"] = json!({
            "count": num(f("count") + 1.0),
            "tokens": num(f("tokens") + tokens.unwrap_or(0.0)),
            "lastAt": storage.now_ms(),
            "cost": num(f("cost") + cost.unwrap_or(0.0)),
            "unpriced": num(f("unpriced") + if cost.is_some() { 0.0 } else { 1.0 }),
        });
        let writes = crate::storage_port::ledger::root_writes(storage, &root_id, root);
        commit_writes(storage, &writes)?;
        Ok(())
    }

    fn next_state_after_assistant(
        &mut self,
        storage: &dyn SessionStoragePort,
        id: &str,
        message: &Value,
        writes: &mut Vec<StorageWriteOp>,
    ) -> Value {
        let calls: Vec<(usize, String)> = message["content"].as_array().map_or_default(|content| {
            content
                .iter()
                .enumerate()
                .filter(|(_, c)| c["type"] == BLOCK_TYPE_TOOL_CALL)
                .map(|(i, c)| (i, c["id"].as_str().unwrap_or("").to_string()))
                .collect()
        });
        if let Some((task, prepared)) = self.compaction_with_answer.take() {
            self.calls.clear();
            writes.push(self.prepare_compaction(&task, prepared));
            self.compaction = Some(RunCompaction { task, summary: None });
            return self.summary_scope().state(OpAt::SummaryDeciding, vec![]);
        }
        if calls.is_empty() || message["stopReason"] != "toolUse" {
            self.trigger = id.to_string();
            self.calls.clear();
            return self.checkpoint(json!({"kind": "may_finish", "includeFinalAssistant": true}));
        }
        self.calls = calls
            .into_iter()
            .map(|(source_index, call_id)| RunToolCallState {
                source_index,
                call_id,
                result_entry_id: storage.next_id(),
                status: "planned",
                result: None,
            })
            .collect();
        self.tools_state()
    }

    fn assistant_retry_state(&self, next: u64, not_before: i64, error_message: String) -> Value {
        let mut wait = self.scope(OpAt::AssistantRetryWait);
        wait.insert("generationContext".into(), self.generation_context());
        wait.insert("nextAttempt".into(), next.into());
        wait.insert("notBefore".into(), not_before.into());
        wait.insert("errorMessage".into(), error_message.into());
        Value::Object(wait)
    }

    /// Commit the settled response with its usage row; the next state is the tool batch when it calls tools,
    /// else a checkpoint that may finish. Returns whether tools follow.
    pub fn commit_assistant(&mut self, storage: &dyn SessionStoragePort, message: Value) -> Result<bool, String> {
        let id = self.response_entry_id.clone();
        self.latest_assistant = Some(id.clone());
        self.assistant_entry_id = id.clone();
        let mut writes = Vec::new();
        let next = self.next_state_after_assistant(storage, &id, &message, &mut writes);
        if self.compaction.is_none() {
            self.overflow_recovery_used = false;
        }
        let error = message["stopReason"] == "error" && writes.is_empty();
        let error_message = message["errorMessage"].clone();
        let retry = error.then(|| self.retry_next.take()).flatten();
        let mut all = {
            let tip = storage.branch_tip(MAIN_LANE).ok().flatten().flatten();
            let usage_row = StorageWriteOp::usage_row(&self.usage_id, message["usage"].clone(), Some(&id), false, None);
            vec![
                StorageWriteOp::message_entry(&id, tip.as_deref(), message),
                usage_row,
                StorageWriteOp::set_value(BRANCH_TIP, MAIN_LANE, id.clone().into()),
                StorageWriteOp::delete_list(PENDING_FRAMES, self.frames_key()),
            ]
        };
        if let Some((not_before, error_message)) = retry {
            let next_attempt = self.attempt + 1;
            let wait = self.assistant_retry_state(next_attempt, not_before, error_message);
            all.push(StorageWriteOp::set_value(OP_STATE, &self.operation_id, wait));
            commit_writes(storage, &all)?;
            self.retry_waiting = Some(next_attempt);
            return Ok(false);
        }
        if error {
            let mut failed = self.scope(OpAt::AssistantFailed);
            failed.insert("responseEntryId".into(), id.into());
            failed.insert("errorMessage".into(), error_message);
            all.push(StorageWriteOp::set_value(
                OP_STATE,
                &self.operation_id,
                Value::Object(failed),
            ));
            commit_writes(storage, &all)?;
            return Ok(false);
        }
        all.append(&mut writes);
        all.push(StorageWriteOp::set_value(OP_STATE, &self.operation_id, next));
        commit_writes(storage, &all)?;
        Ok(!self.calls.is_empty())
    }
}
