//! Folds one harness event into a lane snapshot, so a watcher keeps a replica of the lane (its
//! open operation, running tools, transcript, queues and stats) from the event stream alone.
//! Navigation completion cannot be folded: it asks for a fresh snapshot.

use ultron_json::{JsonMap as Map, JsonValue as Value};

/// The snapshot cannot be advanced from the event; the watcher must take a fresh one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reduction {
    Rebase,
}

fn set_field(target: &mut Value, key: &str, value: Value) {
    if let Some(map) = target.as_object_mut() {
        map.insert(key.to_string(), value);
    }
}

fn get_or_null(value: &Value, key: &str) -> Value {
    value.get(key).cloned().unwrap_or(Value::Null)
}

fn str_field<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

/// `{ ...fields }` where an `undefined` field is left out.
fn object(fields: &[(&str, Option<&Value>)]) -> Value {
    let mut map = Map::new();
    for (key, value) in fields {
        if let Some(value) = value {
            map.insert((*key).into(), (*value).clone());
        }
    }
    Value::Object(map)
}

fn open_operation(kind: &str, event: &Value, from_tip: &Value) -> Value {
    let kind_val = Value::from(kind);
    let status_val = Value::from("open");
    let empty_tools = Value::Array(Vec::new());
    object(&[
        ("id", event.get("runId")),
        ("kind", Some(&kind_val)),
        ("startedAt", event.get("startedAt")),
        ("fromTipId", Some(from_tip)),
        ("status", Some(&status_val)),
        ("runningTools", Some(&empty_tools)),
    ])
}

/// The open operation when its ID is `id` (`matchingOperation`).
fn matching<'a>(snapshot: &'a mut Value, id: Option<&Value>) -> Option<&'a mut Map> {
    let operation = snapshot.get_mut("operation")?.as_object_mut()?;
    (id.is_some() && operation.get("id") == id).then_some(operation)
}

fn tools(operation: &mut Map) -> Option<&mut Vec<Value>> {
    operation.get_mut("runningTools")?.as_array_mut()
}

fn position(tools: &[Value], call: Option<&Value>) -> Option<usize> {
    tools.iter().position(|tool| tool.get("toolCallId") == call)
}

/// `result.status === "failed" ? { error } : {}`: the error is kept only for failed operations.
fn failure(event: &Value) -> Option<&Value> {
    (str_field(event, "status") == Some("failed"))
        .then(|| event.get("error"))
        .flatten()
}

fn increment(value: &mut Value) {
    *value = match (value.as_u64(), value.as_f64()) {
        (Some(number), _) => Value::from(number + 1),
        (None, Some(number)) => Value::from(number + 1.0),
        (None, None) => return,
    };
}

fn should_ignore_event(snapshot: &Value, event: &Value, kind: &str) -> bool {
    event
        .get("lane")
        .is_some_and(|lane| Some(lane) != snapshot.get("lane") && kind != "usage")
}

fn reduce_operation_start(snapshot: &mut Value, event: &Value, kind: &str) {
    let has_open_op = snapshot.get("operation").is_some_and(|op| !op.is_null());
    if kind == "compaction_start" && has_open_op {
        return;
    }
    let op_kind = match kind {
        "run_start" => "run",
        "navigation_start" => "navigation",
        _ => "compaction",
    };
    let tip = get_or_null(snapshot, "tipId");
    set_field(snapshot, "operation", open_operation(op_kind, event, &tip));
}

fn reduce_run_suspend(snapshot: &mut Value, event: &Value, run_id: Option<&Value>) {
    if let Some(operation) = matching(snapshot, run_id) {
        operation.remove("streamingMessage");
        let deferred = object(&[("handle", event.get("deferred")), ("poll", event.get("poll"))]);
        operation.insert("deferred".into(), deferred);
    }
}

fn reduce_retry_scheduled(snapshot: &mut Value, event: &Value, run_id: Option<&Value>) {
    if let Some(operation) = matching(snapshot, run_id) {
        let retry = object(&[
            ("attempt", event.get("attempt")),
            ("maxAttempts", event.get("maxAttempts")),
            ("nextAttemptAt", event.get("notBefore")),
        ]);
        operation.insert("retry".into(), retry);
    }
}

fn try_reduce_operation(
    snapshot: &mut Value,
    event: &Value,
    kind: &str,
    run_id: Option<&Value>,
) -> bool {
    match kind {
        "run_start" | "navigation_start" | "compaction_start" => {
            reduce_operation_start(snapshot, event, kind)
        }
        "operation_abort" => {
            if let Some(operation) = matching(snapshot, event.get("operationId")) {
                operation.insert("status".into(), "aborting".into());
            }
        }
        "run_resume" => {
            if let Some(operation) = matching(snapshot, run_id) {
                operation.remove("deferred");
            }
        }
        "run_suspend" => reduce_run_suspend(snapshot, event, run_id),
        "retry_scheduled" => reduce_retry_scheduled(snapshot, event, run_id),
        "retry_start" | "retry_end" => {
            if let Some(operation) = matching(snapshot, run_id) {
                operation.remove("retry");
            }
        }
        _ => return false,
    }
    true
}

fn reduce_message_start(snapshot: &mut Value, event: &Value, run_id: Option<&Value>) {
    let Some(message) = event.get("message") else {
        return;
    };
    let is_pending_assistant = str_field(message, "role") == Some("assistant")
        && run_id.is_some()
        && str_field(message, "stopReason") == Some("pending");
    if !is_pending_assistant {
        return;
    }
    if let Some(operation) = matching(snapshot, run_id) {
        operation.insert("streamingMessage".into(), message.clone());
    }
}

fn reduce_message_update(snapshot: &mut Value, event: &Value, run_id: Option<&Value>) {
    if let Some(message) = super::stream_fold::message_of(event) {
        if str_field(message, "role") != Some("assistant") {
            return;
        }
        if let Some(operation) = matching(snapshot, run_id) {
            operation.insert("streamingMessage".into(), message.clone());
        }
    } else if let Some(streaming) =
        matching(snapshot, run_id).and_then(|operation| operation.get_mut("streamingMessage"))
    {
        super::stream_fold::fold_update(streaming, event);
    }
}

fn reduce_tool_start(snapshot: &mut Value, event: &Value, run_id: Option<&Value>) {
    let Some(running) = matching(snapshot, run_id).and_then(tools) else {
        return;
    };
    let status_val = Value::from("running");
    let tool = object(&[
        ("status", Some(&status_val)),
        ("toolCallId", event.get("toolCallId")),
        ("toolName", event.get("toolName")),
        ("args", event.get("args")),
    ]);
    match position(running, event.get("toolCallId")) {
        Some(index) => running[index] = tool,
        None => running.push(tool),
    }
}

fn reduce_tool_update(snapshot: &mut Value, event: &Value, run_id: Option<&Value>) {
    let Some(running) = matching(snapshot, run_id).and_then(tools) else {
        return;
    };
    if let Some(index) = position(running, event.get("toolCallId"))
        && str_field(&running[index], "status") == Some("running")
        && let Some(partial) = event.get("partialResult")
    {
        set_field(&mut running[index], "result", partial.clone());
    }
}

fn reduce_tool_end(snapshot: &mut Value, event: &Value, run_id: Option<&Value>) {
    let Some(running) = matching(snapshot, run_id).and_then(tools) else {
        return;
    };
    let Some(index) = position(running, event.get("toolCallId")) else {
        return;
    };
    let args = running[index].get("args").cloned();
    let status_val = Value::from("settled");
    running[index] = object(&[
        ("status", Some(&status_val)),
        ("toolCallId", event.get("toolCallId")),
        ("toolName", event.get("toolName")),
        ("args", args.as_ref()),
        ("result", event.get("result")),
        ("isError", event.get("isError")),
    ]);
}

fn try_reduce_message_or_tool(
    snapshot: &mut Value,
    event: &Value,
    kind: &str,
    run_id: Option<&Value>,
) -> bool {
    match kind {
        "message_start" => reduce_message_start(snapshot, event, run_id),
        "message_update" => reduce_message_update(snapshot, event, run_id),
        "message_end" => {
            if let Some(operation) = matching(snapshot, run_id) {
                operation.remove("streamingMessage");
            }
        }
        "tool_start" => reduce_tool_start(snapshot, event, run_id),
        "tool_update" => reduce_tool_update(snapshot, event, run_id),
        "tool_end" => reduce_tool_end(snapshot, event, run_id),
        _ => return false,
    }
    true
}

fn remove_completed_tool(snapshot: &mut Value, entry: &Value) {
    let is_tool_result = str_field(entry, "type") == Some("message")
        && entry
            .get("message")
            .and_then(|msg| str_field(msg, "role"))
            == Some("toolResult");
    if !is_tool_result {
        return;
    }
    let call_id = entry.get("message").and_then(|msg| msg.get("toolCallId"));
    if let Some(running) = snapshot
        .get_mut("operation")
        .and_then(Value::as_object_mut)
        .and_then(tools)
        && let Some(index) = position(running, call_id)
    {
        running.remove(index);
    }
}

fn reduce_entry_added(snapshot: &mut Value, event: &Value) {
    let Some(entry) = event.get("entry") else {
        return;
    };
    let is_message = str_field(entry, "type") == Some("message");
    remove_completed_tool(snapshot, entry);
    if let Some(transcript) = snapshot.get_mut("transcript").and_then(Value::as_array_mut) {
        if str_field(entry, "type") == Some("compaction") {
            transcript.clear();
        }
        transcript.push(entry.clone());
    }
    set_field(snapshot, "tipId", get_or_null(entry, "id"));
    if is_message
        && let Some(count) = snapshot
            .get_mut("stats")
            .and_then(|stats| stats.get_mut("messageCount"))
    {
        increment(count);
    }
}

fn reduce_config_update(snapshot: &mut Value, event: &Value) {
    if event.get("lane").is_none() {
        return;
    }
    let field = match str_field(event, "property") {
        Some("model") => "model",
        Some("thinkingLevel") => "thinkingLevel",
        Some("activeTools") => "activeToolNames",
        _ => return,
    };
    if let Some(config) = snapshot.get_mut("configuration") {
        set_field(config, field, get_or_null(event, "value"));
    }
}

fn reduce_run_end(snapshot: &mut Value, event: &Value, run_id: Option<&Value>) {
    let tip = event.get("tipId");
    let run_kind = Value::from("run");
    let Some(operation) = matching(snapshot, run_id).filter(|op| op.get("kind") == Some(&run_kind))
    else {
        return;
    };
    let record = object(&[
        ("operationId", run_id),
        ("kind", Some(&run_kind)),
        ("status", event.get("status")),
        ("error", failure(event)),
        ("fromTipId", event.get("fromTipId")),
        ("tipId", tip),
        ("startedAt", operation.get("startedAt")),
        ("endedAt", event.get("endedAt")),
    ]);
    set_field(snapshot, "lastResult", record);
    set_field(snapshot, "operation", Value::Null);
    set_field(snapshot, "tipId", tip.cloned().unwrap_or(Value::Null));
}

fn reduce_compaction_end(snapshot: &mut Value, event: &Value, run_id: Option<&Value>) {
    let tip = get_or_null(snapshot, "tipId");
    let compaction_kind = Value::from("compaction");
    let Some(operation) =
        matching(snapshot, run_id).filter(|op| op.get("kind") == Some(&compaction_kind))
    else {
        return;
    };
    let record = object(&[
        ("operationId", run_id),
        ("kind", Some(&compaction_kind)),
        ("status", event.get("status")),
        ("error", failure(event)),
        ("fromTipId", operation.get("fromTipId")),
        ("tipId", Some(&tip)),
        ("startedAt", operation.get("startedAt")),
        ("endedAt", event.get("endedAt")),
    ]);
    set_field(snapshot, "lastResult", record);
    set_field(snapshot, "operation", Value::Null);
}

fn reduce_state_or_end(
    snapshot: &mut Value,
    event: &Value,
    kind: &str,
    run_id: Option<&Value>,
) -> Option<Reduction> {
    match kind {
        "entry_added" => reduce_entry_added(snapshot, event),
        "queue_update" => set_field(snapshot, "queues", get_or_null(event, "queues")),
        "usage" => {
            if let Some(stats) = snapshot.get_mut("stats") {
                set_field(stats, "usage", get_or_null(event, "totals"));
            }
        }
        "config_update" => reduce_config_update(snapshot, event),
        "run_end" => reduce_run_end(snapshot, event, run_id),
        "compaction_end" => reduce_compaction_end(snapshot, event, run_id),
        "navigation_end" => return Some(Reduction::Rebase),
        "fault" => set_field(snapshot, "faulted", Value::Bool(true)),
        _ => {}
    }
    None
}

/// Apply one harness event to a lane snapshot (`reduceLaneSnapshot`).
pub fn reduce_lane_snapshot(snapshot: &mut Value, event: &Value) -> Option<Reduction> {
    let kind = str_field(event, "type").unwrap_or("");
    if should_ignore_event(snapshot, event, kind) {
        return None;
    }
    let run_id = event.get("runId");
    if try_reduce_operation(snapshot, event, kind, run_id)
        || try_reduce_message_or_tool(snapshot, event, kind, run_id)
    {
        return None;
    }
    reduce_state_or_end(snapshot, event, kind, run_id)
}
