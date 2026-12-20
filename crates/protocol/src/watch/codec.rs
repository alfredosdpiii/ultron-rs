//! Monomorphic `JsonEncode` / `JsonDecode` implementations for [`super::WatchEvent`] and its
//! supporting types, preserving exact wire tags, field order, defaults, and optional omissions.

use ultron_json::{
    JsonDecode, JsonDecodeError, JsonEncode, JsonMap, JsonValue as Value, expect_object,
    optional_field, optional_field_or,
};

use super::{Ended, Failure, QueueItem, QueueKind, WatchEvent};

impl JsonEncode for QueueKind {
    fn to_json(&self) -> Value {
        Value::String(self.name().to_string())
    }
}

impl JsonDecode for QueueKind {
    fn from_json(value: &Value) -> Result<Self, JsonDecodeError> {
        let text = value.as_str().ok_or_else(|| {
            JsonDecodeError::new(format!(
                "expected string for QueueKind, got {}",
                value.kind_name()
            ))
        })?;
        Ok(QueueKind::parse(text).unwrap_or(QueueKind::FollowUp))
    }
}

impl JsonEncode for Ended {
    fn to_json(&self) -> Value {
        Value::String(self.name().to_string())
    }
}

impl JsonDecode for Ended {
    fn from_json(value: &Value) -> Result<Self, JsonDecodeError> {
        let text = value.as_str().ok_or_else(|| {
            JsonDecodeError::new(format!(
                "expected string for Ended, got {}",
                value.kind_name()
            ))
        })?;
        let status = match text {
            "completed" => Ended::Completed,
            "failed" => Ended::Failed,
            "aborted" => Ended::Aborted,
            "declined" => Ended::Declined,
            _ => Ended::Unknown,
        };
        Ok(status)
    }
}

impl JsonEncode for Failure {
    fn to_json(&self) -> Value {
        let mut map = JsonMap::new();
        push_opt(&mut map, "code", &self.code);
        push_val(&mut map, "message", &self.message);
        Value::Object(map)
    }
}

impl JsonDecode for Failure {
    fn from_json(value: &Value) -> Result<Self, JsonDecodeError> {
        let object = expect_object(value)?;
        Ok(Self {
            code: optional_field(object, "code")?,
            message: field_default(object, "message")?,
        })
    }
}

impl JsonEncode for QueueItem {
    fn to_json(&self) -> Value {
        let mut map = JsonMap::new();
        push_val(&mut map, "type", &self.item);
        push_val(&mut map, "kind", &self.kind);
        push_val(&mut map, "entryId", &self.entry_id);
        push_opt(&mut map, "message", &self.message);
        push_opt(&mut map, "customType", &self.custom_type);
        Value::Object(map)
    }
}

impl JsonDecode for QueueItem {
    fn from_json(value: &Value) -> Result<Self, JsonDecodeError> {
        let object = expect_object(value)?;
        Ok(Self {
            item: field_default(object, "type")?,
            kind: field_default(object, "kind")?,
            entry_id: field_default(object, "entryId")?,
            message: optional_field(object, "message")?,
            custom_type: optional_field(object, "customType")?,
        })
    }
}

fn tagged(tag: &str) -> JsonMap {
    let mut map = JsonMap::new();
    map.insert("type".to_string(), Value::String(tag.to_string()));
    map
}

fn push_val<T: JsonEncode>(map: &mut JsonMap, key: &str, value: &T) {
    map.insert(key.to_string(), value.to_json());
}

fn push_opt<T: JsonEncode>(map: &mut JsonMap, key: &str, value: &Option<T>) {
    if let Some(inner) = value {
        map.insert(key.to_string(), inner.to_json());
    }
}

fn field_default<T: JsonDecode + Default>(
    object: &JsonMap,
    key: &str,
) -> Result<T, JsonDecodeError> {
    optional_field_or(object, key, T::default())
}

fn field_value(object: &JsonMap, key: &str) -> Value {
    object.get(key).cloned().unwrap_or(Value::Null)
}

fn encode_run_or_message(event: &WatchEvent) -> Option<Value> {
    match event {
        WatchEvent::RunStart {
            run_id,
            started_at,
            lane,
        } => {
            let mut map = tagged("run_start");
            push_val(&mut map, "runId", run_id);
            push_val(&mut map, "startedAt", started_at);
            push_val(&mut map, "lane", lane);
            Some(Value::Object(map))
        }
        WatchEvent::RunEnd {
            lane,
            run_id,
            status,
            error,
            from_tip_id,
            tip_id,
            ended_at,
        } => {
            let mut map = tagged("run_end");
            push_val(&mut map, "lane", lane);
            push_val(&mut map, "runId", run_id);
            push_val(&mut map, "status", status);
            push_opt(&mut map, "error", error);
            push_val(&mut map, "fromTipId", from_tip_id);
            push_val(&mut map, "tipId", tip_id);
            push_val(&mut map, "endedAt", ended_at);
            Some(Value::Object(map))
        }
        WatchEvent::MessageStart {
            run_id,
            lane,
            message,
        } => {
            let mut map = tagged("message_start");
            push_opt(&mut map, "runId", run_id);
            push_val(&mut map, "lane", lane);
            push_val(&mut map, "message", message);
            Some(Value::Object(map))
        }
        WatchEvent::MessageUpdate {
            run_id,
            lane,
            frame,
            usage,
            message,
        } => {
            let mut map = tagged("message_update");
            push_opt(&mut map, "runId", run_id);
            push_val(&mut map, "lane", lane);
            push_val(&mut map, "frame", frame);
            push_val(&mut map, "usage", usage);
            push_opt(&mut map, "message", message);
            Some(Value::Object(map))
        }
        WatchEvent::MessageEnd {
            run_id,
            lane,
            message,
        } => {
            let mut map = tagged("message_end");
            push_opt(&mut map, "runId", run_id);
            push_val(&mut map, "lane", lane);
            push_val(&mut map, "message", message);
            Some(Value::Object(map))
        }
        _ => None,
    }
}

fn encode_tool_or_session(event: &WatchEvent) -> Option<Value> {
    match event {
        WatchEvent::ToolStart {
            run_id,
            lane,
            tool_call_id,
            tool_name,
            args,
        } => {
            let mut map = tagged("tool_start");
            push_opt(&mut map, "runId", run_id);
            push_val(&mut map, "lane", lane);
            push_val(&mut map, "toolCallId", tool_call_id);
            push_val(&mut map, "toolName", tool_name);
            push_val(&mut map, "args", args);
            Some(Value::Object(map))
        }
        WatchEvent::ToolUpdate {
            run_id,
            lane,
            tool_call_id,
            tool_name,
            args,
            partial_result,
        } => {
            let mut map = tagged("tool_update");
            push_opt(&mut map, "runId", run_id);
            push_val(&mut map, "lane", lane);
            push_val(&mut map, "toolCallId", tool_call_id);
            push_val(&mut map, "toolName", tool_name);
            push_val(&mut map, "args", args);
            push_val(&mut map, "partialResult", partial_result);
            Some(Value::Object(map))
        }
        WatchEvent::ToolEnd {
            run_id,
            lane,
            tool_call_id,
            tool_name,
            result,
            is_error,
        } => {
            let mut map = tagged("tool_end");
            push_opt(&mut map, "runId", run_id);
            push_val(&mut map, "lane", lane);
            push_val(&mut map, "toolCallId", tool_call_id);
            push_val(&mut map, "toolName", tool_name);
            push_val(&mut map, "result", result);
            push_val(&mut map, "isError", is_error);
            Some(Value::Object(map))
        }
        WatchEvent::QueueUpdate { lane, queues } => {
            let mut map = tagged("queue_update");
            push_val(&mut map, "lane", lane);
            push_val(&mut map, "queues", queues);
            Some(Value::Object(map))
        }
        WatchEvent::SessionName { lane, name } => {
            let mut map = tagged("session_name");
            push_val(&mut map, "lane", lane);
            push_val(&mut map, "name", name);
            Some(Value::Object(map))
        }
        WatchEvent::SessionInfoChanged { lane, name } => {
            let mut map = tagged("session_info_changed");
            push_val(&mut map, "lane", lane);
            push_opt(&mut map, "name", name);
            Some(Value::Object(map))
        }
        WatchEvent::EntryAdded { lane, entry } => {
            let mut map = tagged("entry_added");
            push_val(&mut map, "lane", lane);
            push_val(&mut map, "entry", entry);
            Some(Value::Object(map))
        }
        WatchEvent::Usage { lane, row, totals } => {
            let mut map = tagged("usage");
            push_val(&mut map, "lane", lane);
            push_val(&mut map, "row", row);
            push_val(&mut map, "totals", totals);
            Some(Value::Object(map))
        }
        _ => None,
    }
}

fn encode_retry_or_misc(event: &WatchEvent) -> Option<Value> {
    match event {
        WatchEvent::RetryScheduled {
            lane,
            run_id,
            step,
            attempt,
            max_attempts,
            delay_ms,
            not_before,
            error_message,
        } => {
            let mut map = tagged("retry_scheduled");
            push_val(&mut map, "lane", lane);
            push_opt(&mut map, "runId", run_id);
            push_val(&mut map, "step", step);
            push_val(&mut map, "attempt", attempt);
            push_val(&mut map, "maxAttempts", max_attempts);
            push_val(&mut map, "delayMs", delay_ms);
            push_val(&mut map, "notBefore", not_before);
            push_val(&mut map, "errorMessage", error_message);
            Some(Value::Object(map))
        }
        WatchEvent::RetryStart {
            lane,
            run_id,
            step,
            attempt,
        } => {
            let mut map = tagged("retry_start");
            push_val(&mut map, "lane", lane);
            push_opt(&mut map, "runId", run_id);
            push_val(&mut map, "step", step);
            push_val(&mut map, "attempt", attempt);
            Some(Value::Object(map))
        }
        WatchEvent::RetryEnd {
            lane,
            run_id,
            step,
            attempt,
            success,
            final_error,
        } => {
            let mut map = tagged("retry_end");
            push_val(&mut map, "lane", lane);
            push_opt(&mut map, "runId", run_id);
            push_val(&mut map, "step", step);
            push_val(&mut map, "attempt", attempt);
            push_val(&mut map, "success", success);
            push_opt(&mut map, "finalError", final_error);
            Some(Value::Object(map))
        }
        WatchEvent::BashExecutionUpdate { lane, id, delta } => {
            let mut map = tagged("bash_execution_update");
            push_val(&mut map, "lane", lane);
            push_opt(&mut map, "id", id);
            push_val(&mut map, "delta", delta);
            Some(Value::Object(map))
        }
        WatchEvent::ConfigUpdate {
            lane,
            property,
            value,
        } => {
            let mut map = tagged("config_update");
            push_val(&mut map, "lane", lane);
            push_val(&mut map, "property", property);
            push_val(&mut map, "value", value);
            Some(Value::Object(map))
        }
        _ => None,
    }
}

fn encode_summary_or_lifecycle(event: &WatchEvent) -> Value {
    match event {
        WatchEvent::SummarizationRetryScheduled {
            lane,
            attempt,
            max_attempts,
            delay_ms,
            error_message,
        } => {
            let mut map = tagged("summarization_retry_scheduled");
            push_val(&mut map, "lane", lane);
            push_val(&mut map, "attempt", attempt);
            push_val(&mut map, "maxAttempts", max_attempts);
            push_val(&mut map, "delayMs", delay_ms);
            push_val(&mut map, "errorMessage", error_message);
            Value::Object(map)
        }
        WatchEvent::SummarizationRetryAttemptStart {
            lane,
            source,
            reason,
        } => {
            let mut map = tagged("summarization_retry_attempt_start");
            push_val(&mut map, "lane", lane);
            push_val(&mut map, "source", source);
            push_opt(&mut map, "reason", reason);
            Value::Object(map)
        }
        WatchEvent::SummarizationRetryFinished { lane } => {
            let mut map = tagged("summarization_retry_finished");
            push_val(&mut map, "lane", lane);
            Value::Object(map)
        }
        WatchEvent::CompactionStart {
            lane,
            run_id,
            reason,
        } => {
            let mut map = tagged("compaction_start");
            push_val(&mut map, "lane", lane);
            push_opt(&mut map, "runId", run_id);
            push_val(&mut map, "reason", reason);
            Value::Object(map)
        }
        WatchEvent::CompactionEnd {
            lane,
            run_id,
            reason,
            status,
            error,
        } => {
            let mut map = tagged("compaction_end");
            push_val(&mut map, "lane", lane);
            push_opt(&mut map, "runId", run_id);
            push_val(&mut map, "reason", reason);
            push_val(&mut map, "status", status);
            push_opt(&mut map, "error", error);
            Value::Object(map)
        }
        WatchEvent::NavigationStart {
            lane,
            run_id,
            target_id,
            started_at,
        } => {
            let mut map = tagged("navigation_start");
            push_val(&mut map, "lane", lane);
            push_val(&mut map, "runId", run_id);
            push_val(&mut map, "targetId", target_id);
            push_val(&mut map, "startedAt", started_at);
            Value::Object(map)
        }
        WatchEvent::NavigationEnd {
            lane,
            run_id,
            status,
            error,
            from_tip_id,
            tip_id,
            ended_at,
        } => {
            let mut map = tagged("navigation_end");
            push_val(&mut map, "lane", lane);
            push_val(&mut map, "runId", run_id);
            push_val(&mut map, "status", status);
            push_opt(&mut map, "error", error);
            push_val(&mut map, "fromTipId", from_tip_id);
            push_val(&mut map, "tipId", tip_id);
            push_val(&mut map, "endedAt", ended_at);
            Value::Object(map)
        }
        WatchEvent::Activity { lane, active } => {
            let mut map = tagged("activity");
            push_val(&mut map, "lane", lane);
            push_val(&mut map, "active", active);
            Value::Object(map)
        }
        _ => Value::Null,
    }
}

impl JsonEncode for WatchEvent {
    fn to_json(&self) -> Value {
        encode_run_or_message(self)
            .or_else(|| encode_tool_or_session(self))
            .or_else(|| encode_retry_or_misc(self))
            .unwrap_or_else(|| encode_summary_or_lifecycle(self))
    }
}

fn decode_run_or_message(
    kind: &str,
    object: &JsonMap,
) -> Option<Result<WatchEvent, JsonDecodeError>> {
    let result = match kind {
        "run_start" => (|| {
            Ok(WatchEvent::RunStart {
                run_id: field_default(object, "runId")?,
                started_at: field_default(object, "startedAt")?,
                lane: field_default(object, "lane")?,
            })
        })(),
        "run_end" => (|| {
            Ok(WatchEvent::RunEnd {
                lane: field_default(object, "lane")?,
                run_id: field_default(object, "runId")?,
                status: field_default(object, "status")?,
                error: optional_field(object, "error")?,
                from_tip_id: optional_field(object, "fromTipId")?,
                tip_id: optional_field(object, "tipId")?,
                ended_at: field_default(object, "endedAt")?,
            })
        })(),
        "message_start" => (|| {
            Ok(WatchEvent::MessageStart {
                run_id: optional_field(object, "runId")?,
                lane: field_default(object, "lane")?,
                message: field_value(object, "message"),
            })
        })(),
        "message_update" => (|| {
            Ok(WatchEvent::MessageUpdate {
                run_id: optional_field(object, "runId")?,
                lane: field_default(object, "lane")?,
                frame: field_value(object, "frame"),
                usage: field_value(object, "usage"),
                message: optional_field(object, "message")?,
            })
        })(),
        "message_end" => (|| {
            Ok(WatchEvent::MessageEnd {
                run_id: optional_field(object, "runId")?,
                lane: field_default(object, "lane")?,
                message: field_value(object, "message"),
            })
        })(),
        _ => return None,
    };
    Some(result)
}

fn decode_tool_or_session(
    kind: &str,
    object: &JsonMap,
) -> Option<Result<WatchEvent, JsonDecodeError>> {
    let result = match kind {
        "tool_start" => (|| {
            Ok(WatchEvent::ToolStart {
                run_id: optional_field(object, "runId")?,
                lane: field_default(object, "lane")?,
                tool_call_id: field_default(object, "toolCallId")?,
                tool_name: field_default(object, "toolName")?,
                args: field_value(object, "args"),
            })
        })(),
        "tool_update" => (|| {
            Ok(WatchEvent::ToolUpdate {
                run_id: optional_field(object, "runId")?,
                lane: field_default(object, "lane")?,
                tool_call_id: field_default(object, "toolCallId")?,
                tool_name: field_default(object, "toolName")?,
                args: field_value(object, "args"),
                partial_result: field_value(object, "partialResult"),
            })
        })(),
        "tool_end" => (|| {
            Ok(WatchEvent::ToolEnd {
                run_id: optional_field(object, "runId")?,
                lane: field_default(object, "lane")?,
                tool_call_id: field_default(object, "toolCallId")?,
                tool_name: field_default(object, "toolName")?,
                result: field_value(object, "result"),
                is_error: field_default(object, "isError")?,
            })
        })(),
        "queue_update" => (|| {
            Ok(WatchEvent::QueueUpdate {
                lane: field_default(object, "lane")?,
                queues: field_default(object, "queues")?,
            })
        })(),
        "session_name" => (|| {
            Ok(WatchEvent::SessionName {
                lane: field_default(object, "lane")?,
                name: optional_field(object, "name")?,
            })
        })(),
        "session_info_changed" => (|| {
            Ok(WatchEvent::SessionInfoChanged {
                lane: field_default(object, "lane")?,
                name: optional_field(object, "name")?,
            })
        })(),
        "entry_added" => (|| {
            Ok(WatchEvent::EntryAdded {
                lane: field_default(object, "lane")?,
                entry: field_value(object, "entry"),
            })
        })(),
        "usage" => (|| {
            Ok(WatchEvent::Usage {
                lane: field_default(object, "lane")?,
                row: field_value(object, "row"),
                totals: field_value(object, "totals"),
            })
        })(),
        _ => return None,
    };
    Some(result)
}

fn decode_retry_or_misc(
    kind: &str,
    object: &JsonMap,
) -> Option<Result<WatchEvent, JsonDecodeError>> {
    let result = match kind {
        "retry_scheduled" => (|| {
            Ok(WatchEvent::RetryScheduled {
                lane: field_default(object, "lane")?,
                run_id: optional_field(object, "runId")?,
                step: field_default(object, "step")?,
                attempt: field_default(object, "attempt")?,
                max_attempts: field_default(object, "maxAttempts")?,
                delay_ms: field_default(object, "delayMs")?,
                not_before: field_default(object, "notBefore")?,
                error_message: field_default(object, "errorMessage")?,
            })
        })(),
        "retry_start" => (|| {
            Ok(WatchEvent::RetryStart {
                lane: field_default(object, "lane")?,
                run_id: optional_field(object, "runId")?,
                step: field_default(object, "step")?,
                attempt: field_default(object, "attempt")?,
            })
        })(),
        "retry_end" => (|| {
            Ok(WatchEvent::RetryEnd {
                lane: field_default(object, "lane")?,
                run_id: optional_field(object, "runId")?,
                step: field_default(object, "step")?,
                attempt: field_default(object, "attempt")?,
                success: field_default(object, "success")?,
                final_error: optional_field(object, "finalError")?,
            })
        })(),
        "bash_execution_update" => (|| {
            Ok(WatchEvent::BashExecutionUpdate {
                lane: field_default(object, "lane")?,
                id: optional_field(object, "id")?,
                delta: field_default(object, "delta")?,
            })
        })(),
        "config_update" => (|| {
            Ok(WatchEvent::ConfigUpdate {
                lane: field_default(object, "lane")?,
                property: field_default(object, "property")?,
                value: field_value(object, "value"),
            })
        })(),
        _ => return None,
    };
    Some(result)
}

fn decode_summary_or_lifecycle(
    kind: &str,
    object: &JsonMap,
) -> Result<WatchEvent, JsonDecodeError> {
    match kind {
        "summarization_retry_scheduled" => Ok(WatchEvent::SummarizationRetryScheduled {
            lane: field_default(object, "lane")?,
            attempt: field_default(object, "attempt")?,
            max_attempts: field_default(object, "maxAttempts")?,
            delay_ms: field_default(object, "delayMs")?,
            error_message: field_default(object, "errorMessage")?,
        }),
        "summarization_retry_attempt_start" => Ok(WatchEvent::SummarizationRetryAttemptStart {
            lane: field_default(object, "lane")?,
            source: field_default(object, "source")?,
            reason: optional_field(object, "reason")?,
        }),
        "summarization_retry_finished" => Ok(WatchEvent::SummarizationRetryFinished {
            lane: field_default(object, "lane")?,
        }),
        "compaction_start" => Ok(WatchEvent::CompactionStart {
            lane: field_default(object, "lane")?,
            run_id: optional_field(object, "runId")?,
            reason: field_default(object, "reason")?,
        }),
        "compaction_end" => Ok(WatchEvent::CompactionEnd {
            lane: field_default(object, "lane")?,
            run_id: optional_field(object, "runId")?,
            reason: field_default(object, "reason")?,
            status: field_default(object, "status")?,
            error: optional_field(object, "error")?,
        }),
        "navigation_start" => Ok(WatchEvent::NavigationStart {
            lane: field_default(object, "lane")?,
            run_id: field_default(object, "runId")?,
            target_id: optional_field(object, "targetId")?,
            started_at: field_default(object, "startedAt")?,
        }),
        "navigation_end" => Ok(WatchEvent::NavigationEnd {
            lane: field_default(object, "lane")?,
            run_id: field_default(object, "runId")?,
            status: field_default(object, "status")?,
            error: optional_field(object, "error")?,
            from_tip_id: optional_field(object, "fromTipId")?,
            tip_id: optional_field(object, "tipId")?,
            ended_at: field_default(object, "endedAt")?,
        }),
        "activity" => Ok(WatchEvent::Activity {
            lane: field_default(object, "lane")?,
            active: field_default(object, "active")?,
        }),
        other => Err(JsonDecodeError::new(format!(
            "unknown WatchEvent type '{other}'"
        ))),
    }
}

impl JsonDecode for WatchEvent {
    fn from_json(value: &Value) -> Result<Self, JsonDecodeError> {
        let object = expect_object(value)?;
        let kind = object
            .get("type")
            .and_then(Value::as_str)
            .ok_or_else(|| JsonDecodeError::new("missing or non-string WatchEvent type"))?;
        if let Some(decoded) = decode_run_or_message(kind, object) {
            return decoded;
        }
        if let Some(decoded) = decode_tool_or_session(kind, object) {
            return decoded;
        }
        if let Some(decoded) = decode_retry_or_misc(kind, object) {
            return decoded;
        }
        decode_summary_or_lifecycle(kind, object)
    }
}
