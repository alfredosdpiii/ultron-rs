//! The built-in compaction task `ultron.compaction` (spec §8.7): select an old prefix of the model context, summarize it
//! with Ultron's summarization request (`crates/compaction`), and place a summary entry whose `head` is the first kept
//! entry. Port of upstream `harness/compaction.ts`. A compaction the generation owns blocks it and appends directly;
//! a conversation-owned one places its summary through a write submission.

use std::sync::Arc;

use ai_types::{AssistantContent, AssistantMessage, Message, StopReason};
use durable::{
    ConversationId, EntryDraft, EntryHead, EntryId, TaskId, TaskOptions, TaskOutcome,
    TaskOutcomeError, TaskOwnership, TaskRecord, TaskState, Tx,
};
use ultron_json::{
    JsonDecode, JsonDecodeError, JsonEncode, JsonMap as Map, JsonValue as Value, expect_object,
    require_field,
};

use super::Services;
use super::child_summary::SummaryPlan;
use super::context::{ContextView, order_tool_results, read_context};
use super::entries;
use super::generation::{ensure_provider_session_id, read_agent};
use super::live::{COMPACTION_KIND, live};
use super::models::{CompactionPolicy, ModelRef, StreamRequest};
use super::submissions::{SubmissionDraft, admit_submission};
use super::usage::{Bucket, record_usage};
use super::util::{d, from_value, strict, to_value};
use crate::scheduler::{HarnessError, NextState, Result, Task, TaskRuntime, completed};

/// Which threshold compaction preparation starts before its request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Threshold {
    Blocking,
    Background,
}

/// The pinned summarization request.
#[derive(Clone, Debug, PartialEq)]
pub struct SummaryRequest {
    pub attempt: u64,
    pub model: ModelRef,
    pub thinking_level: String,
    pub stream_options: Map,
    /// Newest entry of the context the range was selected from.
    pub tail: EntryId,
    /// First entry kept verbatim; the summary's `head`.
    pub first_kept: EntryId,
}

mod json_codec {
    use super::SummaryRequest;
    use ultron_json::impl_json_struct;

    impl_json_struct!(SummaryRequest {
        required attempt: "attempt",
        required model: "model",
        required thinking_level: "thinkingLevel",
        required stream_options: "streamOptions",
        required tail: "tail",
        required first_kept: "firstKept",
    });
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum CompactionCheckpoint {
    Select,
    Summarize { request: SummaryRequest },
    Retry { until: u64, request: SummaryRequest },
}

fn write_summary_request(map: &mut Map, request: &SummaryRequest) {
    map.insert("attempt".into(), request.attempt.to_json());
    map.insert("model".into(), request.model.to_json());
    map.insert("thinkingLevel".into(), request.thinking_level.to_json());
    map.insert(
        "streamOptions".into(),
        Value::Object(request.stream_options.clone()),
    );
    map.insert("tail".into(), request.tail.to_json());
    map.insert("firstKept".into(), request.first_kept.to_json());
}

impl JsonEncode for CompactionCheckpoint {
    fn to_json(&self) -> Value {
        let mut map = Map::new();
        match self {
            Self::Select => {
                map.insert("phase".into(), Value::from("select"));
            }
            Self::Summarize { request } => {
                map.insert("phase".into(), Value::from("summarize"));
                write_summary_request(&mut map, request);
            }
            Self::Retry { until, request } => {
                map.insert("phase".into(), Value::from("retry"));
                map.insert("until".into(), until.to_json());
                write_summary_request(&mut map, request);
            }
        }
        Value::Object(map)
    }
}

impl JsonDecode for CompactionCheckpoint {
    fn from_json(value: &Value) -> std::result::Result<Self, JsonDecodeError> {
        let object = expect_object(value)?;
        let phase: String = require_field(object, "phase")?;
        match phase.as_str() {
            "select" => Ok(Self::Select),
            "summarize" => Ok(Self::Summarize {
                request: SummaryRequest::from_json(value)?,
            }),
            "retry" => Ok(Self::Retry {
                until: require_field(object, "until")?,
                request: SummaryRequest::from_json(value)?,
            }),
            other => Err(JsonDecodeError::new(format!(
                "unknown compaction checkpoint phase '{other}'"
            ))),
        }
    }
}

static DEFINITION: std::sync::LazyLock<durable::TaskDefinition> = std::sync::LazyLock::new(|| {
    durable::TaskDefinition::new(COMPACTION_KIND, 1, |_| {
        to_value(&CompactionCheckpoint::Select)
    })
});

/// Create a compaction task with its status in this commit. `owner` is the generation that waits for it (a blocking
/// compaction); without one it is conversation-owned, and background unless it is manual.
pub(crate) fn create_compaction(
    tx: &mut Tx<'_>,
    conversation_id: ConversationId,
    reason: &str,
    instructions: Option<&str>,
    owner: Option<TaskId>,
) -> Result<TaskId> {
    let mut input = json!({ "reason": reason });
    if let Some(instructions) = instructions
        && let Some(map) = input.as_object_mut()
    {
        map.insert("instructions".to_owned(), json!(instructions));
    }
    let ownership = match owner {
        Some(owner) => TaskOwnership::Task(owner),
        None => TaskOwnership::Conversation,
    };
    let task_id = tx.create_task(
        &DEFINITION,
        input,
        TaskOptions {
            ownership,
            conversation_id: Some(conversation_id),
            background: owner.is_none() && reason != "manual",
            ..TaskOptions::default()
        },
    )?;
    let live = live(tx, conversation_id)?;
    super::live::add_compaction_status(
        &live,
        json!({ "taskId": task_id.0, "reason": reason, "blocking": owner.is_some(), "attempt": 1 }),
    )?;
    Ok(task_id)
}

fn context_tokens(usage: &ai_types::Usage) -> u64 {
    if usage.total_tokens > 0 {
        usage.total_tokens
    } else {
        usage.input + usage.output + usage.cache_read + usage.cache_write
    }
}

/// Size of a request over `view` followed by `extra`: the usage of the newest assistant appended after the head
/// marker, plus estimates of the messages after it; without one, estimates of every message.
pub fn estimate_context(view: &ContextView, extra: &[Message]) -> u64 {
    let after = view.head.as_ref().map(|head| head.id);
    let mut measured: Option<&AssistantMessage> = None;
    for (index, entry) in view.entries.iter().enumerate().rev() {
        if measured.is_some() {
            break;
        }
        if after.is_some_and(|after| entry.id <= after) {
            continue;
        }
        measured = view.contributions[index]
            .iter()
            .rev()
            .find_map(|message| match message {
                Message::Assistant(assistant) if context_tokens(&assistant.usage) > 0 => {
                    Some(assistant)
                }
                _ => None,
            });
    }
    let (from, mut tokens) = match measured {
        None => (0, 0),
        Some(assistant) => {
            let position = view
                .messages
                .iter()
                .rposition(
                    |message| matches!(message, Message::Assistant(each) if each == assistant),
                )
                .map_or(0, |index| index + 1);
            (position, context_tokens(&assistant.usage))
        }
    };
    for message in view.messages.iter().skip(from).chain(extra) {
        tokens += ai_types::transcript::estimate_message_tokens(message);
    }
    tokens
}

/// [`estimate_context`] of `view` followed by the messages of the `planned` entries.
pub(crate) fn estimate_planned(view: &ContextView, planned: &[EntryDraft]) -> Result<u64> {
    let mut extra = Vec::new();
    for entry in planned {
        for message in entry.model.iter().flatten() {
            extra.push(super::context::message_of(message.clone())?);
        }
    }
    Ok(estimate_context(view, &extra))
}

/// Which threshold compaction preparation starts (spec §8.3): blocking above `contextWindow - reserveTokens`,
/// background above the background threshold, and only when range selection finds a cut.
pub(crate) fn threshold_compaction(
    view: &ContextView,
    planned: &[EntryDraft],
    context_window: u64,
    policy: &CompactionPolicy,
) -> Result<Option<Threshold>> {
    if !policy.enabled || context_window == 0 {
        return Ok(None);
    }
    let tokens = estimate_planned(view, planned)?;
    let blocking = context_window.saturating_sub(policy.reserve_tokens);
    let background = blocking.saturating_sub(policy.background_tokens);
    let over = if tokens > blocking {
        Some(Threshold::Blocking)
    } else if policy.background_tokens > 0 && tokens > background {
        Some(Threshold::Background)
    } else {
        None
    };
    if over.is_none() || select_cut(view, policy.keep_recent_tokens).is_none() {
        return Ok(None);
    }
    Ok(over)
}

/// Index in `view.entries` of the first entry a summary keeps, or `None` when there is nothing to compact. Walks back
/// from the tail until `keep_recent_tokens` are kept, then cuts at the first candidate at or after that entry: an
/// entry whose contribution starts with a user or assistant message, never a tool result, and never a user entry
/// that a result of the preceding assistant's calls still follows.
pub fn select_cut(view: &ContextView, keep_recent_tokens: u64) -> Option<usize> {
    let contributions = &view.contributions;
    let start = usize::from(view.head.is_some());
    let candidates: Vec<usize> = (start..contributions.len())
        .filter(|index| is_candidate(contributions, *index))
        .collect();
    let mut kept = 0;
    let mut cut = None;
    for index in (start..contributions.len()).rev() {
        kept += contributions[index]
            .iter()
            .map(ai_types::transcript::estimate_message_tokens)
            .sum::<u64>();
        if kept < keep_recent_tokens {
            continue;
        }
        cut = candidates
            .iter()
            .copied()
            .find(|candidate| *candidate >= index)
            .or_else(|| candidates.last().copied());
        break;
    }
    let cut = cut?;
    (start..cut)
        .any(|index| !contributions[index].is_empty())
        .then_some(cut)
}

fn preceding_tool_call_ids(contributions: &[Vec<Message>], index: usize) -> Vec<String> {
    for before in (0..index).rev() {
        let assistant = contributions[before]
            .iter()
            .rev()
            .find_map(|message| match message {
                Message::Assistant(assistant) => Some(assistant),
                _ => None,
            });
        if let Some(assistant) = assistant {
            return assistant
                .content
                .iter()
                .filter_map(|content| match content {
                    AssistantContent::ToolCall(call) => Some(call.id.clone()),
                    _ => None,
                })
                .collect();
        }
    }
    Vec::new()
}

fn has_following_tool_result(
    contributions: &[Vec<Message>],
    index: usize,
    calls: &[String],
) -> bool {
    for (after, messages) in contributions.iter().enumerate().skip(index) {
        for (position, message) in messages.iter().enumerate() {
            match message {
                Message::Assistant(_) if after > index || position > 0 => return false,
                Message::ToolResult(result) if calls.contains(&result.tool_call_id) => return true,
                _ => {}
            }
        }
    }
    false
}

fn is_candidate(contributions: &[Vec<Message>], index: usize) -> bool {
    match contributions[index].first() {
        Some(Message::Assistant(_)) => return true,
        Some(Message::User(_)) => {}
        _ => return false,
    }
    let calls = preceding_tool_call_ids(contributions, index);
    calls.is_empty() || !has_following_tool_result(contributions, index, &calls)
}

/// What a compaction cutting `view` at `cut` summarizes (`prepareCompaction`): the context before the cut (after the
/// previous compaction's summary, which is updated instead), split at the start of the cut's turn when the cut is
/// inside one, and the files the summarized part and the previous compaction touched.
pub fn summary_plan(view: &ContextView, cut: usize) -> SummaryPlan {
    let previous = view
        .head
        .as_ref()
        .filter(|head| head.kind == entries::COMPACTION);
    let previous_summary = previous.and_then(|head| {
        let content = head.model.as_ref()?.first()?.get("content")?;
        let text = content
            .as_str()
            .or_else(|| {
                content
                    .get_index(0)
                    .and_then(|block| block.get("text"))
                    .and_then(Value::as_str)
            })?
            .to_string();
        let text = text
            .strip_prefix(session_journal::context::COMPACTION_SUMMARY_PREFIX)
            .unwrap_or(&text);
        Some(
            text.strip_suffix(session_journal::context::COMPACTION_SUMMARY_SUFFIX)
                .unwrap_or(text)
                .to_string(),
        )
    });
    let start = usize::from(previous.is_some());
    let cut = cut.max(start);

    let starts_turn = |index: usize| {
        view.entries
            .get(index)
            .is_some_and(|entry| entry.kind == entries::USER || entry.kind == entries::RESET)
    };
    let turn_start = if cut >= view.contributions.len() || starts_turn(cut) {
        None
    } else {
        (start..cut).rev().find(|index| starts_turn(*index))
    };

    let values = |range: std::ops::Range<usize>| -> Vec<Value> {
        order_tool_results(&view.contributions[range].concat())
            .iter()
            .filter(|message| !matches!(message, Message::System(_)))
            .map(|message| strict(to_value(message)))
            .collect()
    };

    let (history, prefix) = match turn_start {
        Some(turn) => (values(start..turn), values(turn..cut)),
        None => (values(start..cut), Vec::new()),
    };

    let details = previous
        .and_then(|head| head.data.as_ref())
        .and_then(|data| data.get("details"));
    let file_ops = super::child_summary::file_operations(
        details,
        &history.iter().chain(prefix.iter()).collect::<Vec<_>>(),
    );

    SummaryPlan {
        split: turn_start.is_some(),
        history,
        prefix,
        previous_summary,
        file_ops,
    }
}

pub(crate) fn compaction_task(services: Arc<Services>) -> Task {
    let (select, summarize, retry) = (services.clone(), services.clone(), services);
    Task::define(COMPACTION_KIND, 1, |input| (DEFINITION.initial)(input))
        .phase("select", move |_, runtime| select_phase(&select, runtime))
        .phase("summarize", move |task, runtime| {
            summarize_phase(&summarize, task, runtime)
        })
        .phase("retry", move |task, runtime| {
            retry_phase(&retry, task, runtime)
        })
        .abort(|_, runtime| {
            let conversation_id = runtime.conversation_id();
            let task_id = runtime.task_id();
            runtime.commit(&runtime.ctx(), |tx, _| {
                super::live::remove_compaction_status(&live(tx, conversation_id)?, task_id)?;
                Ok(Some(NextState::Terminal {
                    outcome: TaskOutcome::Aborted {
                        reason: None,
                        result: None,
                    },
                }))
            })
        })
        .build()
}

fn checkpoint_of(task: &TaskRecord) -> Result<CompactionCheckpoint> {
    match &task.state {
        TaskState::Pending { checkpoint }
        | TaskState::Running { checkpoint }
        | TaskState::Waiting { checkpoint, .. } => {
            from_value(checkpoint.clone(), "compaction checkpoint")
        }
        _ => Err(HarnessError::msg("A terminal compaction has no checkpoint")),
    }
}

fn finish(runtime: &TaskRuntime, outcome: TaskOutcome) -> Result<()> {
    let conversation_id = runtime.conversation_id();
    let task_id = runtime.task_id();
    runtime.commit(&runtime.ctx(), |tx, _| {
        super::live::remove_compaction_status(&live(tx, conversation_id)?, task_id)?;
        Ok(Some(NextState::Terminal { outcome }))
    })
}

fn fail(message: String, reason: &str) -> TaskOutcome {
    TaskOutcome::Failed {
        error: TaskOutcomeError {
            message,
            detail: Some(json!({ "reason": reason })),
        },
        result: None,
    }
}

fn select_phase(services: &Services, runtime: &TaskRuntime) -> Result<()> {
    let conversation_id = runtime.conversation_id();
    let agent = read_agent(runtime)?;
    let settings = (services.settings)();
    let model = agent
        .model
        .as_ref()
        .and_then(|model| services.models.get_model(&model.provider, &model.model_id));
    let (Some(model_ref), Some(_)) = (agent.model.clone(), model) else {
        let message = match &agent.model {
            None => "No model is configured".to_owned(),
            Some(model) => format!(
                "Model {}/{} is not available",
                model.provider, model.model_id
            ),
        };
        return finish(runtime, fail(message, "no_model"));
    };
    let view = runtime.read(|tx| read_context(tx, conversation_id, None))?;
    let policy = services.compaction_policy(conversation_id, &settings);
    let Some(cut) = select_cut(&view, policy.keep_recent_tokens) else {
        return finish(runtime, TaskOutcome::Completed { result: json!({}) });
    };
    let first_kept = view.entries[cut].id;
    let tail = view
        .entries
        .iter()
        .map(|entry| entry.id)
        .max()
        .unwrap_or(first_kept);
    let request = SummaryRequest {
        attempt: 1,
        model: model_ref,
        thinking_level: agent.thinking_level,
        stream_options: settings.stream,
        tail,
        first_kept,
    };
    runtime.commit(&runtime.ctx(), |_, _| {
        Ok(Some(NextState::Running {
            checkpoint: to_value(&CompactionCheckpoint::Summarize { request }),
        }))
    })
}

/// The summary of a clean `stop` with text and no tool call.
fn summary_text(message: &AssistantMessage) -> Option<String> {
    if message.stop_reason != StopReason::Stop
        || message
            .content
            .iter()
            .any(|content| matches!(content, AssistantContent::ToolCall(_)))
    {
        return None;
    }
    let text = message
        .content
        .iter()
        .filter_map(|content| match content {
            AssistantContent::Text(text) => Some(text.text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_owned();
    (!text.is_empty()).then_some(text)
}

fn summary_failure(message: &AssistantMessage, label: &str) -> String {
    match message.stop_reason {
        StopReason::Error | StopReason::Aborted => format!(
            "{label} failed: {}",
            message
                .error_message
                .clone()
                .unwrap_or_else(|| to_value(&message.stop_reason)
                    .as_str()
                    .unwrap_or_default()
                    .to_owned())
        ),
        StopReason::Length => format!("{label} hit the token limit; the summary is incomplete"),
        _ if message
            .content
            .iter()
            .any(|content| matches!(content, AssistantContent::ToolCall(_))) =>
        {
            format!("{label} attempted to call a tool")
        }
        _ => format!("{label} produced no text"),
    }
}

struct SummaryRun {
    texts: Vec<String>,
    responses: Vec<(Value, String)>,
    last: AssistantMessage,
}

fn run_summary_requests(
    services: &Services,
    runtime: &TaskRuntime,
    model: &ai_types::Model,
    request: &SummaryRequest,
    requests: Vec<compaction::SummaryRequest>,
) -> Result<SummaryRun> {
    let mut texts = Vec::new();
    let mut responses = Vec::new();
    let mut last = None;
    for summary_request in requests {
        let mut stream_options = request.stream_options.clone();
        stream_options.remove("deferred");
        stream_options.insert("cacheRetention".into(), json!("none"));
        stream_options.insert("maxTokens".into(), json!(summary_request.max_tokens));
        let stream_request = StreamRequest {
            options: stream_options,
            session_id: summary_request.session_id.clone(),
            reasoning: summary_request.reasoning.clone(),
            conversation_id: Some(runtime.conversation_id()),
            final_note: None,
        };
        let response = services.models.stream(
            model,
            &summary_request.context,
            &stream_request,
            runtime.signal(),
            &mut |_| {},
        )?;
        runtime.signal().check()?;
        let text = summary_text(&response);
        responses.push((
            to_value(&response.usage),
            format!("{}/{}", response.provider, response.model),
        ));
        let failed = text.is_none();
        texts.extend(text);
        last = Some(response);
        if failed {
            break;
        }
    }
    let Some(last) = last else {
        return Err(HarnessError::msg("compaction made no summary request"));
    };
    Ok(SummaryRun {
        texts,
        responses,
        last,
    })
}

fn schedule_compaction_retry(
    live: &chord_delta::Draft,
    task_id: TaskId,
    until: u64,
    message: &AssistantMessage,
    request: &SummaryRequest,
) -> Result<Option<NextState>> {
    if let Some(index) = super::live::compaction_status_index(live, task_id)? {
        let path = vec![
            chord_delta::Seg::from("compactions"),
            chord_delta::Seg::from(index),
            chord_delta::Seg::from("retry"),
        ];
        d(live.set(
            &path,
            json!({ "at": until, "error": message.error_message.clone().unwrap_or_default() }),
        ))?;
    }
    Ok(Some(NextState::Running {
        checkpoint: to_value(&CompactionCheckpoint::Retry {
            until,
            request: request.clone(),
        }),
    }))
}

#[allow(clippy::too_many_arguments, reason = "compaction outcome commit")]
fn commit_summary_outcome(
    runtime: &TaskRuntime,
    request: &SummaryRequest,
    summary: Option<(String, Vec<String>, Vec<String>)>,
    responses: &[(Value, String)],
    retry: Option<u64>,
    message: &AssistantMessage,
    prefix_request: Option<usize>,
    modes: super::inbox::QueueModes,
) -> Result<()> {
    let conversation_id = runtime.conversation_id();
    let task_id = runtime.task_id();
    runtime.commit(&runtime.ctx(), |tx, current| {
        for (usage, key) in responses {
            record_usage(tx, conversation_id, Bucket::Models, key, usage)?;
        }
        let live = live(tx, conversation_id)?;
        if let Some((summary, read, modified)) = &summary {
            let details = json!({ "readFiles": read, "modifiedFiles": modified });
            return place_summary(
                tx,
                runtime,
                current,
                &live,
                request.first_kept,
                (summary, &details),
                modes,
            );
        }
        if let Some(until) = retry {
            return schedule_compaction_retry(&live, task_id, until, message, request);
        }
        super::live::remove_compaction_status(&live, task_id)?;
        let label = if prefix_request == Some(responses.len() - 1) {
            "Turn prefix summarization"
        } else {
            "Summarization"
        };
        Ok(Some(NextState::Terminal {
            outcome: fail(summary_failure(message, label), "model_error"),
        }))
    })
}

fn summarize_phase(services: &Services, task: &TaskRecord, runtime: &TaskRuntime) -> Result<()> {
    let CompactionCheckpoint::Summarize { request } = checkpoint_of(task)? else {
        return Err(HarnessError::msg(
            "summarize phase without a summary request",
        ));
    };
    let conversation_id = runtime.conversation_id();
    let Some(model) = services
        .models
        .get_model(&request.model.provider, &request.model.model_id)
    else {
        let message = format!(
            "Model {}/{} is not available",
            request.model.provider, request.model.model_id
        );
        return finish(runtime, fail(message, "no_model"));
    };
    let view = runtime.read(|tx| read_context(tx, conversation_id, Some(request.tail)))?;
    let cut = view
        .entries
        .iter()
        .position(|entry| entry.id == request.first_kept)
        .unwrap_or(0);
    let plan = summary_plan(&view, cut);
    let session_id = ensure_provider_session_id(runtime)?;
    let settings = (services.settings)();

    let options = compaction::CompactOptions {
        model: &model,
        custom_instructions: task.input.get("instructions").and_then(Value::as_str),
        thinking_level: Some(request.thinking_level.as_str()),
        session_id: Some(session_id.as_str()),
        now_ms: runtime.now()? as i64,
    };

    let reserve = services
        .compaction_policy(conversation_id, &settings)
        .reserve_tokens;
    let requests = super::child_summary::summary_requests(&plan, reserve, &options);
    let prefix_request = (plan.split && !plan.prefix.is_empty()).then(|| requests.len() - 1);

    let run = run_summary_requests(services, runtime, &model, &request, requests)?;
    let summary = (run.texts.len() == run.responses.len())
        .then(|| super::child_summary::compose_summary(&plan, &run.texts));
    let retry = settings
        .retry
        .retry_delay(request.attempt, &run.last)
        .map(|delay| runtime.now().map(|now| now + delay))
        .transpose()?;

    commit_summary_outcome(
        runtime,
        &request,
        summary,
        &run.responses,
        retry,
        &run.last,
        prefix_request,
        settings.queue_modes(),
    )
}

fn update_retry_status(live: &chord_delta::Draft, task_id: TaskId, attempt: u64) -> Result<()> {
    let Some(index) = super::live::compaction_status_index(live, task_id)? else {
        return Ok(());
    };
    let status = vec![
        chord_delta::Seg::from("compactions"),
        chord_delta::Seg::from(index),
    ];

    let mut attempt_path = status.clone();
    attempt_path.push(chord_delta::Seg::from("attempt"));
    d(live.set(&attempt_path, json!(attempt)))?;

    let mut retry_path = status;
    retry_path.push(chord_delta::Seg::from("retry"));
    d(live.delete(&retry_path))?;
    Ok(())
}

fn retry_phase(_services: &Services, task: &TaskRecord, runtime: &TaskRuntime) -> Result<()> {
    let CompactionCheckpoint::Retry { until, request } = checkpoint_of(task)? else {
        return Err(HarnessError::msg("retry phase without a retry checkpoint"));
    };
    runtime.sleep(until, &runtime.ctx())?;
    let attempt = request.attempt + 1;
    let conversation_id = runtime.conversation_id();
    let task_id = runtime.task_id();
    runtime.commit(&runtime.ctx(), |tx, _| {
        let live = live(tx, conversation_id)?;
        update_retry_status(&live, task_id, attempt)?;
        Ok(Some(NextState::Running {
            checkpoint: to_value(&CompactionCheckpoint::Summarize {
                request: SummaryRequest { attempt, ..request },
            }),
        }))
    })
}

fn summary_model_message(text: &str, now: u64) -> Value {
    json!({
        "role": "user",
        "content": [{ "type": "text", "text": text }],
        "timestamp": now,
    })
}

fn compaction_entry_draft(
    first_kept: EntryId,
    model_message: Value,
    reason: Value,
    details: &Value,
) -> EntryDraft {
    EntryDraft {
        head: Some(EntryHead::Entry(first_kept)),
        model: Some(vec![model_message]),
        data: Some(json!({ "reason": reason, "details": details })),
        ..EntryDraft::new(entries::COMPACTION)
    }
}

/// Place the summary entry and complete. A blocking compaction, owned by its generation, appends it; a
/// conversation-owned one admits it as a write submission, placed at once when idle, otherwise at the next boundary,
/// or settled `stale`.
fn place_summary(
    tx: &mut Tx<'_>,
    runtime: &TaskRuntime,
    current: &TaskRecord,
    live: &chord_delta::Draft,
    first_kept: EntryId,
    (summary, details): (&str, &Value),
    modes: super::inbox::QueueModes,
) -> Result<Option<NextState>> {
    let conversation_id = runtime.conversation_id();
    super::live::remove_compaction_status(live, runtime.task_id())?;
    let text = format!(
        "{}{summary}{}",
        session_journal::context::COMPACTION_SUMMARY_PREFIX,
        session_journal::context::COMPACTION_SUMMARY_SUFFIX
    );
    let now = runtime.now()?;
    let reason = current.input.get("reason").cloned().unwrap_or(Value::Null);
    let model_message = summary_model_message(&text, now);

    let result = match current.owner {
        None => {
            let entry = json!({
                "kind": entries::COMPACTION,
                "head": first_kept.0,
                "model": [model_message],
                "data": { "reason": reason, "details": details },
            });
            let draft = SubmissionDraft::write(entry)
                .request_id(&format!("compaction:{}", runtime.task_id().0));
            let id = admit_submission(tx, conversation_id, &draft, now, modes)?;
            json!({ "submissionId": id.0 })
        }
        Some(_) => {
            let draft = compaction_entry_draft(first_kept, model_message, reason, details);
            let entry = tx.append_entry(conversation_id, draft)?;
            json!({ "entryId": entry.id.0 })
        }
    };
    Ok(Some(completed(result)))
}
