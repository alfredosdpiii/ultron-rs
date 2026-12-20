//! Delegated children as durable tasks: the one journal behind `rlm.spawn` / `rlm.collect` / `rlm.results` /
//! `rlm.cancel` (and, with `keep`, `rlm.ask`).
//!
//! A child is a task of kind `ultron.child`. An ordinary child is owned by the cell task that spawned it, so the
//! spawning cell holds `completing` (and its run waits) until the child is terminal, and aborting the cell or its run
//! aborts the child (structured concurrency, spec §5.5). A persistent child (`keep=True`) is a background task of the
//! parent's conversation: it stays alive across restarts holding its conversation, and follow-up questions go to it
//! through its inbox. Each child owns its own conversation, created in the child's first commit with the brief as its
//! input submission. A per-child timeout is a durable deadline in the checkpoint: after a restart the child waits
//! only for the time that is left, and a child past its deadline ends `failed`, which aborts its conversation's work.

use std::sync::{Arc, LazyLock, OnceLock};

use durable::{
    ConversationId, ConversationOwnership, EntryDraft, EntryId, SubmissionId, SubmissionStatus,
    TaskDefinition, TaskId, TaskOptions, TaskOutcome, TaskOutcomeError, TaskOwnership, TaskRecord,
    TaskState, TaskStatus, Tx,
};
use ultron_json::{
    JsonDecode, JsonDecodeError, JsonEncode, JsonMap, JsonValue as Value, expect_object,
    optional_field, optional_field_or, require_field,
};

use super::submissions::{Submissions, place_initial_input};
use super::util::{from_value, to_value};
use super::{AgentChange, ModelRef, Services, configure, create_documents};
use crate::scheduler::{Cancel, Ctx, HarnessError, NextState, Result, Task, TaskRuntime};

pub const CHILD_KIND: &str = "ultron.child";

/// What spawns a child.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ChildInput {
    pub name: String,
    pub prompt: String,
    pub model: Option<ModelRef>,
    pub timeout_ms: Option<u64>,
    /// A persistent child: it stays alive after its first answer and takes follow-up questions.
    pub keep: bool,
    /// The child's thinking level (`rlm.spawn(thinking=...)`), set on its conversation's agent when it starts.
    pub thinking: Option<String>,
    /// Where the child's lane works when not in the session's directory (a worktree child), and the extra
    /// environment of its processes: kept with the task so a restarted worker resumes it there.
    pub cwd: Option<String>,
    pub env: Vec<(String, String)>,
    /// The run of a typed agent (`agents.*`) rather than an `rlm.spawn` subagent.
    pub agent: bool,
    /// The usage root the child's model turns are charged to (the root turn that started it).
    pub usage_root: Option<String>,
    /// `rlm.spawn(fork=True)`: the child's conversation is its parent's, forked at a visible entry.
    pub fork: Option<ChildFork>,
    /// `rlm.spawn(fork=True)` from a conversation that does not keep its history in the runtime (the root's is the
    /// session transcript): the messages the child's conversation starts with, before its brief.
    pub history: Vec<Value>,
}

impl JsonEncode for ChildInput {
    fn to_json(&self) -> Value {
        let mut map = JsonMap::new();
        map.insert("name".into(), self.name.to_json());
        map.insert("prompt".into(), self.prompt.to_json());
        if let Some(model) = &self.model {
            map.insert("model".into(), model.to_json());
        }
        if let Some(timeout_ms) = self.timeout_ms {
            map.insert("timeoutMs".into(), timeout_ms.to_json());
        }
        map.insert("keep".into(), self.keep.to_json());
        if let Some(thinking) = &self.thinking {
            map.insert("thinking".into(), thinking.to_json());
        }
        if let Some(cwd) = &self.cwd {
            map.insert("cwd".into(), cwd.to_json());
        }
        if !self.env.is_empty() {
            let pairs: Vec<Value> = self
                .env
                .iter()
                .map(|(k, v)| Value::Array(vec![Value::from(k.as_str()), Value::from(v.as_str())]))
                .collect();
            map.insert("env".into(), Value::Array(pairs));
        }
        if self.agent {
            map.insert("agent".into(), Value::Bool(true));
        }
        if let Some(usage_root) = &self.usage_root {
            map.insert("usageRoot".into(), usage_root.to_json());
        }
        if let Some(fork) = &self.fork {
            map.insert("fork".into(), fork.to_json());
        }
        if !self.history.is_empty() {
            map.insert("history".into(), Value::Array(self.history.clone()));
        }
        Value::Object(map)
    }
}

fn decode_env_pair(
    index: usize,
    item: &Value,
) -> std::result::Result<(String, String), JsonDecodeError> {
    let pair = item.as_array().ok_or_else(|| {
        JsonDecodeError::new(format!("expected [string, string] at env[{index}]"))
    })?;
    if pair.len() != 2 {
        return Err(JsonDecodeError::new(format!(
            "expected 2-element pair at env[{index}]"
        )));
    }
    Ok((String::from_json(&pair[0])?, String::from_json(&pair[1])?))
}

fn decode_env(
    value: Option<&Value>,
) -> std::result::Result<Vec<(String, String)>, JsonDecodeError> {
    match value {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Array(items)) => items
            .iter()
            .enumerate()
            .map(|(index, item)| decode_env_pair(index, item))
            .collect(),
        Some(other) => Err(JsonDecodeError::new(format!(
            "expected array for env, got {}",
            other.kind_name()
        ))),
    }
}

impl JsonDecode for ChildInput {
    fn from_json(value: &Value) -> std::result::Result<Self, JsonDecodeError> {
        let object = expect_object(value)?;
        let env = decode_env(object.get("env"))?;
        Ok(Self {
            name: require_field(object, "name")?,
            prompt: require_field(object, "prompt")?,
            model: optional_field(object, "model")?,
            timeout_ms: optional_field(object, "timeoutMs")?,
            keep: optional_field_or(object, "keep", false)?,
            thinking: optional_field(object, "thinking")?,
            cwd: optional_field(object, "cwd")?,
            env,
            agent: optional_field_or(object, "agent", false)?,
            usage_root: optional_field(object, "usageRoot")?,
            fork: optional_field(object, "fork")?,
            history: optional_field_or(object, "history", Vec::new())?,
        })
    }
}

/// Where a forked child's conversation starts: a visible entry of its parent's conversation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChildFork {
    pub conversation: ConversationId,
    pub entry: EntryId,
}

mod json_codec {
    use super::ChildFork;
    use ultron_json::impl_json_struct;

    impl_json_struct!(ChildFork {
        required conversation: "conversation",
        required entry: "entry",
    });
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum ChildCheckpoint {
    Start,
    /// Waiting for the answer to `submission` in the child's conversation; `until` is the durable deadline.
    Wait {
        conversation: ConversationId,
        submission: SubmissionId,
        until: Option<u64>,
    },
    /// A persistent child after its first answer: alive, holding its conversation, until cancelled.
    Idle {
        conversation: ConversationId,
        result: Value,
    },
}

impl JsonEncode for ChildCheckpoint {
    fn to_json(&self) -> Value {
        let mut map = JsonMap::new();
        match self {
            Self::Start => {
                map.insert("phase".into(), Value::from("start"));
            }
            Self::Wait {
                conversation,
                submission,
                until,
            } => {
                map.insert("phase".into(), Value::from("wait"));
                map.insert("conversation".into(), conversation.to_json());
                map.insert("submission".into(), submission.to_json());
                if let Some(until) = until {
                    map.insert("until".into(), until.to_json());
                }
            }
            Self::Idle {
                conversation,
                result,
            } => {
                map.insert("phase".into(), Value::from("idle"));
                map.insert("conversation".into(), conversation.to_json());
                map.insert("result".into(), result.clone());
            }
        }
        Value::Object(map)
    }
}

impl JsonDecode for ChildCheckpoint {
    fn from_json(value: &Value) -> std::result::Result<Self, JsonDecodeError> {
        let object = expect_object(value)?;
        let phase: String = require_field(object, "phase")?;
        match phase.as_str() {
            "start" => Ok(Self::Start),
            "wait" => Ok(Self::Wait {
                conversation: require_field(object, "conversation")?,
                submission: require_field(object, "submission")?,
                until: optional_field(object, "until")?,
            }),
            "idle" => Ok(Self::Idle {
                conversation: require_field(object, "conversation")?,
                result: require_field(object, "result")?,
            }),
            other => Err(JsonDecodeError::new(format!(
                "unknown child checkpoint phase '{other}'"
            ))),
        }
    }
}

static DEFINITION: LazyLock<TaskDefinition> =
    LazyLock::new(|| TaskDefinition::new(CHILD_KIND, 1, |_| to_value(&ChildCheckpoint::Start)));

/// Late-bound services a child task needs from its Harness.
#[derive(Default)]
pub(crate) struct ChildServices {
    pub(crate) submissions: OnceLock<Arc<Submissions>>,
}

fn result(status: &str, value: Option<Value>, error: Option<String>) -> Value {
    let mut result = json!({ "status": status, "verification": "unverified" });
    if let Some(map) = result.as_object_mut() {
        if let Some(value) = value {
            map.insert("value".to_owned(), value);
        }
        if let Some(error) = error {
            map.insert("error".to_owned(), json!(error));
        }
    }
    result
}

fn checkpoint_of(task: &TaskRecord) -> Result<ChildCheckpoint> {
    match &task.state {
        TaskState::Pending { checkpoint }
        | TaskState::Running { checkpoint }
        | TaskState::Waiting { checkpoint, .. } => {
            from_value(checkpoint.clone(), "child checkpoint")
        }
        _ => Err(HarnessError::msg("A terminal child has no checkpoint")),
    }
}

pub(crate) fn child_task(services: Arc<Services>) -> Task {
    let (start, wait) = (services.clone(), services);
    Task::define(CHILD_KIND, 1, |input| (DEFINITION.initial)(input))
        .phase("start", move |task, runtime| {
            start_phase(&start, task, runtime)
        })
        .phase("wait", move |task, runtime| {
            wait_phase(&wait, task, runtime)
        })
        .phase("idle", |_, runtime| Err(runtime.signal().wait()))
        .abort(abort_child_task)
        .build()
}

fn abort_child_task(task: &TaskRecord, runtime: &TaskRuntime) -> Result<()> {
    let conversation = match checkpoint_of(task)? {
        ChildCheckpoint::Wait { conversation, .. }
        | ChildCheckpoint::Idle { conversation, .. } => Some(conversation.0),
        ChildCheckpoint::Start => None,
    };
    let reason = if task.abort_reason.is_some() {
        "Interrupted by a restart"
    } else {
        "Cancelled"
    };
    let payload = json!({
        "result": result("cancelled", None, Some(reason.into())),
        "conversation": conversation,
    });
    runtime.commit(&runtime.ctx(), |_, _| {
        Ok(Some(NextState::Terminal {
            outcome: TaskOutcome::Aborted {
                reason: None,
                result: Some(payload.clone()),
            },
        }))
    })
}

fn create_child_conversation(
    tx: &mut Tx<'_>,
    task_id: TaskId,
    fork: Option<ChildFork>,
) -> Result<ConversationId> {
    match fork {
        Some(fork) => {
            let id = tx
                .fork_conversation(
                    fork.conversation,
                    fork.entry,
                    ConversationOwnership::Task(task_id),
                )?
                .id;
            create_documents(tx, id, true)?;
            Ok(id)
        }
        None => {
            let id = tx
                .create_conversation(ConversationOwnership::Task(task_id))?
                .id;
            create_documents(tx, id, false)?;
            Ok(id)
        }
    }
}

fn configure_child_agent(
    tx: &mut Tx<'_>,
    conversation: ConversationId,
    model: Option<&ModelRef>,
    thinking: Option<&str>,
) -> Result<()> {
    if let Some(model) = model {
        configure(tx, conversation, &AgentChange::model(model.clone()))?;
    }
    if let Some(level) = thinking {
        let change = AgentChange {
            model: None,
            thinking_level: Some(Some(level.to_owned())),
        };
        configure(tx, conversation, &change)?;
    }
    Ok(())
}

fn append_child_history(
    tx: &mut Tx<'_>,
    conversation: ConversationId,
    history: &[Value],
) -> Result<()> {
    for message in history {
        let kind = match message.get("role").and_then(Value::as_str) {
            Some("assistant") => super::entries::ASSISTANT,
            Some("toolResult") => super::entries::TOOL_RESULT,
            _ => super::entries::USER,
        };
        tx.append_entry(
            conversation,
            EntryDraft {
                model: Some(vec![message.clone()]),
                ..EntryDraft::new(kind)
            },
        )?;
    }
    Ok(())
}

fn register_child_in_swarm(
    tx: &mut Tx<'_>,
    input: &ChildInput,
    conversation: ConversationId,
    task_id: TaskId,
    now: u64,
) -> Result<()> {
    let mut brief = input.prompt.clone();
    if brief.chars().count() > 200 {
        brief = brief.chars().take(200).collect::<String>() + "…";
    }
    let work = JsonMap::from_iter([("work".to_owned(), json!(brief))]);
    super::swarm::register(
        tx,
        &input.name,
        Some(conversation),
        Some(task_id.0.to_string()),
        &work,
        now,
    )?;
    Ok(())
}

fn start_phase(_services: &Services, task: &TaskRecord, runtime: &TaskRuntime) -> Result<()> {
    let input: ChildInput = from_value(task.input.clone(), "child input")?;
    let model = match input.model.clone() {
        Some(model) => Some(model),
        None => super::generation::read_agent(runtime)?.model,
    };
    let task_id = runtime.task_id();
    let now = runtime.now()?;
    runtime.commit(&runtime.ctx(), |tx, _| {
        let conversation = create_child_conversation(tx, task_id, input.fork)?;
        configure_child_agent(tx, conversation, model.as_ref(), input.thinking.as_deref())?;
        append_child_history(tx, conversation, &input.history)?;
        let submission = place_initial_input(tx, conversation, &json!(input.prompt), now)?;
        register_child_in_swarm(tx, &input, conversation, task_id, now)?;
        Ok(Some(NextState::Running {
            checkpoint: to_value(&ChildCheckpoint::Wait {
                conversation,
                submission,
                until: input.timeout_ms.map(|timeout| now + timeout),
            }),
        }))
    })
}

/// The answer text of a settled submission.
fn answer_text(tx: &mut Tx<'_>, answer: durable::EntryId) -> Result<Value> {
    let Some(entry) = tx.entry(answer)? else {
        return Ok(Value::Null);
    };
    let message = entry
        .model
        .and_then(|model| model.into_iter().next())
        .unwrap_or(Value::Null);
    let text: Vec<String> = message
        .get("content")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|block| block.get("type").and_then(Value::as_str) == Some("text"))
        .filter_map(|block| block.get("text").and_then(Value::as_str).map(str::to_owned))
        .collect();
    Ok(json!(text.join("\n")))
}

fn spawn_deadline_timer(runtime: &TaskRuntime, until: Option<u64>) -> Cancel {
    let deadline = Cancel::new();
    if let Some(until) = until {
        let (timer, sleeper, done) = (deadline.clone(), runtime.clone(), runtime.signal().clone());
        std::thread::spawn(move || {
            if sleeper.sleep(until, &Ctx::with_signal(&done)).is_ok() {
                timer.cancel(HarnessError::msg("deadline"));
            }
        });
    }
    deadline
}

fn latest_run_input(live: &Value) -> Option<SubmissionId> {
    let run = live.get("run")?;
    let inputs = run.get("inputs")?.as_array()?;
    let id = inputs.last()?.as_u64()?;
    Some(SubmissionId(id))
}

fn next_run_input(
    runtime: &TaskRuntime,
    conversation: ConversationId,
    waited: SubmissionId,
) -> Result<Option<SubmissionId>> {
    let live = runtime.snapshot(&super::docs::LIVE, super::util::owner(conversation))?;
    Ok(live
        .as_deref()
        .and_then(latest_run_input)
        .filter(|next| *next != waited))
}

fn wait_for_child_submission(
    runtime: &TaskRuntime,
    submissions: &Submissions,
    conversation: ConversationId,
    submission: SubmissionId,
    ctx: &Ctx,
) -> Result<durable::SubmissionRecord> {
    let mut settled = submissions.wait(submission, ctx);
    let mut waited = submission;
    while let Ok(record) = &settled
        && record.status == SubmissionStatus::Done
    {
        let Some(next) = next_run_input(runtime, conversation, waited)? else {
            break;
        };
        waited = next;
        settled = submissions.wait(next, ctx);
    }
    settled
}

fn commit_child_timeout(
    runtime: &TaskRuntime,
    input: &ChildInput,
    conversation: ConversationId,
) -> Result<()> {
    let timeout = input.timeout_ms.unwrap_or_default();
    let error = format!("Subagent {} timed out after {timeout} ms", input.name);
    runtime.commit(&runtime.ctx(), |_, _| {
        Ok(Some(NextState::Terminal {
            outcome: TaskOutcome::Failed {
                error: TaskOutcomeError {
                    message: error.clone(),
                    detail: Some(json!({ "reason": "timeout" })),
                },
                result: Some(json!({
                    "result": result("cancelled", None, Some(error.clone())),
                    "conversation": conversation.0,
                })),
            },
        }))
    })
}

fn child_result_from_settled(
    tx: &mut Tx<'_>,
    input: &ChildInput,
    settled: &durable::SubmissionRecord,
) -> Result<Value> {
    match (settled.status, settled.answer) {
        (SubmissionStatus::Done, Some(answer)) => {
            Ok(result("succeeded", Some(answer_text(tx, answer)?), None))
        }
        _ => Ok(result(
            "failed",
            None,
            Some(format!(
                "Subagent {} ended without an answer: {}",
                input.name,
                settled
                    .detail
                    .as_ref()
                    .and_then(Value::as_str)
                    .or(settled.reason.as_deref())
                    .unwrap_or("unanswered")
            )),
        )),
    }
}

fn commit_child_settled(
    runtime: &TaskRuntime,
    input: &ChildInput,
    conversation: ConversationId,
    settled: &durable::SubmissionRecord,
) -> Result<()> {
    runtime.commit(&runtime.ctx(), |tx, _| {
        let child_result = child_result_from_settled(tx, input, settled)?;
        if input.keep {
            return Ok(Some(NextState::Running {
                checkpoint: to_value(&ChildCheckpoint::Idle {
                    conversation,
                    result: child_result,
                }),
            }));
        }
        let receipt = json!({ "result": child_result, "conversation": conversation.0 });
        Ok(Some(NextState::Terminal {
            outcome: TaskOutcome::Completed { result: receipt },
        }))
    })
}

fn wait_phase(services: &Services, task: &TaskRecord, runtime: &TaskRuntime) -> Result<()> {
    let ChildCheckpoint::Wait {
        conversation,
        submission,
        until,
    } = checkpoint_of(task)?
    else {
        return Err(HarnessError::msg("wait phase without a submission"));
    };
    let input: ChildInput = from_value(task.input.clone(), "child input")?;
    let submissions = services
        .children
        .submissions
        .get()
        .cloned()
        .ok_or_else(|| HarnessError::msg("Child tasks need an open ChatHarness"))?;
    let deadline = spawn_deadline_timer(runtime, until);
    let linked = Cancel::any(&[runtime.signal(), &deadline]);
    let settled = wait_for_child_submission(
        runtime,
        &submissions,
        conversation,
        submission,
        &Ctx::with_signal(linked.signal()),
    );
    runtime.signal().check()?;
    match settled {
        Ok(settled) => commit_child_settled(runtime, &input, conversation, &settled),
        Err(_) if deadline.is_cancelled() => commit_child_timeout(runtime, &input, conversation),
        Err(error) => Err(error),
    }
}

/// Spawn a child in `tx`: owned by `cell` (an ordinary child) or, with `keep`, a background task of `conversation`.
pub fn spawn_child(
    tx: &mut Tx<'_>,
    conversation: ConversationId,
    cell: Option<TaskId>,
    input: &ChildInput,
) -> Result<TaskId> {
    let options = match (input.keep, cell) {
        (false, Some(cell)) => TaskOptions {
            ownership: TaskOwnership::Task(cell),
            ..TaskOptions::default()
        },
        _ => TaskOptions {
            ownership: TaskOwnership::Conversation,
            conversation_id: Some(conversation),
            background: true,
            ..TaskOptions::default()
        },
    };
    Ok(tx.create_task(&DEFINITION, to_value(input), options)?)
}

/// What `collect` and `results` report for one child: `{ id, result }`, plus its conversation.
pub fn child_report(record: &TaskRecord) -> Option<Value> {
    let id = record.id.0.to_string();
    let receipt = match &record.state {
        TaskState::Terminal { outcome } => match outcome {
            TaskOutcome::Completed { result } => result.clone(),
            TaskOutcome::Failed {
                result: Some(result),
                ..
            }
            | TaskOutcome::Aborted {
                result: Some(result),
                ..
            } => result.clone(),
            TaskOutcome::Failed { error, .. } => {
                json!({ "result": result("failed", None, Some(error.message.clone())) })
            }
            TaskOutcome::Aborted { .. } => json!({ "result": result("cancelled", None, None) }),
            TaskOutcome::Faulted { error } => {
                json!({ "result": result("failed", None, Some(error.message.clone())) })
            }
            TaskOutcome::Orphaned { reason } => {
                json!({ "result": result("interrupted", None, Some(reason.clone())) })
            }
        },
        TaskState::Running { checkpoint } | TaskState::Pending { checkpoint }
            if checkpoint.get("phase").and_then(Value::as_str) == Some("idle") =>
        {
            json!({
                "result": checkpoint.get("result").cloned().unwrap_or(Value::Null),
                "conversation": checkpoint.get("conversation").cloned().unwrap_or(Value::Null),
            })
        }
        _ => return None,
    };
    let mut report =
        json!({ "id": id, "result": receipt.get("result").cloned().unwrap_or(Value::Null) });
    if let Some(conversation) = receipt.get("conversation").filter(|val| !val.is_null())
        && let Some(map) = report.as_object_mut()
    {
        map.insert("conversation".to_owned(), conversation.clone());
    }
    Some(report)
}

/// Whether the child has an answer to report (terminal, or a persistent child idle after its first answer).
pub fn child_done(record: &TaskRecord) -> bool {
    record.state.status() == TaskStatus::Terminal || child_report(record).is_some()
}
