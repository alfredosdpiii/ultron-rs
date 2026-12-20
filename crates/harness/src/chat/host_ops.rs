//! Host operations the REPL reaches through `rlm.host_request` for durable delegation: `rlm.spawn`, `rlm.collect`,
//! `rlm.results`, `rlm.list_subagents`, `rlm.cancel` / `rlm.delete_subagent`, and `rlm.ask` for persistent children.
//! Each request is served for one cell ([`CellCall`]): children it spawns are owned by that cell's task.
//!
//! Waits run in the host (on the request's thread, bounded by the cell's signal), never as a busy cell loop.

use std::sync::Arc;
use std::time::{Duration, Instant};

use durable::{SubmissionStatus, TaskId, TaskQuery, TaskRecord, TaskStatus};
use kernel::{HostHandler, Signal};
use ultron_json::{JsonMap as Map, JsonValue as Value};

use super::children::{
    CHILD_KIND, ChildCheckpoint, ChildInput, child_done, child_report, spawn_child,
};
use super::{CellCall, ChatHarness, ModelRef, SubmissionDraft, WhenBusy};
use crate::scheduler::{Cancel, Ctx, HarnessError};

/// How often a wait rechecks children that are not terminal tasks (persistent children going idle).
const POLL: Duration = Duration::from_millis(20);

/// How long `rlm.ask` waits for an answer when the call gives no `timeout_ms`: a kept child that stops making
/// progress must not hold the caller's cell forever (a DeepSWE run sat 67 minutes in one ask).
pub(crate) const ASK_TIMEOUT: Duration = Duration::from_mins(20);

type OpResult = Result<Value, String>;

fn error(error: HarnessError) -> String {
    error.message()
}

/// The durable delegation operations over one ChatHarness.
#[derive(Clone)]
pub struct HostOps {
    chat: ChatHarness,
}

/// A child ID as the REPL sees it (`SpawnHandle.rlm_child_id`).
pub fn child_id(task: TaskId) -> String {
    task.0.to_string()
}

fn parse_child(selector: &Value) -> Result<TaskId, String> {
    let text = match selector {
        Value::String(text) => text.clone(),
        Value::Number(number) => number.to_string(),
        other => return Err(format!("Unknown subagent selector {other}")),
    };
    text.parse::<u64>()
        .map(TaskId)
        .map_err(|_| format!("Unknown subagent {text}"))
}

fn parse_model(value: Option<&Value>) -> Result<Option<ModelRef>, String> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => match text.split_once('/') {
            Some((provider, model)) if model_scope::is_model_ref(text) => {
                Ok(Some(ModelRef::new(provider, model)))
            }
            _ => Err(format!(
                "rlm.spawn model must be provider/model, got {text}"
            )),
        },
        Some(other) => Err(format!("rlm.spawn model must be a string, got {other}")),
    }
}

/// The swarm, board and notes requests: served for a conversation whichever children exist.
pub const SWARM_KINDS: [&str; 12] = [
    "swarm.register",
    "swarm.agents",
    "swarm.route",
    "swarm.send",
    "swarm.inbox",
    "board.add",
    "board.claim",
    "board.update",
    "board.list",
    "notes.read",
    "notes.append",
    "notes.write",
];

/// A request [`HostOps`] serves: one about persistent children, or one of [`SWARM_KINDS`].
#[derive(Clone, Copy)]
enum Op {
    Spawn,
    Collect,
    Results,
    List,
    Cancel,
    Ask,
    Swarm,
}

impl Op {
    fn of(kind: &str) -> Option<Op> {
        Some(match kind {
            "rlm.spawn" => Op::Spawn,
            "rlm.collect" => Op::Collect,
            "rlm.results" => Op::Results,
            "rlm.list_subagents" => Op::List,
            "rlm.cancel" | "rlm.delete_subagent" => Op::Cancel,
            "rlm.ask" => Op::Ask,
            kind if SWARM_KINDS.contains(&kind) => Op::Swarm,
            _ => return None,
        })
    }
}

impl HostOps {
    pub fn new(chat: ChatHarness) -> HostOps {
        HostOps { chat }
    }

    /// Serve `kind` for the cell `call`; `None` when the request is not a delegation operation.
    pub fn handle(
        &self,
        kind: &str,
        payload: &Map,
        call: &CellCall,
        signal: &Cancel,
    ) -> Option<OpResult> {
        Some(match Op::of(kind)? {
            Op::Spawn => self.spawn(payload, call),
            Op::Collect => self.collect(payload, call, signal),
            Op::Results => self.results(payload, call),
            Op::List => self.list(call),
            Op::Cancel => self.cancel(payload, signal),
            Op::Ask => self.ask(payload, signal),
            Op::Swarm => self.swarm(kind, payload, call),
        })
    }

    /// A [`HostHandler`] for one cell: delegation operations here, everything else to `fallback`.
    pub fn handler(
        &self,
        call: CellCall,
        fallback: Option<Arc<dyn HostHandler>>,
    ) -> Arc<dyn HostHandler> {
        Arc::new(CellOps {
            ops: self.clone(),
            call,
            fallback,
        })
    }

    fn spawn(&self, payload: &Map, call: &CellCall) -> OpResult {
        let prompt = payload
            .get("prompt")
            .and_then(Value::as_str)
            .filter(|prompt| !prompt.trim().is_empty())
            .ok_or("rlm.spawn prompt must be a non-empty string")?;
        let empty = Map::new();
        let options = payload
            .get("kwargs")
            .and_then(Value::as_object)
            .unwrap_or(&empty);
        let name = options
            .get("name")
            .and_then(Value::as_str)
            .filter(|name| !name.trim().is_empty())
            .ok_or("rlm.spawn name must be a non-empty string")?;
        for (key, unset) in [
            ("worktree", &[Value::Null, Value::Bool(false)][..]),
            ("worktree_setup", &[Value::Null][..]),
            ("depth", &[Value::Null, json!(0)][..]),
            ("fork", &[Value::Null, Value::Bool(false)][..]),
            ("cwd", &[Value::Null][..]),
        ] {
            if let Some(value) = options.get(key)
                && !unset.contains(value)
            {
                return Err(unsupported_keep_option(key));
            }
        }
        let input = ChildInput {
            name: name.to_owned(),
            prompt: prompt.to_owned(),
            model: parse_model(options.get("model"))?,
            timeout_ms: options
                .get("timeout_ms")
                .and_then(Value::as_f64)
                .map(|ms| ms.ceil() as u64),
            keep: options
                .get("keep")
                .and_then(Value::as_bool)
                .unwrap_or(false)
                || payload
                    .get("keep")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
            thinking: options
                .get("thinking")
                .and_then(Value::as_str)
                .map(str::to_owned),
            ..ChildInput::default()
        };
        let conversation = call.conversation_id;
        let cell = call.task_id;
        let task = self
            .chat
            .commit(|tx| spawn_child(tx, conversation, Some(cell), &input))
            .map_err(error)?;
        let _ = self.chat.resume();
        Ok(json!({
            "rlm_child_id": child_id(task),
            "name": input.name,
            "session_dir": "",
            "model": input.model.map_or_else(String::new, |model| format!("{}/{}", model.provider, model.model_id)),
            "timeout_ms": input.timeout_ms.unwrap_or(0),
            "parent_branch_anchor": "",
            "worktree": Value::Null,
        }))
    }

    /// The children of the calling conversation, oldest first.
    fn children_of(&self, call: &CellCall) -> Result<Vec<TaskRecord>, String> {
        let conversation = call.conversation_id;
        self.chat
            .commit(|tx| scan_child_tasks(tx, conversation))
            .map_err(error)
    }

    /// The selected children (all of the calling conversation's when none are named).
    fn selected(&self, payload: &Map, call: &CellCall) -> Result<Vec<TaskId>, String> {
        let selectors = payload
            .get("selectors")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        if selectors.is_empty() {
            return Ok(self
                .children_of(call)?
                .iter()
                .map(|record| record.id)
                .collect());
        }
        selectors.iter().map(parse_child).collect()
    }

    fn record(&self, id: TaskId) -> Result<TaskRecord, String> {
        match self.chat.get_task(id).map_err(error)? {
            Some(record) if record.kind == CHILD_KIND => Ok(record),
            _ => Err(format!("Unknown subagent {}", child_id(id))),
        }
    }

    fn wait_task_with_timeout(
        &self,
        id: TaskId,
        timeout: Option<Instant>,
        signal: &Cancel,
    ) -> bool {
        let (done, expired) = (Cancel::new(), Cancel::new());
        let limit = timeout.map(|deadline| deadline.saturating_duration_since(Instant::now()));
        let timer = limit.map(|limit| {
            let (done, expired) = (done.clone(), expired.clone());
            std::thread::spawn(move || {
                if done.wait_timeout(limit).is_none() {
                    expired.cancel(HarnessError::msg("timeout"));
                }
            })
        });
        let linked = Cancel::any(&[signal, &expired]);
        let waited = self
            .chat
            .wait_for_task(id, &Ctx::with_signal(linked.signal()));
        done.abort();
        if let Some(timer) = timer {
            let _ = timer.join();
        }
        waited.is_ok()
    }

    fn collect_one(
        &self,
        id: TaskId,
        timeout: Option<Instant>,
        signal: &Cancel,
    ) -> Result<Option<Value>, String> {
        loop {
            let record = self.record(id)?;
            if child_done(&record) {
                return Ok(child_report(&record));
            }
            if record.state.status() != TaskStatus::Terminal
                && !is_keep(&record)
                && self.wait_task_with_timeout(id, timeout, signal)
            {
                continue;
            }
            if let Some(reason) = signal.reason() {
                return Err(reason.message());
            }
            if timeout.is_some_and(|deadline| Instant::now() >= deadline) {
                return Err(format!("Timed out waiting for subagent {}", child_id(id)));
            }
            signal.wait_timeout(POLL);
        }
    }

    /// Wait for every selected child to have an answer, then return the results.
    fn collect(&self, payload: &Map, call: &CellCall, signal: &Cancel) -> OpResult {
        let ids = self.selected(payload, call)?;
        let timeout = payload
            .get("timeout_ms")
            .and_then(Value::as_f64)
            .filter(|ms| *ms > 0.0)
            .map(|ms| Instant::now() + Duration::from_millis(ms as u64));
        let mut results = Vec::new();
        for id in ids {
            results.extend(self.collect_one(id, timeout, signal)?);
        }
        Ok(json!({ "results": results }))
    }

    /// Never waits: the results of children with an answer and the IDs of those still running.
    fn results(&self, payload: &Map, call: &CellCall) -> OpResult {
        let mut results = Vec::new();
        let mut running = Vec::new();
        for id in self.selected(payload, call)? {
            let record = self.record(id)?;
            match child_report(&record) {
                Some(report) => results.push(report),
                None => running.push(json!(child_id(id))),
            }
        }
        Ok(json!({ "results": results, "running": running }))
    }

    fn list(&self, call: &CellCall) -> OpResult {
        let children: Vec<Value> = self
            .children_of(call)?
            .iter()
            .map(summarize_child)
            .collect();
        Ok(json!({ "subagents": children }))
    }

    fn cancel(&self, payload: &Map, signal: &Cancel) -> OpResult {
        let selector = payload
            .get("selector")
            .or_else(|| payload.get("id"))
            .ok_or("rlm.cancel needs a subagent id")?;
        let id = parse_child(selector)?;
        self.record(id)?;
        let result = self
            .chat
            .abort_task(id, &Ctx::with_signal(signal))
            .map_err(error)?;
        Ok(json!({ "cancelled": result == crate::scheduler::AbortResult::Marked }))
    }

    fn wait_for_child_conversation(
        &self,
        id: TaskId,
        signal: &Cancel,
    ) -> Result<durable::ConversationId, String> {
        loop {
            let record = self.record(id)?;
            if record.state.status() == TaskStatus::Terminal {
                return Err(format!("Subagent {} has ended", child_id(id)));
            }
            if let Some(conversation) = child_conversation(&record) {
                return Ok(conversation);
            }
            if let Some(reason) = signal.reason() {
                return Err(reason.message());
            }
            signal.wait_timeout(POLL);
        }
    }

    fn wait_ask_submission(
        submission: &super::Submission,
        limit: Duration,
        signal: &Cancel,
    ) -> Result<Option<durable::SubmissionRecord>, String> {
        let (done, expired) = (Cancel::new(), Cancel::new());
        let timer = {
            let (done, expired) = (done.clone(), expired.clone());
            std::thread::spawn(move || {
                if done.wait_timeout(limit).is_none() {
                    expired.cancel(HarnessError::msg("timeout"));
                }
            })
        };
        let linked = Cancel::any(&[signal, &expired]);
        let waited = submission.wait(&Ctx::with_signal(linked.signal()));
        done.abort();
        let _ = timer.join();
        if waited.is_err() && signal.reason().is_none() && expired.reason().is_some() {
            return Ok(None);
        }
        waited.map(Some).map_err(error)
    }

    fn read_answer_text(&self, answer: durable::EntryId) -> Result<String, String> {
        let message = self
            .chat
            .commit(|tx| {
                let entry = tx.entry(answer)?;
                Ok(entry
                    .and_then(|entry| entry.model)
                    .and_then(|model| model.into_iter().next()))
            })
            .map_err(error)?;
        Ok(message.as_ref().map_or_else(String::new, extract_message_text))
    }

    fn format_ask_result(&self, id: TaskId, settled: durable::SubmissionRecord) -> OpResult {
        match (settled.status, settled.answer) {
            (SubmissionStatus::Done, Some(answer)) => {
                let text = self.read_answer_text(answer)?;
                Ok(json!({ "id": child_id(id), "status": "succeeded", "value": text }))
            }
            _ => Ok(json!({
                "id": child_id(id),
                "status": "failed",
                "error": settled.detail.or(settled.reason.map(Value::String)).unwrap_or(Value::Null),
            })),
        }
    }

    fn parse_ask_payload(payload: &Map) -> Result<(TaskId, SubmissionDraft, Duration), String> {
        let id = parse_child(payload.get("child").ok_or("rlm.ask needs a child")?)?;
        let question = payload
            .get("question")
            .and_then(Value::as_str)
            .filter(|question| !question.trim().is_empty())
            .ok_or("rlm.ask question must be a non-empty string")?;
        let mut draft = SubmissionDraft::input(question).when_busy(WhenBusy::FollowUp);
        if let Some(request) = payload.get("request_id").and_then(Value::as_str) {
            draft = draft.request_id(request);
        }
        let limit = payload
            .get("timeout_ms")
            .and_then(Value::as_f64)
            .filter(|ms| *ms > 0.0)
            .map_or(ASK_TIMEOUT, |ms| Duration::from_millis(ms as u64));
        Ok((id, draft, limit))
    }

    /// Ask a persistent child a follow-up question: an input submission to its conversation, answered there; the
    /// caller's context grows only by the question and the answer. The wait is bounded by `timeout_ms` (default
    /// [`ASK_TIMEOUT`]); when it runs out the answer is `status: "timeout"` and the question stays queued in the
    /// child, which keeps working on it.
    fn ask(&self, payload: &Map, signal: &Cancel) -> OpResult {
        let (id, draft, limit) = Self::parse_ask_payload(payload)?;
        if !is_keep(&self.record(id)?) {
            return Err(format!(
                "Subagent {} is not persistent; spawn it with keep=True to ask it follow-ups",
                child_id(id)
            ));
        }
        let conversation = self.wait_for_child_conversation(id, signal)?;
        let handle = self
            .chat
            .conversation(conversation)
            .map_err(error)?
            .ok_or_else(|| format!("Subagent {} has no conversation", child_id(id)))?;
        let submission = handle.submit(draft).map_err(error)?;
        let Some(settled) = Self::wait_ask_submission(&submission, limit, signal)? else {
            return Ok(ask_timeout_response(id, limit));
        };
        self.format_ask_result(id, settled)
    }
}

impl HostOps {
    /// The calling agent's name: what it registered, else `root` for the root conversation.
    fn agent_name(&self, call: &CellCall) -> Result<String, String> {
        let conversation = call.conversation_id;
        let named = self
            .chat
            .commit(|tx| super::swarm::name_of(tx, conversation))
            .map_err(error)?;
        Ok(named.unwrap_or_else(|| {
            if conversation == durable::ROOT_CONVERSATION_ID {
                "root".into()
            } else {
                format!("conversation-{}", conversation.0)
            }
        }))
    }

    fn swarm(&self, kind: &str, payload: &Map, call: &CellCall) -> OpResult {
        let caller = super::swarm::Caller {
            name: self.agent_name(call)?,
            conversation: Some(call.conversation_id),
            root_inbox: None,
        };
        super::swarm::serve(&self.chat, kind, payload, &caller)
    }
}

fn scan_child_tasks(
    tx: &mut durable::Tx<'_>,
    conversation: durable::ConversationId,
) -> crate::scheduler::Result<Vec<TaskRecord>> {
    let query = TaskQuery {
        conversation_id: Some(conversation),
        kind: Some(CHILD_KIND.into()),
        ..TaskQuery::default()
    };
    let mut records = Vec::new();
    let mut cursor = None;
    loop {
        let page = tx.committed(|storage| storage.scan_tasks(&query, 256, cursor.as_ref()))?;
        records.extend(page.items);
        let Some(next) = page.next else {
            break;
        };
        cursor = Some(next);
    }
    records.sort_by_key(|record| record.id);
    Ok(records)
}

fn summarize_child(record: &TaskRecord) -> Value {
    let status = match record.state.status() {
        TaskStatus::Terminal => "ended",
        _ if is_keep(record) => "kept",
        _ => "running",
    };
    let name = record.input.get("name").cloned().unwrap_or(Value::Null);
    json!({
        "id": child_id(record.id),
        "name": name,
        "keep": is_keep(record),
        "status": status,
    })
}

fn extract_message_text(message: &Value) -> String {
    let blocks = message
        .get("content")
        .and_then(Value::as_array)
        .into_iter()
        .flatten();
    blocks
        .filter_map(|block| block.get("text").and_then(Value::as_str))
        .collect::<Vec<_>>()
        .join("\n")
}

fn unsupported_keep_option(key: &str) -> String {
    format!(
        concat!(
            "rlm.spawn(keep=True) does not support {key}=: ",
            "a persistent child works in the session's directory without a worktree, ",
            "nested subagents or a forked conversation; ",
            "drop {key}= or spawn without keep=True"
        ),
        key = key,
    )
}

fn ask_timeout_response(id: TaskId, limit: Duration) -> Value {
    let id_str = child_id(id);
    let secs = limit.as_secs_f64().round();
    let error = format!(
        concat!(
            "No answer from subagent {id_str} within {secs} s; ",
            "it is still working on the question. ",
            "Carry on and rlm.ask it again later (a new question queues behind this one), ",
            "or stop it with `await rlm.delete_subagent(\"{id_str}\")`."
        ),
        id_str = id_str,
        secs = secs,
    );
    json!({
        "id": id_str,
        "status": "timeout",
        "error": error,
    })
}

fn is_keep(record: &TaskRecord) -> bool {
    record.input.get("keep").and_then(Value::as_bool) == Some(true)
}

fn child_conversation(record: &TaskRecord) -> Option<durable::ConversationId> {
    let checkpoint = match &record.state {
        durable::TaskState::Pending { checkpoint }
        | durable::TaskState::Running { checkpoint }
        | durable::TaskState::Waiting { checkpoint, .. } => checkpoint.clone(),
        _ => return None,
    };
    match <ChildCheckpoint as ultron_json::JsonDecode>::from_json(&checkpoint).ok()? {
        ChildCheckpoint::Wait { conversation, .. } | ChildCheckpoint::Idle { conversation, .. } => {
            Some(conversation)
        }
        ChildCheckpoint::Start => None,
    }
}

struct CellOps {
    ops: HostOps,
    call: CellCall,
    fallback: Option<Arc<dyn HostHandler>>,
}

fn spawn_signal_watcher(cancel: Cancel, signal: Signal) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        while !signal.wait(Duration::from_millis(50)) {
            if cancel.is_cancelled() {
                return;
            }
        }
        let reason = signal.reason().unwrap_or_else(|| "cell ended".into());
        cancel.cancel(HarnessError::msg(reason));
    })
}

impl HostHandler for CellOps {
    fn handle(&self, kind: &str, payload: Map, signal: &Signal) -> Result<Value, String> {
        if Op::of(kind).is_none() {
            return match &self.fallback {
                Some(fallback) => fallback.handle(kind, payload, signal),
                None => Err(format!("Unknown host request {kind}")),
            };
        }
        let cancel = Cancel::new();
        let watcher = spawn_signal_watcher(cancel.clone(), signal.clone());
        let result = match self.ops.handle(kind, &payload, &self.call, &cancel) {
            Some(result) => result,
            None => match &self.fallback {
                Some(fallback) => fallback.handle(kind, payload, signal),
                None => Err(format!("Unknown host request {kind}")),
            },
        };
        cancel.abort();
        drop(watcher);
        result
    }
}
