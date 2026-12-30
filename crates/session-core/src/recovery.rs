//! Recovery of a session whose worker died: the lane's open operation (a run whose terminal transaction never
//! committed) is settled from what the journal committed, without another provider call and without replaying any
//! cell, and the queued messages that were waiting in the lane's inbox are handed back to the queues.
//!
//! The settlement follows the TypeScript harness (`drive/recovery.ts`): an assistant request that was in flight
//! becomes an interrupted error message built from its committed frame prefix; a tool batch whose calls never
//! reported becomes error results whose outcome is unknown (cells are never replayed, `replay: "never"`). The
//! operation then ends `failed` with code `interrupted` (a cancel request that was already recorded ends it
//! `aborted`). Whether the work continues is the caller's choice ([`Recovered::resume`]).

use crate::storage_port::ns::{
    BRANCH_TIP, ENTRY_LABEL, LANE_STATE, OP_META, OP_PREPARATION, OP_RESULT, OP_STATE, OP_TOOL_ARGS, PENDING_ENTRY,
    PENDING_FRAMES,
};
use crate::storage_port::run::OpAt;
use crate::storage_port::{MAIN_LANE, SessionStorageAccess, SessionStoragePort, StorageWriteOp, usage};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;

/// `interruptedAssistantMessage`'s warning.
pub const INTERRUPTED_ASSISTANT: &str = "Assistant request was interrupted. The preceding content is the latest committed partial; newer live output may be missing and the external outcome is unknown.";

/// The result of a cell that was running when the worker died.
pub const INTERRUPTED_CELL: &str = "Interrupted; effect unknown: the session worker stopped while this cell ran. It may have partially run and was not replayed; the kernel was restored from its last checkpoint. Check what it changed before you run it again.";

/// The prompt of a run that continues interrupted work.
pub const CONTINUE_PROMPT: &str = "[Ultron] The session worker stopped during the previous turn and was restarted. Committed work is intact; the step that was running when it stopped was interrupted (see above). Continue the task from where it stopped.";

/// The user message field that counts consecutive recoveries (a continuation prompt carries its depth).
pub const RECOVERY_DEPTH: &str = "ultronRecovery";

/// How many interrupted continuations in a row are resumed before recovery stops resuming.
pub const MAX_RECOVERY_DEPTH: u64 = 2;

/// A queued message found in the lane's inbox.
#[derive(Clone, Debug, PartialEq)]
pub struct Inboxed {
    pub entry_id: String,
    /// `steer` or `followUp`.
    pub kind: String,
    pub message: Value,
}

/// What [`settle`] found and did.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Recovered {
    /// The interrupted operation it settled.
    pub operation_id: Option<String>,
    /// The terminal status it recorded (`failed`, `aborted`, or `completed` for a run whose last answer had
    /// already committed).
    pub status: Option<String>,
    /// The interrupted work should continue: the run had more to do and was not cancelled.
    pub resume: bool,
    /// The continuation depth of the interrupted run (0: the user's own prompt).
    pub depth: u64,
    /// Calls that were running and got interrupted results.
    pub interrupted_calls: usize,
    /// Messages still waiting in the lane's inbox, in order.
    pub queued: Vec<Inboxed>,
}

/// The committed frame prefix of a response reduced to its text and thinking (`reduceAssistantMessageFrames`
/// without tool calls: a call that never ran has no result, so it is not kept).
pub fn reduce_frames(frames: &[Value]) -> Option<Value> {
    let mut message: Option<Value> = None;
    let mut blocks: BTreeMap<u64, Value> = BTreeMap::new();
    for frame in frames {
        apply_frame(frame, &mut message, &mut blocks);
    }
    let mut message = message?;
    message["content"] = Value::Array(blocks.into_values().filter(|b| b["type"] != "toolCall").collect());
    Some(message)
}

fn apply_frame(frame: &Value, message: &mut Option<Value>, blocks: &mut BTreeMap<u64, Value>) {
    let index = frame["contentIndex"].as_u64().unwrap_or(0);
    match frame["type"].as_str() {
        Some("start") => *message = Some(frame["partial"].clone()),
        Some("text_start" | "thinking_start") => {
            blocks.insert(index, frame["content"].clone());
        }
        Some("text_delta") => append_block_delta(blocks, index, "text", frame),
        Some("thinking_delta") => append_block_delta(blocks, index, "thinking", frame),
        Some("text_end") => set_block_end(blocks, index, "text", frame),
        Some("thinking_end") => set_block_end(blocks, index, "thinking", frame),
        _ => {}
    }
}

fn append_block_delta(blocks: &mut BTreeMap<u64, Value>, index: u64, key: &str, frame: &Value) {
    if let Some(block) = blocks.get_mut(&index) {
        let text = format!(
            "{}{}",
            block[key].as_str().unwrap_or(""),
            frame["delta"].as_str().unwrap_or("")
        );
        block[key] = json!(text);
    }
}

fn set_block_end(blocks: &mut BTreeMap<u64, Value>, index: u64, key: &str, frame: &Value) {
    if let Some(block) = blocks.get_mut(&index)
        && let Some(content) = frame["content"].as_str()
    {
        block[key] = json!(content);
    }
}

/// `interruptedAssistantMessage`: the partial (or an empty message of `model`) as a settled error.
pub fn interrupted_assistant(model: &Value, partial: Option<Value>) -> Value {
    let mut message = partial.unwrap_or_else(|| {
        json!({"role": "assistant", "content": [], "api": "unknown",
            "provider": model["provider"], "model": model["modelId"]})
    });
    message["usage"] = usage::empty_usage();
    message["stopReason"] = json!("error");
    message["errorMessage"] = json!(INTERRUPTED_ASSISTANT);
    message["timestamp"] = json!(jsrt::date::now_ms());
    message
}

/// The lane's queued messages: inbox items whose pending entries are still stored.
pub fn inbox(session: &dyn SessionStoragePort) -> Vec<Inboxed> {
    let state = session
        .value(LANE_STATE, MAIN_LANE)
        .ok()
        .flatten()
        .unwrap_or(Value::Null);
    state["inbox"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| {
            let entry_id = item["entryId"].as_str()?.to_string();
            let pending = session.value(PENDING_ENTRY, &entry_id).ok().flatten()?;
            Some(Inboxed {
                kind: item["kind"].as_str().unwrap_or("followUp").to_string(),
                message: pending["payload"].clone(),
                entry_id,
            })
        })
        .collect()
}

/// How the state an operation was left in ends it.
enum Ending {
    /// The work that was in flight is settled as interrupted; the run may continue.
    Interrupted,
    /// The run had nothing left to do.
    Completed,
    /// The run had already failed with this error.
    Failed { code: &'static str, message: String },
    /// A state this build does not write: settled without continuing.
    Unknown,
}

/// The continuation depth of the run whose operation is `meta`: its prompt's [`RECOVERY_DEPTH`], else 0.
fn depth(session: &dyn SessionStoragePort, meta: &Value) -> u64 {
    meta["intent"]["promptEntryIds"][0]
        .as_str()
        .and_then(|id| session.entry(id).ok().flatten())
        .and_then(|entry| entry["message"][RECOVERY_DEPTH].as_u64())
        .unwrap_or(0)
}

/// Settle the lane's open operation, if any, in one transaction; report it and the inbox.
pub fn settle<S: SessionStorageAccess + ?Sized>(storage: &mut S) -> Result<Recovered, String> {
    storage.with_storage(|session| {
        let lane_state = session
            .value(LANE_STATE, MAIN_LANE)
            .ok()
            .flatten()
            .unwrap_or(Value::Null);
        let Some(operation) = lane_state["currentOperationId"].as_str().map(str::to_string) else {
            return Ok(Recovered {
                queued: inbox(session),
                ..Recovered::default()
            });
        };
        let state = session
            .value(OP_STATE, &operation)
            .ok()
            .flatten()
            .unwrap_or(Value::Null);
        let meta = session.value(OP_META, &operation).ok().flatten().unwrap_or(Value::Null);
        let cancelled = state["control"]["status"] == "cancel_requested";
        let mut writes = Vec::new();
        let mut tip = session.branch_tip(MAIN_LANE).ok().flatten().flatten();
        let mut interrupted_calls = 0;
        let stored_at = state["at"].as_str().unwrap_or_default().to_string();
        let ending = settle_op_state(
            session,
            &operation,
            &state,
            cancelled,
            &mut writes,
            &mut tip,
            &mut interrupted_calls,
        );
        if let Some(tip) = &tip {
            writes.push(StorageWriteOp::set_value(BRANCH_TIP, MAIN_LANE, json!(tip)));
        }
        let status = settlement_status(&ending, cancelled);
        let result = build_op_result(&operation, &meta, status, &ending, &stored_at, tip);
        let queued = inbox(session);
        append_terminal_writes(session, &operation, result, &queued, &mut writes);
        session.commit(&writes).map_err(|err| err.to_string())?;
        let depth = depth(session, &meta);
        let run = meta["intent"]["kind"].as_str().is_none_or(|k| k == "run");
        Ok(Recovered {
            operation_id: Some(operation),
            status: Some(status.to_string()),
            resume: run && status == "failed" && matches!(ending, Ending::Interrupted) && depth < MAX_RECOVERY_DEPTH,
            depth,
            interrupted_calls,
            queued,
        })
    })
}

fn settle_op_state(
    session: &dyn SessionStoragePort,
    operation: &str,
    state: &Value,
    cancelled: bool,
    writes: &mut Vec<StorageWriteOp>,
    tip: &mut Option<String>,
    interrupted_calls: &mut usize,
) -> Ending {
    match OpAt::of(state) {
        Some(OpAt::AssistantEffectPending) => settle_assistant_pending(session, operation, state, writes, tip),
        Some(OpAt::Tools) => settle_tools_batch(session, operation, state, writes, tip, interrupted_calls),
        Some(OpAt::NavigationReadyToCommit) => settle_navigation(state, cancelled, writes, tip),
        Some(at) if is_may_finish(at, state) => Ending::Completed,
        Some(OpAt::AssistantFailed) => Ending::Failed {
            code: "assistant_error",
            message: state["errorMessage"].as_str().unwrap_or_default().to_string(),
        },
        Some(
            OpAt::Starting
            | OpAt::Checkpoint
            | OpAt::AssistantReady
            | OpAt::AssistantRetryWait
            | OpAt::SummaryDeciding
            | OpAt::SummaryReady
            | OpAt::SummaryEffectPending
            | OpAt::SummaryRetryWait,
        ) => Ending::Interrupted,
        None => Ending::Unknown,
    }
}

fn is_may_finish(at: OpAt, state: &Value) -> bool {
    (at == OpAt::Checkpoint && state["continuation"]["kind"] == "may_finish")
        || (at.is_summary() && state["task"]["boundary"]["resumeAfter"]["continuation"]["kind"] == "may_finish")
}

fn settle_assistant_pending(
    session: &dyn SessionStoragePort,
    operation: &str,
    state: &Value,
    writes: &mut Vec<StorageWriteOp>,
    tip: &mut Option<String>,
) -> Ending {
    let response = state["responseEntryId"].as_str().unwrap_or_default().to_string();
    let key = format!("{operation}:{response}");
    let frames: Vec<Value> = session
        .read_list(PENDING_FRAMES, &key, Some(1000))
        .unwrap_or_default()
        .into_iter()
        .map(|e| e.value)
        .collect();
    let model = &state["generationContext"]["configuration"]["model"];
    let message = interrupted_assistant(model, reduce_frames(&frames));
    writes.push(StorageWriteOp::message_entry(&response, tip.as_deref(), message));
    writes.push(StorageWriteOp::delete_list(PENDING_FRAMES, &key));
    *tip = Some(response);
    Ending::Interrupted
}

fn settle_tools_batch(
    session: &dyn SessionStoragePort,
    operation: &str,
    state: &Value,
    writes: &mut Vec<StorageWriteOp>,
    tip: &mut Option<String>,
    interrupted_calls: &mut usize,
) -> Ending {
    let batch = &state["batch"];
    let assistant = batch["assistantEntryId"].as_str().unwrap_or_default();
    let content = session
        .entry(assistant)
        .ok()
        .flatten()
        .map_or(Value::Null, |e| e["message"]["content"].clone());
    for call in batch["calls"].as_array().into_iter().flatten() {
        settle_tool_call(
            session,
            operation,
            batch,
            &content,
            call,
            writes,
            tip,
            interrupted_calls,
        );
    }
    Ending::Interrupted
}

#[expect(clippy::too_many_arguments, reason = "internal recovery helper")]
fn settle_tool_call(
    session: &dyn SessionStoragePort,
    operation: &str,
    batch: &Value,
    content: &Value,
    call: &Value,
    writes: &mut Vec<StorageWriteOp>,
    tip: &mut Option<String>,
    interrupted_calls: &mut usize,
) {
    let result_id = call["resultEntryId"].as_str().unwrap_or_default().to_string();
    let block = &content[call["sourceIndex"].as_u64().unwrap_or(0) as usize];
    let result = match session.value(PENDING_ENTRY, &result_id).ok().flatten() {
        Some(pending) => {
            writes.push(StorageWriteOp::delete_value(PENDING_ENTRY, &result_id));
            pending["payload"].clone()
        }
        None => {
            *interrupted_calls += 1;
            json!({"role": "toolResult", "toolCallId": block["id"], "toolName": block["name"],
                "content": [{"type": "text", "text": INTERRUPTED_CELL}], "isError": true,
                "timestamp": jsrt::date::now_ms()})
        }
    };
    writes.push(StorageWriteOp::message_entry(&result_id, tip.as_deref(), result));
    let args_key = format!(
        "{operation}:{}:{}",
        batch["turnId"].as_str().unwrap_or_default(),
        call["sourceIndex"]
    );
    if session.value(OP_TOOL_ARGS, &args_key).ok().flatten().is_some() {
        writes.push(StorageWriteOp::delete_value(OP_TOOL_ARGS, &args_key));
    }
    *tip = Some(result_id);
}

fn settle_navigation(
    state: &Value,
    cancelled: bool,
    writes: &mut Vec<StorageWriteOp>,
    tip: &mut Option<String>,
) -> Ending {
    if !cancelled {
        *tip = state["targetId"].as_str().map(str::to_string);
        let labelled = state["labelEntryId"]
            .as_str()
            .map(str::to_string)
            .or_else(|| tip.clone());
        if let (Some(entry), Some(label)) = (labelled, state["label"].as_str()) {
            writes.push(StorageWriteOp::set_value(ENTRY_LABEL, &entry, json!(label)));
        }
        if tip.is_none() {
            writes.push(StorageWriteOp::set_value(BRANCH_TIP, MAIN_LANE, Value::Null));
        }
    }
    Ending::Completed
}

fn settlement_status(ending: &Ending, cancelled: bool) -> &'static str {
    match (ending, cancelled) {
        (_, true) => "aborted",
        (Ending::Completed, false) => "completed",
        _ => "failed",
    }
}

fn build_op_result(
    operation: &str,
    meta: &Value,
    status: &str,
    ending: &Ending,
    stored_at: &str,
    tip: Option<String>,
) -> Value {
    let mut result = Map::new();
    result.insert("operationId".into(), operation.into());
    result.insert("kind".into(), meta["intent"]["kind"].as_str().unwrap_or("run").into());
    result.insert("status".into(), status.into());
    if status == "failed" {
        let error = match ending {
            Ending::Failed { code, message } => json!({"code": code, "message": message}),
            Ending::Unknown => json!({"code": "interrupted", "message": format!(
                "The session worker stopped during this run, in a state this build does not know ({stored_at:?})"
            )}),
            _ => json!({"code": "interrupted", "message": "The session worker stopped during this run"}),
        };
        result.insert("error".into(), error);
    }
    result.insert("fromTipId".into(), meta["sourceTipId"].clone());
    result.insert("tipId".into(), tip.map_or(Value::Null, Value::from));
    result.insert("startedAt".into(), meta["startedAt"].clone());
    result.insert("endedAt".into(), json!(jsrt::date::now_ms()));
    Value::Object(result)
}

fn append_terminal_writes(
    session: &dyn SessionStoragePort,
    operation: &str,
    result: Value,
    queued: &[Inboxed],
    writes: &mut Vec<StorageWriteOp>,
) {
    let kept: Vec<Value> = queued
        .iter()
        .map(|q| json!({"entryId": q.entry_id, "kind": q.kind}))
        .collect();
    let preparations: Vec<String> = session
        .scan_values(OP_PREPARATION, &format!("{operation}:"))
        .unwrap_or_default()
        .into_iter()
        .map(|stored| stored.key)
        .collect();
    writes.extend(
        preparations
            .iter()
            .map(|key| StorageWriteOp::delete_value(OP_PREPARATION, key)),
    );
    writes.extend([
        StorageWriteOp::delete_value(OP_META, operation),
        StorageWriteOp::delete_value(OP_STATE, operation),
        StorageWriteOp::set_value(OP_RESULT, operation, result),
        StorageWriteOp::set_value(
            LANE_STATE,
            MAIN_LANE,
            json!({"currentOperationId": null, "lastOperationId": operation, "inbox": kept}),
        ),
    ]);
}
