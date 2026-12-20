//! The vocabulary of the harness operation journal of a run on lane `main`: the lane
//! configuration ([`ensure_lane`]), the default run settings, the assistant frame encoder, and the
//! journal itself ([`Run`]).

use crate::ns::{BRANCH_TIP, LANE_CONFIG, LANE_STATE};
use crate::session::Session;
use crate::state::Write;
use ultron_json::{JsonMap as Map, JsonValue as Value, json_object};

mod at;
mod journal;
pub mod summary;

/// The root lane of a session: the lane every prompted run journals on.
pub const MAIN_LANE: &str = "main";

pub use at::OpAt;
pub use journal::{OpenCompaction, Run};

/// A generation's default `streamOptions`.
pub fn stream_options() -> Value {
    json_object!("timeoutMs" => 300_000, "maxRetryDelayMs" => 60_000)
}

/// The default `retryPolicy` of a generation (4 attempts from 2000 ms).
fn retry_policy() -> Value {
    json_object!("maxAttempts" => 4, "baseDelayMs" => 2_000, "maxAgentDelayMs" => 60_000)
}

/// `LaneConfiguration`.
pub fn lane_config(provider: &str, model_id: &str, thinking_level: &str, tools: &[&str]) -> Value {
    let tool_values: Vec<Value> = tools.iter().map(|t| Value::from(*t)).collect();
    json_object!(
        "model" => json_object!("provider" => provider, "modelId" => model_id),
        "thinkingLevel" => thinking_level,
        "activeToolNames" => Value::Array(tool_values),
    )
}

/// The default `RunSettings` (compaction on, reserve 16384, keep 20000; parallel tools).
pub fn default_settings() -> Value {
    let compaction = json_object!(
        "enabled" => true,
        "reserveTokens" => 16_384,
        "keepRecentTokens" => 20_000,
    );
    json_object!(
        "compaction" => compaction,
        "steeringMode" => config::keys::QUEUE_DEFAULT,
        "followUpMode" => config::keys::QUEUE_DEFAULT,
        "toolExecution" => "parallel",
    )
}

fn idle_lane() -> Value {
    json_object!(
        "currentOperationId" => Value::Null,
        "lastOperationId" => Value::Null,
        "inbox" => Value::Array(Vec::new()),
    )
}

/// Prepare lane `main` for a run and return the configuration it runs with.
pub fn ensure_lane(session: &mut Session, wanted: &Value) -> Result<Value, String> {
    let stored = session.value(LANE_CONFIG, MAIN_LANE).cloned();
    let has_tip = session.branch_tip(MAIN_LANE).is_some();
    match stored {
        None => {
            let mut writes = Vec::new();
            if !has_tip {
                writes.push(Write::set(BRANCH_TIP, MAIN_LANE, Value::Null));
            }
            writes.push(Write::set(LANE_CONFIG, MAIN_LANE, wanted.clone()));
            writes.push(Write::set(LANE_STATE, MAIN_LANE, idle_lane()));
            session.commit(&writes)?;
            Ok(wanted.clone())
        }
        Some(stored) => {
            let mut config = stored.clone();
            if let Some(obj) = config.as_object_mut() {
                let tools = wanted
                    .get("activeToolNames")
                    .cloned()
                    .unwrap_or(Value::Null);
                obj.insert("activeToolNames".into(), tools);
            }
            if config != stored {
                session.commit(&[Write::set(LANE_CONFIG, MAIN_LANE, config.clone())])?;
            }
            Ok(config)
        }
    }
}

/// `AssistantMessageFrameEncoder` for snapshot events.
#[derive(Default)]
pub struct FrameEncoder {
    started: bool,
}

fn clone_start(partial: &Value) -> Value {
    let mut out = Map::new();
    out.insert("role".into(), "assistant".into());
    out.insert("content".into(), Value::Array(Vec::new()));
    for key in [
        "api",
        "provider",
        "model",
        "responseModel",
        "responseId",
        "providerThinkingLevel",
        "diagnostics",
    ] {
        if let Some(v) = partial.get(key) {
            out.insert(key.into(), v.clone());
        }
    }
    out.insert("usage".into(), partial.get("usage").cloned().unwrap_or(Value::Null));
    out.insert("stopReason".into(), "pending".into());
    out.insert(
        "timestamp".into(),
        partial.get("timestamp").cloned().unwrap_or(Value::Null),
    );
    Value::Object(out)
}

fn pick(source: &Value, keys: &[&str]) -> Map {
    let mut out = Map::new();
    for key in keys {
        if let Some(v) = source.get(key) {
            out.insert((*key).into(), v.clone());
        }
    }
    out
}

fn build_frame(kind: &str, index: &Value, rest: Map) -> Option<Value> {
    let mut out = Map::new();
    out.insert("type".into(), kind.into());
    out.insert("contentIndex".into(), index.clone());
    for (key, value) in rest {
        out.insert(key, value);
    }
    Some(Value::Object(out))
}

const TOOL_CALL_START_KEYS: &[&str] = &[
    "type",
    "id",
    "name",
    "arguments",
    "thoughtSignature",
    "namespace",
];

fn encode_start_or_end(kind: &str, event: &Value, index: &Value, block: &Value) -> Option<Value> {
    let one = |key: &str, value: Value| -> Map { [(key.to_string(), value)].into_iter().collect() };
    let content = event.get("content").cloned().unwrap_or(Value::Null);
    match kind {
        "text_start" => build_frame(
            "text_start",
            index,
            one(
                "content",
                Value::Object(pick(block, &["type", "text", "textSignature"])),
            ),
        ),
        "thinking_start" => build_frame(
            "thinking_start",
            index,
            one(
                "content",
                Value::Object(pick(
                    block,
                    &["type", "thinking", "thinkingSignature", "redacted"],
                )),
            ),
        ),
        "text_end" => {
            let mut rest = one("content", content);
            for (k, v) in pick(block, &["textSignature"]) {
                rest.insert(k, v);
            }
            build_frame("text_end", index, rest)
        }
        "thinking_end" => {
            let mut rest = one("content", content);
            for (k, v) in pick(block, &["thinkingSignature", "redacted"]) {
                rest.insert(k, v);
            }
            build_frame("thinking_end", index, rest)
        }
        "toolcall_start" => build_frame(
            "toolcall_start",
            index,
            one("toolCall", Value::Object(pick(block, TOOL_CALL_START_KEYS))),
        ),
        "toolcall_end" => build_frame(
            "toolcall_end",
            index,
            pick(
                event.get("toolCall").unwrap_or(&Value::Null),
                &["id", "name", "arguments", "thoughtSignature", "namespace"],
            ),
        ),
        _ => None,
    }
}

impl FrameEncoder {
    pub fn encode(&mut self, event: &Value) -> Option<Value> {
        let kind = event.get("type").and_then(Value::as_str)?;
        if kind == "start" {
            self.started = true;
            let partial = clone_start(event.get("partial").unwrap_or(&Value::Null));
            return Some(json_object!("type" => "start", "partial" => partial));
        }
        if !self.started {
            return None;
        }
        let index = event.get("contentIndex").cloned().unwrap_or(Value::Null);
        if matches!(kind, "text_delta" | "thinking_delta" | "toolcall_delta") {
            let delta = event.get("delta").and_then(Value::as_str).unwrap_or("");
            if delta.is_empty() && kind == "toolcall_delta" {
                return None;
            }
            return build_frame(
                kind,
                &index,
                [("delta".to_string(), delta.into())].into_iter().collect(),
            );
        }
        let idx = index.as_u64().unwrap_or(0) as usize;
        let block = event
            .get("partial")
            .and_then(|p| p.get("content"))
            .and_then(|c| c.get_index(idx))
            .unwrap_or(&Value::Null);
        encode_start_or_end(kind, event, &index, block)
    }
}
