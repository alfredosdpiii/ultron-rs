//! Unified `ToolDispatcher` / `ToolRegistry` (`thingTools`) port for `TurnDriver`,
//! `PR-27` (JS `codemode`), and `PR-28` (Python RLM).
//!
//! Enforces JSON Schema validation, live per-call reauthorization, idempotent deduplication
//! by `call_id`, deadline enforcement, large-output ref spilling, and one terminal result per
//! accepted call.

use super::storage::RoamSessionStorage;
use super::types::{DEFAULT_LARGE_OUTPUT_THRESHOLD_BYTES, DEFAULT_TOOL_TIMEOUT_MS, ToolCallOutcome, TurnError};
use crate::things_admin::ShareRole;
use roam_core::ports::session_storage::{SessionStoragePort, StorageWriteOp, ns};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashSet};
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};
use tokio::sync::watch;

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionAccessContext {
    pub person_id: String,
    pub role: ShareRole,
    pub work_lease_id: String,
    pub epoch: u64,
    #[serde(default)]
    pub revoked_tools: HashSet<String>,
    #[serde(default)]
    pub work_revoked: bool,
}

impl Default for SessionAccessContext {
    fn default() -> Self {
        Self {
            person_id: "owner".to_owned(),
            role: ShareRole::Editor,
            work_lease_id: "work-default".to_owned(),
            epoch: 1,
            revoked_tools: HashSet::new(),
            work_revoked: false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolDefinition {
    pub name: String,
    pub namespace: String,
    pub description: String,
    pub input_schema: Value,
    pub required_role: ShareRole,
    pub has_external_side_effect: bool,
    pub default_timeout_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolCallRequest {
    pub call_id: String,
    pub turn_id: String,
    pub session_id: String,
    pub tool_name: String,
    pub arguments: Value,
    pub caller_access: SessionAccessContext,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deadline_ms: Option<u64>,
}

/// Live per-call authorizer checked immediately before every tool execution.
pub trait ToolAccessAuthorizer: Send + Sync {
    fn authorize(&self, def: &ToolDefinition, req: &ToolCallRequest) -> Result<(), String>;
}

/// Default live authorizer checking role rank, work-lease revocation, and per-tool revocation.
#[derive(Debug, Default)]
pub struct DefaultToolAuthorizer {
    revoked_leases: RwLock<HashSet<String>>,
    revoked_tools: RwLock<HashSet<String>>,
    role_overrides: RwLock<BTreeMap<String, ShareRole>>,
}

impl DefaultToolAuthorizer {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn revoke_work_lease(&self, lease_id: impl Into<String>) {
        if let Ok(mut guard) = self.revoked_leases.write() {
            guard.insert(lease_id.into());
        }
    }

    pub fn revoke_tool(&self, tool_name: impl Into<String>) {
        if let Ok(mut guard) = self.revoked_tools.write() {
            guard.insert(tool_name.into());
        }
    }

    pub fn restore_tool(&self, tool_name: &str) {
        if let Ok(mut guard) = self.revoked_tools.write() {
            guard.remove(tool_name);
        }
    }

    pub fn set_person_role(&self, person_id: impl Into<String>, role: ShareRole) {
        if let Ok(mut guard) = self.role_overrides.write() {
            guard.insert(person_id.into(), role);
        }
    }
}

fn role_rank(role: ShareRole) -> u8 {
    match role {
        ShareRole::None => 0,
        ShareRole::Viewer => 1,
        ShareRole::Editor => 2,
        ShareRole::Admin => 3,
    }
}

impl ToolAccessAuthorizer for DefaultToolAuthorizer {
    fn authorize(&self, def: &ToolDefinition, req: &ToolCallRequest) -> Result<(), String> {
        if req.caller_access.work_revoked {
            return Err("work lease has been revoked".to_owned());
        }
        if let Ok(leases) = self.revoked_leases.read()
            && leases.contains(&req.caller_access.work_lease_id)
        {
            return Err(format!("work lease `{}` is revoked", req.caller_access.work_lease_id));
        }
        if req.caller_access.revoked_tools.contains(&def.name) {
            return Err(format!("tool `{}` is revoked in caller session", def.name));
        }
        if let Ok(tools) = self.revoked_tools.read()
            && tools.contains(&def.name)
        {
            return Err(format!("tool `{}` is disabled by live policy", def.name));
        }
        let effective_role = self
            .role_overrides
            .read()
            .ok()
            .and_then(|map| map.get(&req.caller_access.person_id).copied())
            .unwrap_or(req.caller_access.role);
        if role_rank(effective_role) < role_rank(def.required_role) {
            return Err(format!(
                "tool `{}` requires role {:?}, caller has {:?}",
                def.name, def.required_role, effective_role
            ));
        }
        Ok(())
    }
}

/// Async handler executed by `ThingToolRegistry` once validation and authorization succeed.
pub trait ToolHandler: Send + Sync {
    fn execute(&self, req: ToolCallRequest, cancel: watch::Receiver<bool>)
    -> BoxFuture<'static, Result<Value, String>>;
}

/// Function-backed `ToolHandler` for ergonomic registration by plugins, `codemode`, and RLM.
pub struct FnToolHandler<F>(F);

impl<F> FnToolHandler<F>
where
    F: Fn(ToolCallRequest, watch::Receiver<bool>) -> BoxFuture<'static, Result<Value, String>> + Send + Sync + 'static,
{
    pub fn new(f: F) -> Self {
        Self(f)
    }
}

impl<F> ToolHandler for FnToolHandler<F>
where
    F: Fn(ToolCallRequest, watch::Receiver<bool>) -> BoxFuture<'static, Result<Value, String>> + Send + Sync + 'static,
{
    fn execute(
        &self,
        req: ToolCallRequest,
        cancel: watch::Receiver<bool>,
    ) -> BoxFuture<'static, Result<Value, String>> {
        (self.0)(req, cancel)
    }
}

/// Unified `ToolDispatcher` port consumed by `TurnDriver`, `PR-27` (JS `codemode`), and `PR-28` (Python RLM).
pub trait ToolDispatcher: Send + Sync {
    fn register(&self, def: ToolDefinition, handler: Arc<dyn ToolHandler>) -> Result<(), TurnError>;
    fn definitions(&self) -> Vec<ToolDefinition>;
    fn definition(&self, name: &str) -> Option<ToolDefinition>;
    fn dispatch<'a>(
        &'a self,
        storage: &'a RoamSessionStorage,
        req: ToolCallRequest,
        cancel: watch::Receiver<bool>,
    ) -> BoxFuture<'a, ToolCallOutcome>;
}

struct RegisteredTool {
    def: ToolDefinition,
    handler: Arc<dyn ToolHandler>,
}

/// Concrete `thingTools` registry implementing `ToolDispatcher`.
pub struct ThingToolRegistry {
    tools: RwLock<BTreeMap<String, RegisteredTool>>,
    authorizer: Arc<dyn ToolAccessAuthorizer>,
    large_output_threshold_bytes: usize,
}

impl ThingToolRegistry {
    pub fn new(authorizer: Arc<dyn ToolAccessAuthorizer>) -> Self {
        Self {
            tools: RwLock::new(BTreeMap::new()),
            authorizer,
            large_output_threshold_bytes: DEFAULT_LARGE_OUTPUT_THRESHOLD_BYTES,
        }
    }

    pub fn with_large_output_threshold(mut self, bytes: usize) -> Self {
        self.large_output_threshold_bytes = bytes.max(64);
        self
    }

    /// Registers built-in fixture/workspace tools so `B/harness` and tests have working tools out of the box.
    pub fn register_default_builtin_tools(&self) -> Result<(), TurnError> {
        self.register(
            ToolDefinition {
                name: "pi__things__echo".to_owned(),
                namespace: "thingTools".to_owned(),
                description: "Echoes a message payload for deterministic verification".to_owned(),
                input_schema: json!({
                    "type": "object",
                    "required": ["message"],
                    "properties": {
                        "message": { "type": "string" },
                        "delayMs": { "type": "integer" }
                    },
                    "additionalProperties": false
                }),
                required_role: ShareRole::Viewer,
                has_external_side_effect: false,
                default_timeout_ms: DEFAULT_TOOL_TIMEOUT_MS,
            },
            Arc::new(FnToolHandler::new(|req, mut cancel| {
                Box::pin(async move {
                    let delay_ms = req.arguments.get("delayMs").and_then(Value::as_u64).unwrap_or(0);
                    if delay_ms > 0 {
                        tokio::select! {
                            _ = tokio::time::sleep(Duration::from_millis(delay_ms)) => {}
                            _ = cancel.changed() => {
                                return Err("cancelled while waiting".to_owned());
                            }
                        }
                    }
                    let msg = req.arguments.get("message").and_then(Value::as_str).unwrap_or("");
                    Ok(json!({ "echoed": msg, "callId": req.call_id }))
                })
            })),
        )?;

        self.register(
            ToolDefinition {
                name: "pi__things__write_note".to_owned(),
                namespace: "thingTools".to_owned(),
                description: "Writes an external note side effect (marks AmbiguousSideEffect if cancelled mid-flight)"
                    .to_owned(),
                input_schema: json!({
                    "type": "object",
                    "required": ["title", "body"],
                    "properties": {
                        "title": { "type": "string" },
                        "body": { "type": "string" },
                        "delayMs": { "type": "integer" }
                    },
                    "additionalProperties": false
                }),
                required_role: ShareRole::Editor,
                has_external_side_effect: true,
                default_timeout_ms: DEFAULT_TOOL_TIMEOUT_MS,
            },
            Arc::new(FnToolHandler::new(|req, mut cancel| {
                Box::pin(async move {
                    let delay_ms = req.arguments.get("delayMs").and_then(Value::as_u64).unwrap_or(0);
                    if delay_ms > 0 {
                        tokio::select! {
                            _ = tokio::time::sleep(Duration::from_millis(delay_ms)) => {}
                            _ = cancel.changed() => {
                                return Err("cancelled mid external effect".to_owned());
                            }
                        }
                    }
                    Ok(json!({
                        "written": true,
                        "title": req.arguments.get("title").cloned().unwrap_or(Value::Null),
                        "callId": req.call_id,
                    }))
                })
            })),
        )?;

        Ok(())
    }

    fn persist_terminal_outcome(
        storage: &RoamSessionStorage,
        call_id: &str,
        outcome: &ToolCallOutcome,
    ) -> Result<(), TurnError> {
        // Single-terminal-result-per-accepted-call guard: if a terminal outcome already exists
        // in Durable storage, never overwrite or append a second one.
        if storage
            .value(ns::OP_RESULT, call_id)
            .map_err(|e| TurnError::Storage(e.to_string()))?
            .is_some()
        {
            return Ok(());
        }
        let outcome_val = serde_json::to_value(outcome).map_err(|e| TurnError::Storage(e.to_string()))?;
        storage
            .commit(&[
                StorageWriteOp::set_value(ns::OP_RESULT, call_id, outcome_val),
                StorageWriteOp::set_value(ns::OP_STATE, call_id, Value::String(outcome.status_label().to_owned())),
            ])
            .map_err(|e| TurnError::Storage(e.to_string()))?;
        Ok(())
    }

    fn finalize_outcome(storage: &RoamSessionStorage, call_id: &str, outcome: ToolCallOutcome) -> ToolCallOutcome {
        match Self::persist_terminal_outcome(storage, call_id, &outcome) {
            Ok(()) => outcome,
            Err(err) => ToolCallOutcome::Failed {
                error: format!("failed to persist terminal tool outcome: {err}"),
            },
        }
    }
}

/// Validates JSON arguments against a JSON Schema subset (`type`, `required`, `properties`, `enum`, `additionalProperties`).
pub fn validate_json_schema(schema: &Value, args: &Value) -> Vec<String> {
    let mut errors = Vec::new();
    validate_value_against_schema(schema, args, "$", &mut errors);
    errors
}

fn validate_value_against_schema(schema: &Value, value: &Value, path: &str, errors: &mut Vec<String>) {
    let Some(obj) = schema.as_object() else {
        return;
    };
    if let Some(expected_type) = obj.get("type").and_then(Value::as_str) {
        let type_ok = match expected_type {
            "object" => value.is_object(),
            "array" => value.is_array(),
            "string" => value.is_string(),
            "boolean" => value.is_boolean(),
            "integer" => value.as_i64().is_some() || value.as_u64().is_some(),
            "number" => value.is_number(),
            "null" => value.is_null(),
            _ => true,
        };
        if !type_ok {
            errors.push(format!("{path}: expected type `{expected_type}`"));
            return;
        }
    }
    if let Some(enum_vals) = obj.get("enum").and_then(Value::as_array)
        && !enum_vals.iter().any(|candidate| candidate == value)
    {
        errors.push(format!("{path}: value is not in allowed enum set"));
    }
    if let Some(map) = value.as_object() {
        if let Some(req_fields) = obj.get("required").and_then(Value::as_array) {
            for field in req_fields.iter().filter_map(Value::as_str) {
                if !map.contains_key(field) {
                    errors.push(format!("{path}.{field}: missing required property"));
                }
            }
        }
        let props = obj.get("properties").and_then(Value::as_object);
        let disallow_additional = obj.get("additionalProperties").and_then(Value::as_bool) == Some(false);
        for (k, v) in map {
            if let Some(prop_schema) = props.and_then(|p| p.get(k)) {
                validate_value_against_schema(prop_schema, v, &format!("{path}.{k}"), errors);
            } else if disallow_additional {
                errors.push(format!("{path}.{k}: additional property not allowed"));
            }
        }
    }
}

impl ToolDispatcher for ThingToolRegistry {
    fn register(&self, def: ToolDefinition, handler: Arc<dyn ToolHandler>) -> Result<(), TurnError> {
        if def.name.trim().is_empty() {
            return Err(TurnError::InvalidRequest("tool name cannot be empty".to_owned()));
        }
        let mut guard = self
            .tools
            .write()
            .map_err(|_| TurnError::Storage("tool registry lock poisoned".to_owned()))?;
        guard.insert(def.name.clone(), RegisteredTool { def, handler });
        Ok(())
    }

    fn definitions(&self) -> Vec<ToolDefinition> {
        self.tools
            .read()
            .map_or_default(|guard| guard.values().map(|t| t.def.clone()).collect())
    }

    fn definition(&self, name: &str) -> Option<ToolDefinition> {
        self.tools
            .read()
            .ok()
            .and_then(|guard| guard.get(name).map(|t| t.def.clone()))
    }

    fn dispatch<'a>(
        &'a self,
        storage: &'a RoamSessionStorage,
        req: ToolCallRequest,
        mut cancel: watch::Receiver<bool>,
    ) -> BoxFuture<'a, ToolCallOutcome> {
        Box::pin(async move {
            // 1. Idempotent deduplication by `call_id`: if a terminal outcome is already recorded,
            //    return it immediately without re-executing the tool handler.
            if let Ok(Some(existing)) = storage.value(ns::OP_RESULT, &req.call_id)
                && let Ok(outcome) = serde_json::from_value::<ToolCallOutcome>(existing)
            {
                return outcome;
            }

            // 2. Crash recovery check: if `call_id` was previously accepted without a terminal
            //    outcome, never re-execute its external effect — mark `AmbiguousSideEffect`.
            if let Ok(Some(state_val)) = storage.value(ns::OP_STATE, &req.call_id)
                && state_val.as_str() == Some("accepted")
            {
                let outcome = ToolCallOutcome::AmbiguousSideEffect {
                    call_id: req.call_id.clone(),
                    reason: "call was accepted in a prior worker epoch without a terminal result".to_owned(),
                };
                return Self::finalize_outcome(storage, &req.call_id, outcome);
            }

            let found = self.tools.read().ok().and_then(|guard| {
                guard
                    .get(&req.tool_name)
                    .map(|t| (t.def.clone(), Arc::clone(&t.handler)))
            });
            let Some((def, handler)) = found else {
                let outcome = ToolCallOutcome::Failed {
                    error: format!("unknown tool `{}`", req.tool_name),
                };
                return Self::finalize_outcome(storage, &req.call_id, outcome);
            };

            let validation_errors = validate_json_schema(&def.input_schema, &req.arguments);
            if !validation_errors.is_empty() {
                let outcome = ToolCallOutcome::ValidationFailed {
                    errors: validation_errors,
                };
                return Self::finalize_outcome(storage, &req.call_id, outcome);
            }

            // 5. Live per-call reauthorization against current `SessionAccess` / `Work`.
            if let Err(reason) = self.authorizer.authorize(&def, &req) {
                let outcome = ToolCallOutcome::Denied { reason };
                return Self::finalize_outcome(storage, &req.call_id, outcome);
            }

            // 6. Check cancellation before accepting external side effect.
            if *cancel.borrow() {
                let outcome = ToolCallOutcome::Cancelled {
                    reason: "turn cancelled before tool execution".to_owned(),
                };
                return Self::finalize_outcome(storage, &req.call_id, outcome);
            }

            // 7. Record accepted state in Durable storage BEFORE executing handler so a crash
            //    mid-tool can always be detected on reopen as `AmbiguousSideEffect`.
            let accept_res = storage.commit(&[
                StorageWriteOp::set_value(ns::OP_STATE, &req.call_id, Value::String("accepted".to_owned())),
                StorageWriteOp::set_value(
                    ns::OP_META,
                    &req.call_id,
                    json!({
                        "turnId": req.turn_id,
                        "toolName": req.tool_name,
                        "hasExternalSideEffect": def.has_external_side_effect,
                        "epoch": storage.epoch(),
                    }),
                ),
            ]);
            if let Err(err) = accept_res {
                return ToolCallOutcome::Failed {
                    error: format!("failed to persist accepted call state: {err}"),
                };
            }

            let timeout_ms = req.deadline_ms.unwrap_or(def.default_timeout_ms).max(1);
            let started = Instant::now();
            let exec_fut = handler.execute(req.clone(), cancel.clone());
            let timed = tokio::time::timeout(Duration::from_millis(timeout_ms), exec_fut);

            let outcome = tokio::select! {
                res = timed => match res {
                    Ok(Ok(output)) => {
                        let duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
                        let serialized = serde_json::to_vec(&output).unwrap_or_default();
                        if serialized.len() > self.large_output_threshold_bytes {
                            match storage.spill_large_output(&serialized, "application/json") {
                                Ok(output_ref) => ToolCallOutcome::Succeeded {
                                    output: json!({
                                        "spilled": true,
                                        "digest": output_ref.digest,
                                        "byteLen": output_ref.byte_len,
                                        "preview": output_ref.preview,
                                    }),
                                    output_ref: Some(output_ref),
                                    duration_ms,
                                },
                                Err(err) => ToolCallOutcome::Failed {
                                    error: format!("failed to spill large output ref: {err}"),
                                },
                            }
                        } else {
                            ToolCallOutcome::Succeeded {
                                output,
                                output_ref: None,
                                duration_ms,
                            }
                        }
                    }
                    Ok(Err(error)) => {
                        if *cancel.borrow() {
                            if def.has_external_side_effect {
                                ToolCallOutcome::AmbiguousSideEffect {
                                    call_id: req.call_id.clone(),
                                    reason: format!("cancelled mid-tool: {error}"),
                                }
                            } else {
                                ToolCallOutcome::Cancelled { reason: error }
                            }
                        } else {
                            ToolCallOutcome::Failed { error }
                        }
                    }
                    Err(_) => {
                        if def.has_external_side_effect {
                            ToolCallOutcome::AmbiguousSideEffect {
                                call_id: req.call_id.clone(),
                                reason: format!("tool exceeded deadline of {timeout_ms} ms while side effect was in flight"),
                            }
                        } else {
                            ToolCallOutcome::TimedOut { deadline_ms: timeout_ms }
                        }
                    }
                },
                _ = cancel.changed() => {
                    if def.has_external_side_effect {
                        ToolCallOutcome::AmbiguousSideEffect {
                            call_id: req.call_id.clone(),
                            reason: "turn cancelled while external side-effect tool was in flight".to_owned(),
                        }
                    } else {
                        ToolCallOutcome::Cancelled {
                            reason: "turn cancelled mid-tool".to_owned(),
                        }
                    }
                }
            };

            Self::finalize_outcome(storage, &req.call_id, outcome)
        })
    }
}
