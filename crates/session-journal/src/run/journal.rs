//! The harness operation journal of one run on lane `main` in the format-4 session, written as
//! the TypeScript drive commits it, plus [`Run::reopen`] for resuming an open operation.

use super::summary::{Scope, SummaryAttempt};
use super::{FrameEncoder, MAIN_LANE, OpAt, retry_policy, stream_options};
use crate::ns::{
    BRANCH_TIP, LANE_CONFIG, LANE_STATE, OP_META, OP_PREPARATION, OP_RESULT, OP_STATE,
    OP_TOOL_ARGS, PENDING_ENTRY, PENDING_FRAMES, PENDING_TOOL_OUTPUT,
};
use crate::{Session, Write, lock_clock};
use jsrt::json::number as num;
use std::time::{Duration, Instant};
use ultron_json::{JsonMap as Map, JsonValue as Value, json_object};

const FRAME_WINDOW: Duration = Duration::from_millis(100);

static NULL_VALUE: Value = Value::Null;

fn field<'a>(value: &'a Value, key: &str) -> &'a Value {
    value.get(key).unwrap_or(&NULL_VALUE)
}

fn empty_array() -> Value {
    Value::Array(Vec::new())
}

fn empty_object() -> Value {
    Value::Object(Map::new())
}

fn set_field(value: &mut Value, key: &str, item: Value) {
    if let Some(obj) = value.as_object_mut() {
        obj.insert(key.into(), item);
    }
}

#[derive(Clone, Debug)]
struct ToolCallState {
    source_index: usize,
    call_id: String,
    result_entry_id: String,
    status: &'static str,
    result: Option<Value>,
}

/// One open operation's journal writer.
pub struct Run {
    operation_id: String,
    config: Value,
    settings: Value,
    source_tip: Option<String>,
    started_at: i64,
    last_operation_id: Value,
    latest_assistant: Option<String>,
    trigger: String,
    step_id: String,
    response_entry_id: String,
    usage_id: String,
    calls: Vec<ToolCallState>,
    assistant_entry_id: String,
    encoder: FrameEncoder,
    held: Option<(Value, Instant)>,
    control: Value,
    inbox: Value,
    generation_trigger: Option<String>,
    overflow_recovery_used: bool,
    compaction: Option<Compaction>,
    compaction_with_answer: Option<(Value, Value)>,
    preparations: Vec<String>,
    ready_written: bool,
    retry_policy: Value,
    stream_options: Value,
    attempt: u64,
    retry_next: Option<(i64, String)>,
    retry_waiting: Option<u64>,
}

struct Compaction {
    task: Value,
    summary: Option<SummaryAttempt>,
}

/// The compaction a checkpoint left in progress when its worker died.
pub struct OpenCompaction {
    pub task_id: String,
    pub reason: String,
    /// `{continuation, triggerEntryId}`: the checkpoint the compaction resumes.
    pub resume_after: Value,
}

fn now(session: &Session) -> i64 {
    lock_clock(&session.clock()).now()
}

fn mint(session: &Session) -> String {
    lock_clock(&session.clock()).next_id()
}

impl Run {
    /// Admit a run: prompt entry, operation, lane state, then the first checkpoint.
    pub fn admit(
        session: &mut Session,
        config: Value,
        settings: Value,
        prompt: Value,
    ) -> Result<Run, String> {
        Run::admit_with(session, config, settings, prompt, &[], empty_array())
    }

    /// [`Run::admit`] that also places `captured` inbox items on the branch before the prompt.
    pub fn admit_with(
        session: &mut Session,
        config: Value,
        settings: Value,
        prompt: Value,
        captured: &[(String, Value)],
        inbox: Value,
    ) -> Result<Run, String> {
        let started_at = prompt
            .get("timestamp")
            .and_then(Value::as_i64)
            .unwrap_or_else(|| now(session));
        let operation_id = mint(session);
        let prompt_id = mint(session);
        let source_tip = session.branch_tip(MAIN_LANE).flatten();
        let last_operation_id = session
            .value(LANE_STATE, MAIN_LANE)
            .and_then(|s| s.get("lastOperationId").cloned())
            .unwrap_or(Value::Null);
        let run = Run {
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
            control: json_object!("status" => "running"),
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
        let intent = json_object!(
            "kind" => "run",
            "promptEntryIds" => Value::Array(vec![Value::from(prompt_id.as_str())]),
        );
        let meta = json_object!(
            "operationId" => operation_id.as_str(),
            "lane" => MAIN_LANE,
            "sourceTipId" => source_tip.clone().map_or(Value::Null, Value::from),
            "startedAt" => started_at,
            "intent" => intent,
        );

        let starting = json_object!(
            "at" => OpAt::Starting.as_str(),
            "control" => json_object!("status" => "running"),
            "settings" => run.settings.clone(),
            "latestAssistantEntryId" => Value::Null,
        );

        let mut writes = Vec::new();
        let mut parent = source_tip;
        for (id, message) in captured {
            writes.push(Write::message_entry(id, parent.as_deref(), message.clone()));
            parent = Some(id.clone());
        }
        writes.push(Write::message_entry(&prompt_id, parent.as_deref(), prompt));
        writes.extend(captured.iter().map(|(id, _)| Write::delete(PENDING_ENTRY, id)));

        writes.extend([
            Write::set(BRANCH_TIP, MAIN_LANE, prompt_id.into()),
            Write::set(OP_META, &operation_id, meta),
            Write::set(OP_STATE, &operation_id, starting),
            Write::set(LANE_STATE, MAIN_LANE, run.lane_state(true)),
        ]);
        session.commit(&writes)?;

        let cont = json_object!("kind" => "need_assistant", "overflowRecoveryUsed" => false);
        let checkpoint = run.checkpoint(cont);
        session.commit(&[Write::set(OP_STATE, &run.operation_id, checkpoint)])?;
        Ok(run)
    }

    pub fn operation_id(&self) -> &str {
        &self.operation_id
    }

    fn reopen_one_call(session: &Session, content: &Value, call: &Value) -> ToolCallState {
        let source_index = field(call, "sourceIndex").as_u64().unwrap_or(0) as usize;
        let result_entry_id = field(call, "resultEntryId")
            .as_str()
            .unwrap_or_default()
            .to_string();
        let result = session
            .value(PENDING_ENTRY, &result_entry_id)
            .map(|pending| field(pending, "payload").clone());

        let status = match (field(call, "status").as_str(), &result) {
            (_, Some(_)) => "outcome_ready",
            (Some("effect_pending"), None) => "effect_pending",
            _ => "planned",
        };

        let call_id = content
            .get_index(source_index)
            .and_then(|item| item.get("id"))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        ToolCallState {
            source_index,
            call_id,
            result_entry_id,
            status,
            result,
        }
    }

    fn reopen_tool_calls(
        session: &Session,
        batch: &Value,
        assistant_entry_id: &str,
    ) -> Vec<ToolCallState> {
        let content = session
            .state()
            .entry(assistant_entry_id)
            .and_then(|entry| entry.get("message"))
            .and_then(|msg| msg.get("content"))
            .cloned()
            .unwrap_or(Value::Null);
        batch
            .get("calls")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .map(|call| Self::reopen_one_call(session, &content, call))
            .collect()
    }

    fn value_str(value: &Value) -> Option<String> {
        value.as_str().map(str::to_string)
    }

    fn non_null_or(value: &Value, default: fn() -> Value) -> Value {
        match value {
            Value::Null => default(),
            other => other.clone(),
        }
    }

    fn reopen_config(session: &Session, context: &Value) -> Value {
        match field(context, "configuration") {
            Value::Null => session
                .value(LANE_CONFIG, MAIN_LANE)
                .cloned()
                .unwrap_or(Value::Null),
            config => config.clone(),
        }
    }

    /// The open operation `operation_id` as its stored state left it.
    pub fn reopen(session: &Session, operation_id: &str) -> Result<Run, String> {
        let meta = session
            .value(OP_META, operation_id)
            .cloned()
            .ok_or_else(|| format!("Operation {operation_id} is not open"))?;
        let state = session
            .value(OP_STATE, operation_id)
            .cloned()
            .unwrap_or(Value::Null);
        let lane = session
            .value(LANE_STATE, MAIN_LANE)
            .cloned()
            .unwrap_or_else(|| json_object!("inbox" => empty_array()));

        let context = field(&state, "generationContext");
        let prompt = field(field(&meta, "intent"), "promptEntryIds")
            .get_index(0)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let batch = field(&state, "batch");
        let assistant_entry_id =
            Self::value_str(field(batch, "assistantEntryId")).unwrap_or_default();
        let calls = Self::reopen_tool_calls(session, batch, &assistant_entry_id);

        let task = field(&state, "task");
        let resume_after = field(field(task, "boundary"), "resumeAfter");
        let trigger = Self::value_str(field(&state, "triggerEntryId"))
            .or_else(|| Self::value_str(field(context, "triggerEntryId")))
            .or_else(|| Self::value_str(field(resume_after, "triggerEntryId")))
            .unwrap_or(prompt);

        let preparations = Self::value_str(field(task, "taskId"))
            .map_or_else(Vec::new, |task_id| vec![format!("{operation_id}:{task_id}")]);
        let overflow_used = field(context, "overflowRecoveryUsed").as_bool() == Some(true)
            || field(field(&state, "continuation"), "overflowRecoveryUsed").as_bool() == Some(true);

        Ok(Run {
            operation_id: operation_id.to_string(),
            config: Self::reopen_config(session, context),
            settings: state
                .get("settings")
                .cloned()
                .unwrap_or_else(super::default_settings),
            source_tip: Self::value_str(field(&meta, "sourceTipId")),
            started_at: field(&meta, "startedAt").as_i64().unwrap_or(0),
            last_operation_id: lane
                .get("lastOperationId")
                .cloned()
                .unwrap_or(Value::Null),
            latest_assistant: Self::value_str(field(&state, "latestAssistantEntryId")),
            generation_trigger: Self::value_str(field(context, "triggerEntryId"))
                .filter(|t| *t != trigger),
            trigger,
            step_id: Self::value_str(field(context, "stepId"))
                .or_else(|| Self::value_str(field(batch, "turnId")))
                .unwrap_or_default(),
            response_entry_id: Self::value_str(field(&state, "responseEntryId")).unwrap_or_default(),
            usage_id: Self::value_str(field(&state, "usageId")).unwrap_or_default(),
            calls,
            assistant_entry_id,
            encoder: FrameEncoder::default(),
            held: None,
            control: state
                .get("control")
                .cloned()
                .unwrap_or_else(|| json_object!("status" => "running")),
            inbox: lane.get("inbox").cloned().unwrap_or_else(empty_array),
            overflow_recovery_used: overflow_used,
            compaction: None,
            compaction_with_answer: None,
            preparations,
            ready_written: false,
            retry_policy: Self::non_null_or(field(context, "retryPolicy"), retry_policy),
            stream_options: Self::non_null_or(field(context, "streamOptions"), stream_options),
            attempt: field(&state, "attempt")
                .as_u64()
                .or_else(|| field(&state, "nextAttempt").as_u64())
                .unwrap_or(1),
            retry_next: None,
            retry_waiting: (OpAt::of(&state) == Some(OpAt::AssistantRetryWait))
                .then(|| field(&state, "nextAttempt").as_u64())
                .flatten(),
        })
    }

    pub fn set_stream_options(&mut self, options: Value) {
        self.stream_options = options;
    }

    pub fn set_retry_policy(&mut self, policy: Value) {
        self.retry_policy = policy;
    }

    pub fn attempt(&self) -> u64 {
        self.attempt
    }

    pub fn step_id(&self) -> &str {
        &self.step_id
    }

    pub fn retry_waiting(&self) -> Option<u64> {
        self.retry_waiting
    }

    pub fn schedule_retry(&mut self, not_before: i64, error: String) {
        self.retry_next = Some((not_before, error));
    }

    /// The compaction the stored state is in (`summary.*`), if the worker died during one.
    pub fn open_compaction(session: &Session, operation_id: &str) -> Option<OpenCompaction> {
        let state = session.value(OP_STATE, operation_id)?;
        let task = field(state, "task");
        if !OpAt::of(state).is_some_and(OpAt::is_summary) {
            return None;
        }
        Some(OpenCompaction {
            task_id: field(task, "taskId").as_str()?.to_string(),
            reason: field(task, "reason").as_str()?.to_string(),
            resume_after: field(field(task, "boundary"), "resumeAfter").clone(),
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

    fn lane_state(&self, running: bool) -> Value {
        if running {
            json_object!(
                "currentOperationId" => self.operation_id.as_str(),
                "lastOperationId" => self.last_operation_id.clone(),
                "inbox" => self.inbox.clone(),
            )
        } else {
            let next_run: Vec<Value> = self
                .inbox
                .as_array()
                .into_iter()
                .flatten()
                .filter(|item| field(item, "kind").as_str() == Some("nextRun"))
                .cloned()
                .collect();
            json_object!(
                "currentOperationId" => Value::Null,
                "lastOperationId" => self.operation_id.as_str(),
                "inbox" => Value::Array(next_run),
            )
        }
    }

    fn base(&self) -> Map {
        let mut state = Map::new();
        state.insert("control".into(), self.control.clone());
        state.insert("settings".into(), self.settings.clone());
        state.insert(
            "latestAssistantEntryId".into(),
            self.latest_assistant.clone().map_or(Value::Null, Value::from),
        );
        state
    }

    fn scope(&self, at: OpAt) -> Map {
        let mut state = self.base();
        state.insert("at".into(), at.into());
        state
    }

    fn checkpoint(&self, continuation: Value) -> Value {
        let mut state = self.scope(OpAt::Checkpoint);
        state.insert("continuation".into(), continuation);
        state.insert("triggerEntryId".into(), self.trigger.clone().into());
        Value::Object(state)
    }

    fn generation_context(&self) -> Value {
        let trigger = self.generation_trigger.as_ref().unwrap_or(&self.trigger);
        json_object!(
            "stepId" => self.step_id.as_str(),
            "triggerEntryId" => trigger.as_str(),
            "configuration" => self.config.clone(),
            "streamOptions" => self.stream_options.clone(),
            "retryPolicy" => self.retry_policy.clone(),
            "overflowRecoveryUsed" => self.overflow_recovery_used,
        )
    }

    /// `assistant.ready` then `assistant.effect_pending` before the model request.
    pub fn begin_assistant(
        &mut self,
        session: &mut Session,
        max_tokens: u64,
        context_window: u64,
    ) -> Result<(), String> {
        self.begin_assistant_with(session, max_tokens, context_window, Vec::new(), None)
    }

    /// The lane's queued messages as the run's lane state lists them (`inbox`).
    pub fn set_inbox(&mut self, inbox: Value) {
        self.inbox = inbox;
    }

    /// [`Run::begin_assistant`] with `before` committed in the `assistant.ready` transaction.
    pub fn begin_assistant_with(
        &mut self,
        session: &mut Session,
        max_tokens: u64,
        context_window: u64,
        before: Vec<Write>,
        trigger: Option<String>,
    ) -> Result<(), String> {
        if let Some(next) = self.retry_waiting.take() {
            let mut ready = self.scope(OpAt::AssistantReady);
            ready.insert("generationContext".into(), self.generation_context());
            ready.insert("nextAttempt".into(), next.into());
            let mut writes = before;
            writes.push(Write::set(OP_STATE, &self.operation_id, Value::Object(ready)));
            session.commit(&writes)?;
            self.attempt = next;
        } else if std::mem::take(&mut self.ready_written) {
            self.attempt = 1;
            if !before.is_empty() {
                session.commit(&before)?;
            }
        } else {
            self.attempt = 1;
            self.generation_trigger = trigger;
            self.step_id = mint(session);
            self.commit_ready(session, before)?;
        }
        self.response_entry_id = mint(session);
        self.usage_id = mint(session);
        self.encoder = FrameEncoder::default();
        self.held = None;
        let mut pending = self.scope(OpAt::AssistantEffectPending);
        pending.insert("generationContext".into(), self.generation_context());
        pending.insert("attempt".into(), self.attempt.into());
        pending.insert("responseEntryId".into(), self.response_entry_id.clone().into());
        pending.insert("usageId".into(), self.usage_id.clone().into());
        pending.insert("intendedOutputLimit".into(), max_tokens.into());
        pending.insert("contextWindow".into(), context_window.into());
        session.commit(&[Write::set(OP_STATE, &self.operation_id, Value::Object(pending))])?;
        Ok(())
    }

    fn commit_ready(&mut self, session: &mut Session, before: Vec<Write>) -> Result<(), String> {
        let mut ready = self.scope(OpAt::AssistantReady);
        let continuation = session
            .value(OP_STATE, &self.operation_id)
            .and_then(|state| state.get("continuation").cloned())
            .unwrap_or_else(|| {
                json_object!("kind" => "need_assistant", "overflowRecoveryUsed" => false)
            });
        ready.insert("continuation".into(), continuation);
        ready.insert("triggerEntryId".into(), self.trigger.clone().into());
        ready.insert("generationContext".into(), self.generation_context());
        ready.insert("nextAttempt".into(), 1.into());
        let mut writes = before;
        writes.push(Write::set(OP_STATE, &self.operation_id, Value::Object(ready)));
        writes.push(Write::set(LANE_STATE, MAIN_LANE, self.lane_state(true)));
        session.commit(&writes)?;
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
        writes: &mut Vec<Write>,
    ) -> bool {
        let Some((mut held, since)) = self.held.take() else {
            return false;
        };
        let same = |f: &mut Value| {
            delta
                && field(f, "type") == field(&held, "type")
                && field(f, "contentIndex") == field(&held, "contentIndex")
        };
        if let Some(next) = frame.take_if(same) {
            let joined = format!(
                "{}{}",
                field(&held, "delta").as_str().unwrap_or(""),
                field(&next, "delta").as_str().unwrap_or("")
            );
            set_field(&mut held, "delta", joined.into());
            if since.elapsed() < FRAME_WINDOW {
                self.held = Some((held, since));
                return true;
            }
        }
        writes.push(Write::append(PENDING_FRAMES, key, held));
        false
    }

    /// One stream event (`AssistantMessageEvent` JSON) as a progress frame.
    pub fn stream_event(&mut self, session: &mut Session, event: &Value) -> Result<(), String> {
        let Some(frame) = self.encoder.encode(event) else {
            return Ok(());
        };
        let delta = matches!(
            field(&frame, "type").as_str(),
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
            Some(frame) => writes.push(Write::append(PENDING_FRAMES, &key, frame)),
            None => {}
        }
        if !writes.is_empty() {
            session.commit(&writes)?;
        }
        Ok(())
    }

    /// When the held delta frame is due, if one is held.
    pub fn held_until(&self) -> Option<Instant> {
        self.held.as_ref().map(|(_, since)| *since + FRAME_WINDOW)
    }

    pub fn flush_held(&mut self, session: &mut Session) -> Result<(), String> {
        match self.held.take() {
            Some((held, _)) => session
                .commit(&[Write::append(PENDING_FRAMES, &self.frames_key(), held)])
                .map(|_| ()),
            None => Ok(()),
        }
    }

    /// Count the response in the Ultron usage ledger (`crate::ledger`, root `turn:<operation>`).
    pub fn record_turn(&mut self, session: &mut Session, message: &Value) -> Result<(), String> {
        let root_id = format!("turn:{}", self.operation_id);
        let mut root = crate::ledger::root(session, &root_id).unwrap_or_else(|| {
            json_object!(
                "rootId" => root_id.as_str(),
                "startedAt" => Value::Null,
                "deadlineAt" => Value::Null,
                "reservations" => empty_array(),
                "calls" => empty_array(),
            )
        });
        let turns = root
            .get("turns")
            .cloned()
            .unwrap_or_else(|| json_object!("count" => 0, "tokens" => 0, "lastAt" => 0));
        let usage = field(message, "usage");
        let known = |v: &Value| v.as_f64().filter(|f| f.is_finite() && *f >= 0.0);
        let tokens = known(field(usage, "totalTokens"));
        let cost = known(field(field(usage, "cost"), "total"));
        let f = |key: &str| turns.get(key).and_then(Value::as_f64).unwrap_or(0.0);
        set_field(
            &mut root,
            "turns",
            json_object!(
                "count" => num(f("count") + 1.0),
                "tokens" => num(f("tokens") + tokens.unwrap_or(0.0)),
                "lastAt" => now(session),
                "cost" => num(f("cost") + cost.unwrap_or(0.0)),
                "unpriced" => num(f("unpriced") + if cost.is_some() { 0.0 } else { 1.0 }),
            ),
        );
        let writes = crate::ledger::root_writes(session, &root_id, root);
        session.commit(&writes)?;
        Ok(())
    }

    fn next_state_after_assistant(
        &mut self,
        session: &mut Session,
        id: &str,
        message: &Value,
        writes: &mut Vec<Write>,
    ) -> Value {
        let calls: Vec<(usize, String)> = field(message, "content")
            .as_array()
            .map_or_else(Vec::new, |content| {
                content
                    .iter()
                    .enumerate()
                    .filter(|(_, c)| field(c, "type").as_str() == Some("toolCall"))
                    .map(|(i, c)| (i, field(c, "id").as_str().unwrap_or("").to_string()))
                    .collect()
            });
        if let Some((task, prepared)) = self.compaction_with_answer.take() {
            self.calls.clear();
            writes.push(self.prepare_compaction(&task, prepared));
            self.compaction = Some(Compaction { task, summary: None });
            return self.summary_scope().state(OpAt::SummaryDeciding, vec![]);
        }
        if calls.is_empty() || field(message, "stopReason").as_str() != Some("toolUse") {
            self.trigger = id.to_string();
            self.calls.clear();
            let cont = json_object!("kind" => "may_finish", "includeFinalAssistant" => true);
            return self.checkpoint(cont);
        }
        self.calls = calls
            .into_iter()
            .map(|(source_index, call_id)| ToolCallState {
                source_index,
                call_id,
                result_entry_id: mint(session),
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

    /// Commit the settled response with its usage row. Returns whether tools follow.
    pub fn commit_assistant(
        &mut self,
        session: &mut Session,
        message: Value,
    ) -> Result<bool, String> {
        let tip = session.branch_tip(MAIN_LANE).flatten();
        let id = self.response_entry_id.clone();
        let usage_row = Write::usage(&self.usage_id, field(&message, "usage").clone(), Some(&id));
        self.latest_assistant = Some(id.clone());
        self.assistant_entry_id = id.clone();
        let mut writes = Vec::new();
        let next = self.next_state_after_assistant(session, &id, &message, &mut writes);
        if self.compaction.is_none() {
            self.overflow_recovery_used = false;
        }
        let error = field(&message, "stopReason").as_str() == Some("error") && writes.is_empty();
        let error_message = field(&message, "errorMessage").clone();
        let retry = error.then(|| self.retry_next.take()).flatten();
        let mut all = vec![
            Write::message_entry(&id, tip.as_deref(), message),
            usage_row,
            Write::set(BRANCH_TIP, MAIN_LANE, id.clone().into()),
            Write::delete_list(PENDING_FRAMES, &self.frames_key()),
        ];

        if let Some((not_before, error_message)) = retry {
            let next_attempt = self.attempt + 1;
            let wait = self.assistant_retry_state(next_attempt, not_before, error_message);
            all.push(Write::set(OP_STATE, &self.operation_id, wait));
            session.commit(&all)?;
            self.retry_waiting = Some(next_attempt);
            return Ok(false);
        }
        if error {
            let mut failed = self.scope(OpAt::AssistantFailed);
            failed.insert("responseEntryId".into(), id.into());
            failed.insert("errorMessage".into(), error_message);
            all.push(Write::set(OP_STATE, &self.operation_id, Value::Object(failed)));
            session.commit(&all)?;
            return Ok(false);
        }
        all.append(&mut writes);
        all.push(Write::set(OP_STATE, &self.operation_id, next));
        session.commit(&all)?;
        Ok(!self.calls.is_empty())
    }

    /// The checkpoint the operation is at (`resumeAfter` of a compaction).
    pub fn checkpoint_resume(&self, session: &Session) -> Value {
        let state = session.value(OP_STATE, &self.operation_id);
        if let Some(resume_after) = state
            .map(|state| field(field(field(state, "task"), "boundary"), "resumeAfter"))
            .filter(|resume_after| resume_after.is_object())
        {
            return resume_after.clone();
        }
        let continuation = state
            .and_then(|state| state.get("continuation").cloned())
            .unwrap_or_else(|| {
                json_object!("kind" => "need_assistant", "overflowRecoveryUsed" => false)
            });
        json_object!("continuation" => continuation, "triggerEntryId" => self.trigger.as_str())
    }

    pub fn trigger(&self) -> &str {
        &self.trigger
    }

    pub fn overflow_recovery_used(&self) -> bool {
        self.overflow_recovery_used
    }

    fn task(&self, session: &Session, reason: &str, resume_after: Value) -> Value {
        let boundary = json_object!(
            "kind" => "resume_checkpoint",
            "resumeAfter" => resume_after,
        );
        json_object!(
            "taskId" => mint(session),
            "reason" => reason,
            "boundary" => boundary,
        )
    }

    fn prepare_compaction(&mut self, task: &Value, prepared: Value) -> Write {
        let task_id = field(task, "taskId").as_str().unwrap_or_default();
        let key = format!("{}:{task_id}", self.operation_id);
        self.preparations.push(key.clone());
        Write::set(OP_PREPARATION, &key, prepared)
    }

    fn summary_scope(&self) -> Scope {
        Scope {
            operation_id: self.operation_id.clone(),
            base: self.base(),
            task: self.compaction.as_ref().map_or(Value::Null, |c| c.task.clone()),
        }
    }

    /// The overflowed answer the next [`Run::commit_assistant`] commits starts a compaction.
    pub fn compact_with_answer(&mut self, session: &Session, prepared: Value) {
        let trigger = self.generation_trigger.as_ref().unwrap_or(&self.trigger);
        let resume_after = json_object!(
            "continuation" => json_object!(
                "kind" => "need_assistant",
                "overflowRecoveryUsed" => true,
            ),
            "triggerEntryId" => trigger.as_str(),
        );
        let task = self.task(session, "overflow", resume_after);
        self.compaction_with_answer = Some((task, prepared));
    }

    /// A compaction at the current checkpoint: its preparation and `summary.deciding`.
    pub fn begin_compaction(
        &mut self,
        session: &mut Session,
        reason: &str,
        prepared: Value,
        resume_after: Option<Value>,
    ) -> Result<(), String> {
        let resume_after = resume_after.unwrap_or_else(|| self.checkpoint_resume(session));
        let task = self.task(session, reason, resume_after);
        let preparation = self.prepare_compaction(&task, prepared);
        self.compaction = Some(Compaction { task, summary: None });
        let deciding = self.summary_scope().state(OpAt::SummaryDeciding, vec![]);
        session
            .commit(&[
                preparation,
                Write::set(OP_STATE, &self.operation_id, deciding),
                Write::set(LANE_STATE, MAIN_LANE, self.lane_state(true)),
            ])
            .map(drop)
    }

    /// The summary request is prepared; returns the compaction entry's id.
    pub fn compaction_request(
        &mut self,
        session: &mut Session,
        retry_policy: Value,
    ) -> Result<String, String> {
        let result_entry_id = mint(session);
        let mut attempt = SummaryAttempt::new(&result_entry_id, self.config.clone(), retry_policy);
        attempt.start(session, &self.summary_scope())?;
        if let Some(compaction) = self.compaction.as_mut() {
            compaction.summary = Some(attempt);
        }
        Ok(result_entry_id)
    }

    pub fn compaction_task_id(&self) -> Option<String> {
        field(&self.compaction.as_ref()?.task, "taskId")
            .as_str()
            .map(str::to_string)
    }

    fn summary_attempt(&self) -> Option<&SummaryAttempt> {
        self.compaction.as_ref()?.summary.as_ref()
    }

    /// A retryable failed attempt: its response's usage row and `summary.retry_wait`.
    pub fn compaction_retry_wait(
        &mut self,
        session: &mut Session,
        usage: Option<&Value>,
        error: &str,
        not_before: i64,
    ) -> Result<(), String> {
        let Some(attempt) = self.summary_attempt() else {
            return Ok(());
        };
        let writes = attempt.retry_wait(&self.summary_scope(), usage, error, not_before);
        session.commit(&writes).map(drop)
    }

    /// The wait ended: the next attempt.
    pub fn compaction_retry(&mut self, session: &mut Session) -> Result<(), String> {
        let scope = self.summary_scope();
        match self.compaction.as_mut().and_then(|c| c.summary.as_mut()) {
            Some(attempt) => attempt.retry(session, &scope),
            None => Ok(()),
        }
    }

    fn summary_current(&self) -> Value {
        let scope = self.summary_scope();
        match self.summary_attempt() {
            Some(attempt) => attempt.pending(&scope),
            None => scope.state(OpAt::SummaryDeciding, vec![]),
        }
    }

    /// The summary response arrived: its usage row, with the state that lists it.
    pub fn compaction_usage(&mut self, session: &mut Session, usage: &Value) -> Result<(), String> {
        let Some(attempt) = self.summary_attempt() else {
            return Ok(());
        };
        let writes = attempt.record_usage(&self.summary_scope(), usage);
        if writes.is_empty() {
            return Ok(());
        }
        session.commit(&writes).map(drop)
    }

    fn resumed_state(&mut self, session: &Session, current: Value) -> Value {
        let task = self.compaction.as_ref().map_or(Value::Null, |c| c.task.clone());
        let resume_after = field(field(&task, "boundary"), "resumeAfter");
        let continuation = field(resume_after, "continuation");

        if field(continuation, "kind").as_str() == Some("need_assistant") {
            self.overflow_recovery_used =
                field(continuation, "overflowRecoveryUsed").as_bool() == Some(true);
            self.generation_trigger = field(resume_after, "triggerEntryId")
                .as_str()
                .map(str::to_string)
                .filter(|t| *t != self.trigger);
            self.step_id = mint(session);
            self.ready_written = true;

            let mut ready = current.as_object().cloned().unwrap_or_default();
            ready.insert("at".into(), OpAt::AssistantReady.into());
            ready.insert("generationContext".into(), self.generation_context());
            ready.insert("nextAttempt".into(), 1.into());
            return Value::Object(ready);
        }

        let mut state = self.scope(OpAt::Checkpoint);
        state.insert("continuation".into(), continuation.clone());
        state.insert(
            "triggerEntryId".into(),
            field(resume_after, "triggerEntryId").clone(),
        );
        Value::Object(state)
    }

    /// Commit the compaction entry as the new tip and resume the checkpoint.
    pub fn complete_compaction(
        &mut self,
        session: &mut Session,
        result_entry_id: &str,
        entry: Map,
    ) -> Result<(), String> {
        let tip = session.branch_tip(MAIN_LANE).flatten();
        let current = self.summary_current();
        let resumed = self.resumed_state(session, current);
        self.compaction = None;
        session
            .commit(&[
                Write::entry(result_entry_id, tip.as_deref(), entry),
                Write::set(BRANCH_TIP, MAIN_LANE, result_entry_id.into()),
                Write::set(OP_STATE, &self.operation_id, resumed),
                Write::set(LANE_STATE, MAIN_LANE, self.lane_state(true)),
            ])
            .map(drop)
    }

    /// Commit the compaction a hook supplied at `summary.deciding`. Returns the entry's id.
    pub fn complete_compaction_from_hook(
        &mut self,
        session: &mut Session,
        entry: Map,
        usage: Option<Value>,
    ) -> Result<String, String> {
        let result_entry_id = mint(session);
        let mut writes: Vec<Write> = usage
            .map(|usage| Write::usage(&mint(session), usage, None))
            .into_iter()
            .collect();
        let tip = session.branch_tip(MAIN_LANE).flatten();
        let current = self.summary_current();
        let resumed = self.resumed_state(session, current);
        self.compaction = None;
        writes.extend([
            Write::entry(&result_entry_id, tip.as_deref(), entry),
            Write::set(BRANCH_TIP, MAIN_LANE, result_entry_id.clone().into()),
            Write::set(OP_STATE, &self.operation_id, resumed),
            Write::set(LANE_STATE, MAIN_LANE, self.lane_state(true)),
        ]);
        session.commit(&writes)?;
        Ok(result_entry_id)
    }

    /// A `before_compaction` hook declined the threshold compaction.
    pub fn decline_compaction(
        &mut self,
        session: &mut Session,
        placement: Vec<Write>,
    ) -> Result<bool, String> {
        let needs_answer = self.compaction.as_ref().is_some_and(|c| {
            let resume = field(field(&c.task, "boundary"), "resumeAfter");
            field(field(resume, "continuation"), "kind").as_str() == Some("need_assistant")
        });
        if !needs_answer {
            self.compaction = None;
            return Ok(false);
        }
        let current = self.summary_current();
        let resumed = self.resumed_state(session, current);
        self.compaction = None;
        let mut writes = placement;
        writes.extend([
            Write::set(OP_STATE, &self.operation_id, resumed),
            Write::set(LANE_STATE, MAIN_LANE, self.lane_state(true)),
        ]);
        session.commit(&writes)?;
        Ok(true)
    }

    /// The compaction failed: nothing more is written until the run ends (failed).
    pub fn abandon_compaction(&mut self) {
        self.compaction = None;
    }

    fn tool_call_json(c: &ToolCallState) -> Value {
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
    }

    fn tools_state(&self) -> Value {
        let calls: Vec<Value> = self.calls.iter().map(Self::tool_call_json).collect();
        let mut state = self.scope(OpAt::Tools);
        state.insert(
            "batch".into(),
            json_object!(
                "assistantEntryId" => self.assistant_entry_id.as_str(),
                "configuration" => self.config.clone(),
                "turnId" => self.step_id.as_str(),
                "calls" => Value::Array(calls),
            ),
        );
        Value::Object(state)
    }

    fn call_index(&self, call_id: &str) -> Option<usize> {
        self.calls.iter().position(|c| c.call_id == call_id)
    }

    /// A tool call starts: its arguments and `effect_pending` (never replayed).
    pub fn tool_started(
        &mut self,
        session: &mut Session,
        call_id: &str,
        args: Value,
    ) -> Result<(), String> {
        let Some(i) = self.call_index(call_id) else {
            return Ok(());
        };
        self.calls[i].status = "effect_pending";
        let key = format!(
            "{}:{}:{}",
            self.operation_id, self.step_id, self.calls[i].source_index
        );
        session.commit(&[
            Write::set(OP_TOOL_ARGS, &key, args),
            Write::set(OP_STATE, &self.operation_id, self.tools_state()),
        ])?;
        Ok(())
    }

    /// A tool call's result message: pending until every call of the batch has one.
    pub fn tool_finished(
        &mut self,
        session: &mut Session,
        call_id: &str,
        mut result: Value,
    ) -> Result<(), String> {
        let Some(i) = self.call_index(call_id) else {
            return Ok(());
        };
        if field(&result, "isError").as_bool() == Some(true)
            && result.get("details") == Some(&empty_object())
            && let Some(m) = result.as_object_mut()
        {
            m.remove("details");
        }
        self.calls[i].status = "outcome_ready";
        self.calls[i].result = Some(result.clone());
        let result_id = self.calls[i].result_entry_id.clone();
        let pending = json_object!("type" => "message", "payload" => result);
        session.commit(&[
            Write::set(PENDING_ENTRY, &result_id, pending),
            Write::delete(PENDING_TOOL_OUTPUT, &format!("{}:{}", self.operation_id, result_id)),
            Write::set(OP_STATE, &self.operation_id, self.tools_state()),
        ])?;
        if self.calls.iter().any(|c| c.result.is_none()) {
            return Ok(());
        }
        let mut writes = Vec::new();
        let mut tip = session.branch_tip(MAIN_LANE).flatten();
        for call in &self.calls {
            writes.push(Write::message_entry(
                &call.result_entry_id,
                tip.as_deref(),
                call.result.clone().unwrap_or_default(),
            ));
            writes.push(Write::delete(PENDING_ENTRY, &call.result_entry_id));
            tip = Some(call.result_entry_id.clone());
        }
        let last = tip.unwrap_or_default();
        writes.push(Write::set(BRANCH_TIP, MAIN_LANE, last.clone().into()));
        for call in &self.calls {
            let key = format!("{}:{}:{}", self.operation_id, self.step_id, call.source_index);
            writes.push(Write::delete(OP_TOOL_ARGS, &key));
        }
        self.trigger = last;
        self.calls.clear();
        let cont = json_object!("kind" => "need_assistant", "overflowRecoveryUsed" => false);
        writes.push(Write::set(OP_STATE, &self.operation_id, self.checkpoint(cont)));
        session.commit(&writes)?;
        Ok(())
    }

    /// A cancel request (`requestCancel`).
    pub fn request_cancel(
        &mut self,
        session: &mut Session,
        requested_at: i64,
    ) -> Result<(), String> {
        self.control = json_object!("status" => "cancel_requested", "requestedAt" => requested_at);
        let mut state = session
            .value(OP_STATE, &self.operation_id)
            .cloned()
            .unwrap_or_else(|| Value::Object(self.scope(OpAt::Checkpoint)));
        set_field(&mut state, "control", self.control.clone());
        session.commit(&[
            Write::set(OP_STATE, &self.operation_id, state),
            Write::set(LANE_STATE, MAIN_LANE, self.lane_state(true)),
        ])?;
        Ok(())
    }

    /// The terminal transaction of a run that ended because it was cancelled: status `aborted`.
    pub fn finish_aborted(&self, session: &mut Session) -> Result<(), String> {
        self.finish_as(session, "aborted", None, None)
    }

    /// `prepareGeneration`'s `configuration_failure`.
    pub fn fail_configuration(
        mut self,
        session: &mut Session,
        code: &str,
        message: &str,
        details: Value,
    ) -> Result<(), String> {
        self.attempt = 1;
        self.generation_trigger = None;
        self.step_id = mint(session);
        self.commit_ready(session, Vec::new())?;
        self.finish_as(session, "failed", Some((code, message)), Some(details))
    }

    /// The terminal transaction: removes the operation, records its result, and idles the lane.
    pub fn finish(&self, session: &mut Session, error: Option<(&str, &str)>) -> Result<(), String> {
        let status = if error.is_some() { "failed" } else { "completed" };
        self.finish_as(session, status, error, None)
    }

    fn finish_as(
        &self,
        session: &mut Session,
        status: &str,
        error: Option<(&str, &str)>,
        details: Option<Value>,
    ) -> Result<(), String> {
        let ended_at = now(session);
        let mut result = Map::new();
        result.insert("operationId".into(), self.operation_id.clone().into());
        result.insert("kind".into(), "run".into());
        result.insert("status".into(), status.into());
        if let Some((code, message)) = error {
            let mut err = json_object!("code" => code, "message" => message);
            if let Some(details) = details {
                set_field(&mut err, "details", details);
            }
            result.insert("error".into(), err);
        }
        result.insert(
            "fromTipId".into(),
            self.source_tip.clone().map_or(Value::Null, Value::from),
        );
        let tip = session.branch_tip(MAIN_LANE).flatten();
        result.insert("tipId".into(), tip.map_or(Value::Null, Value::from));
        result.insert("startedAt".into(), self.started_at.into());
        result.insert("endedAt".into(), ended_at.into());

        let mut writes = vec![
            Write::delete(OP_META, &self.operation_id),
            Write::delete(OP_STATE, &self.operation_id),
        ];
        writes.extend(
            self.preparations
                .iter()
                .map(|key| Write::delete(OP_PREPARATION, key)),
        );
        writes.extend([
            Write::set(OP_RESULT, &self.operation_id, Value::Object(result)),
            Write::set(LANE_STATE, MAIN_LANE, self.lane_state(false)),
        ]);
        session.commit(&writes)?;
        Ok(())
    }
}
