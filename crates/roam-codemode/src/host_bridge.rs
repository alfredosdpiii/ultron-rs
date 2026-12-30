//! Host-call bridge state and dispatch for a single QuickJS isolate.

use crate::discovery::{NamespaceCatalog, describe_namespace, search_catalog};
use crate::image::parse_image_input;
use crate::source::CodemodeSourceOptions;
use crate::types::{
    CodemodeCallRecord, CodemodeCallStatus, CodemodeError, CodemodeErrorKind, CodemodeExecutionResult,
    CodemodeHostBridge, CodemodeLimits, CodemodeOutputItem, CodemodeStoreWrites, CodemodeToolCallInput,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;
use tokio::runtime::Handle;
use tokio::sync::watch;
use wasmtime::StoreLimits;
use wasmtime_wasi::p1::WasiP1Ctx;

const OP_TOOL_CALL: &str = "tool_call";
const OP_DESCRIBE_NS: &str = "describe_namespace";
const OP_SEARCH_CATALOG: &str = "search_catalog";
const OP_OUTPUT_TEXT: &str = "output_text";
const OP_OUTPUT_IMAGE: &str = "output_image";
const OP_DONE: &str = "done";

#[derive(Deserialize)]
struct HostEnvelope {
    op: String,
    payload: Value,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct DonePayload {
    pub ok: bool,
    #[serde(default)]
    pub value: Value,
    #[serde(default)]
    pub has_value: bool,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub message: Option<String>,
    #[serde(default)]
    pub stack: Option<String>,
    #[serde(default)]
    pub writes: CodemodeStoreWrites,
}

pub(crate) struct IsolateState {
    pub wasi: WasiP1Ctx,
    pub store_limits: StoreLimits,
    pub bridge: Arc<dyn CodemodeHostBridge>,
    pub rt_handle: Handle,
    pub cancel: watch::Receiver<bool>,
    pub cancel_flag: Arc<AtomicBool>,
    pub timed_out_flag: Arc<AtomicBool>,
    pub catalog: NamespaceCatalog,
    pub session_id: String,
    pub turn_id: String,
    pub limits: CodemodeLimits,
    pub output: Vec<CodemodeOutputItem>,
    pub output_bytes: usize,
    pub calls: Vec<CodemodeCallRecord>,
    pub dispatched_call_ids: HashSet<String>,
    pub next_call_seq: u64,
    pub done: Option<DonePayload>,
}

impl IsolateState {
    pub(crate) fn is_stopped(&self) -> bool {
        self.cancel_flag.load(Ordering::Acquire) || *self.cancel.borrow()
    }

    pub(crate) fn handle_host_json(&mut self, raw: &str) -> String {
        let Ok(env) = serde_json::from_str::<HostEnvelope>(raw) else {
            return json!({ "ok": false, "kind": "sandbox", "error": "malformed host call envelope" }).to_string();
        };
        let reply = match env.op.as_str() {
            OP_TOOL_CALL => self.handle_tool_call(&env.payload),
            OP_DESCRIBE_NS => self.handle_describe_namespace(&env.payload),
            OP_SEARCH_CATALOG => self.handle_search_catalog(&env.payload),
            OP_OUTPUT_TEXT => self.handle_output_text(&env.payload),
            OP_OUTPUT_IMAGE => self.handle_output_image(&env.payload),
            OP_DONE => self.handle_done(env.payload),
            other => json!({ "ok": false, "kind": "sandbox", "error": format!("unknown host op `{other}`") }),
        };
        reply.to_string()
    }

    fn handle_tool_call(&mut self, payload: &Value) -> Value {
        if self.is_stopped() {
            return json!({ "ok": false, "kind": "aborted", "error": "execution cancelled; tool dispatch refused" });
        }
        let Some(tool_name) = payload.get("name").and_then(Value::as_str) else {
            return json!({ "ok": false, "kind": "script", "error": "missing tool name" });
        };
        let omitted = payload.get("omitted").and_then(Value::as_bool).unwrap_or(false);
        let argument = (!omitted).then(|| payload.get("argument").cloned().unwrap_or(Value::Null));

        self.next_call_seq += 1;
        let call_id = format!("{}:{}:cm-{}", self.session_id, self.turn_id, self.next_call_seq);
        if !self.dispatched_call_ids.insert(call_id.clone()) {
            return json!({ "ok": false, "kind": "sandbox", "error": "duplicate call_id blocked" });
        }

        let input = CodemodeToolCallInput {
            call_id: call_id.clone(),
            session_id: self.session_id.clone(),
            turn_id: self.turn_id.clone(),
            tool_name: tool_name.to_owned(),
            argument,
        };
        let started = Instant::now();
        let bridge = Arc::clone(&self.bridge);
        let cancel = self.cancel.clone();
        let reply = self
            .rt_handle
            .block_on(async move { bridge.invoke(input, cancel).await });
        let duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);

        if let Some(handle) = &reply.output_handle {
            self.output
                .push(CodemodeOutputItem::OutputHandle { handle: handle.clone() });
        }
        self.calls.push(CodemodeCallRecord {
            call_id,
            name: tool_name.to_owned(),
            status: reply.status,
            duration_ms,
            nested_status: reply.nested_status.clone(),
            output_handle: reply.output_handle.clone(),
        });

        match reply.status {
            CodemodeCallStatus::Ok => json!({
                "ok": true,
                "value": reply.value.unwrap_or(Value::Null),
                "outputHandle": reply.output_handle,
            }),
            CodemodeCallStatus::Error => json!({
                "ok": false,
                "kind": "tool",
                "error": reply.error_message.unwrap_or_else(|| "tool call failed".to_owned()),
            }),
            CodemodeCallStatus::Cancelled => json!({
                "ok": false,
                "kind": "aborted",
                "error": reply.error_message.unwrap_or_else(|| "tool call cancelled".to_owned()),
            }),
        }
    }

    fn handle_describe_namespace(&self, payload: &Value) -> Value {
        let ns = payload.get("namespace").and_then(Value::as_str).unwrap_or("");
        let decl = describe_namespace(&self.catalog, ns)
            .unwrap_or_else(|| format!("// namespace: {ns}\n// (no registered tools)"));
        json!({ "ok": true, "value": decl })
    }

    fn handle_search_catalog(&self, payload: &Value) -> Value {
        let query = payload.get("query").and_then(Value::as_str).unwrap_or("");
        let ns = payload.get("namespace").and_then(Value::as_str);
        let limit = payload
            .get("limit")
            .and_then(Value::as_u64)
            .and_then(|n| usize::try_from(n).ok())
            .unwrap_or(10)
            .min(100);
        json!({ "ok": true, "value": search_catalog(&self.catalog, query, ns, limit) })
    }

    fn check_output_budget(&mut self, added_bytes: usize) -> bool {
        if self.output.len() >= self.limits.max_output_items
            || self.output_bytes.saturating_add(added_bytes) > self.limits.max_output_bytes
        {
            return false;
        }
        self.output_bytes = self.output_bytes.saturating_add(added_bytes);
        true
    }

    fn handle_output_text(&mut self, payload: &Value) -> Value {
        let text = payload.get("text").and_then(Value::as_str).unwrap_or("").to_owned();
        let console = payload.get("console").and_then(Value::as_bool).unwrap_or(false);
        if !self.check_output_budget(text.len()) {
            return json!({ "ok": false, "kind": "sandbox", "error": "codemode output limit exceeded" });
        }
        self.output.push(CodemodeOutputItem::Text { text, console });
        json!({ "ok": true })
    }

    fn handle_output_image(&mut self, payload: &Value) -> Value {
        let Some(input) = payload.get("input") else {
            return json!({ "ok": false, "kind": "script", "error": "image() requires an argument" });
        };
        let parsed = match parse_image_input(input, self.limits.max_image_edge_px) {
            Ok(p) => p,
            Err(msg) => return json!({ "ok": false, "kind": "script", "error": msg }),
        };
        if !self.check_output_budget(parsed.data.len()) {
            return json!({ "ok": false, "kind": "sandbox", "error": "codemode output limit exceeded" });
        }
        self.output.push(CodemodeOutputItem::Image {
            data: parsed.data,
            mime_type: parsed.mime_type,
            fit: parsed.fit,
        });
        json!({ "ok": true })
    }

    fn handle_done(&mut self, payload: Value) -> Value {
        if let Ok(parsed) = serde_json::from_value::<DonePayload>(payload) {
            self.done = Some(parsed);
        }
        json!({ "ok": true })
    }

    pub(crate) fn classify_error_message(&self, msg: &str, default_name: &str) -> CodemodeError {
        if msg.contains("out of memory") || msg.contains("memory minimum") {
            return CodemodeError {
                kind: CodemodeErrorKind::MemoryLimitExceeded,
                name: Some("MemoryLimitExceeded".to_owned()),
                message: msg.to_owned(),
                stack: None,
            };
        }
        if msg.contains("interrupted") || msg.contains("execution cancelled") {
            return if self.timed_out_flag.load(Ordering::Acquire) {
                CodemodeError {
                    kind: CodemodeErrorKind::Timeout,
                    name: Some("TimeoutError".to_owned()),
                    message: format!(
                        "codemode wall-clock deadline ({} ms) exceeded",
                        self.limits.wall_clock_ms
                    ),
                    stack: None,
                }
            } else {
                CodemodeError {
                    kind: CodemodeErrorKind::Aborted,
                    name: Some("AbortError".to_owned()),
                    message: "codemode execution cancelled".to_owned(),
                    stack: None,
                }
            };
        }
        CodemodeError {
            kind: CodemodeErrorKind::Script,
            name: Some(default_name.to_owned()),
            message: msg.to_owned(),
            stack: None,
        }
    }

    pub(crate) fn into_execution_result(
        self,
        parsed_options: CodemodeSourceOptions,
        fuel_consumed: u64,
        elapsed_ms: u64,
    ) -> CodemodeExecutionResult {
        let Some(done) = self.done.as_ref() else {
            return self.error_result(
                CodemodeError {
                    kind: CodemodeErrorKind::Sandbox,
                    name: Some("SandboxError".to_owned()),
                    message: "codemode script settled without completion signal".to_owned(),
                    stack: None,
                },
                parsed_options,
                fuel_consumed,
                elapsed_ms,
            );
        };
        if done.ok {
            return CodemodeExecutionResult {
                ok: true,
                value: done.has_value.then(|| done.value.clone()),
                error: None,
                output: self.output,
                calls: self.calls,
                store_writes: done.writes.clone(),
                parsed_options,
                fuel_consumed,
                elapsed_ms,
            };
        }
        let msg = done.message.as_deref().unwrap_or("script error");
        let mut cerr = self.classify_error_message(msg, done.name.as_deref().unwrap_or("Error"));
        cerr.stack.clone_from(&done.stack);
        self.error_result(cerr, parsed_options, fuel_consumed, elapsed_ms)
    }

    pub(crate) fn error_result(
        &self,
        error: CodemodeError,
        parsed_options: CodemodeSourceOptions,
        fuel_consumed: u64,
        elapsed_ms: u64,
    ) -> CodemodeExecutionResult {
        CodemodeExecutionResult {
            ok: false,
            value: None,
            error: Some(error),
            output: self.output.clone(),
            calls: self.calls.clone(),
            store_writes: CodemodeStoreWrites::default(),
            parsed_options,
            fuel_consumed,
            elapsed_ms,
        }
    }
}
