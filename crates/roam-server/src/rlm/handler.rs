//! Inner host callback handler for scoped Python RLM kernels.
//!
//! Always wrapped by [`kernel_apis::ScopedHostHandler`]; executes workspace-confined file and
//! command operations, routes tool calls through `PR-26`'s [`ToolDispatcher`], and delegates
//! model/child calls through pluggable scoped callbacks without ever exposing raw host secrets.

use crate::tool_dispatch::{
    CodingToolLimits, EditToolInput, ReadToolInput, ToolWorkGate, WorkGateOperation, WriteToolInput, execute_edit,
    execute_read, execute_write,
};
use crate::turn::{RoamSessionStorage, SessionAccessContext, ToolCallOutcome, ToolCallRequest, ToolDispatcher};
use kernel::{HostHandler, Signal};
use kernel_apis::scoped_host::{ScopeIdentity, ScopedCapability, classify_callback, scrub_kernel_environment};
use serde_json::{Map, Value, json};
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use tokio::runtime::Handle;
use tokio::sync::watch;

/// Optional callback serving `model.*` / `infer` requests from a scoped Python kernel.
pub type RlmModelCallback = Arc<dyn Fn(&ScopeIdentity, &Map<String, Value>) -> Result<Value, String> + Send + Sync>;

/// Optional callback serving `child.*` / `spawn` requests from a scoped Python kernel.
pub type RlmChildCallback = Arc<dyn Fn(&ScopeIdentity, &Map<String, Value>) -> Result<Value, String> + Send + Sync>;

/// Construction bundle for [`RoamRlmInnerHandler`].
pub struct RoamRlmHandlerDeps {
    pub workspace_root: PathBuf,
    pub runtime: Handle,
    pub dispatcher: Option<Arc<dyn ToolDispatcher>>,
    pub storage: Option<Arc<RoamSessionStorage>>,
    pub work_gate: Option<Arc<ToolWorkGate>>,
    pub model_callback: Option<RlmModelCallback>,
    pub child_callback: Option<RlmChildCallback>,
}

/// Executes already-authorized host callbacks inside the session's workspace boundary.
pub struct RoamRlmInnerHandler {
    scope: ScopeIdentity,
    access: SessionAccessContext,
    cancelled: Arc<AtomicBool>,
    deps: RoamRlmHandlerDeps,
    call_seq: AtomicU64,
}

impl RoamRlmInnerHandler {
    pub fn new(
        scope: ScopeIdentity,
        access: SessionAccessContext,
        cancelled: Arc<AtomicBool>,
        deps: RoamRlmHandlerDeps,
    ) -> Self {
        Self {
            scope,
            access,
            cancelled,
            deps,
            call_seq: AtomicU64::new(0),
        }
    }

    fn resolve_confined_path(&self, raw: &str) -> Result<PathBuf, String> {
        let candidate = Path::new(raw);
        if candidate.is_absolute() {
            return Err(format!("absolute path `{raw}` is forbidden outside workspace"));
        }
        for comp in candidate.components() {
            if matches!(comp, Component::ParentDir | Component::RootDir | Component::Prefix(_)) {
                return Err(format!("path traversal `{raw}` is forbidden"));
            }
        }
        Ok(self.deps.workspace_root.join(candidate))
    }

    fn rlm_grant_id(&self) -> Option<&str> {
        let lease = self.access.work_lease_id.as_str();
        if lease.is_empty() || lease == "work-default" {
            None
        } else {
            Some(lease)
        }
    }

    fn handle_file_read(&self, payload: &Map<String, Value>) -> Result<Value, String> {
        let rel = payload
            .get("path")
            .and_then(Value::as_str)
            .ok_or_else(|| "file read requires string `path`".to_owned())?;
        if let Some(work_gate) = self.deps.work_gate.as_ref() {
            let target = work_gate
                .authorize_and_resolve(
                    &self.scope.session_id,
                    WorkGateOperation::Read,
                    Some(rel),
                    self.rlm_grant_id(),
                )
                .map_err(|err| err.to_string())?;
            let card = execute_read(
                &target,
                &ReadToolInput {
                    path: rel.to_owned(),
                    offset: None,
                    limit: None,
                    byte_offset: None,
                    max_bytes: None,
                },
                CodingToolLimits::default(),
            )
            .map_err(|err| err.to_string())?;
            return Ok(json!({
                "path": rel,
                "content": card.content.unwrap_or_default(),
                "isBinary": card.is_binary,
                "sha256": card.sha256,
            }));
        }
        let full = self.resolve_confined_path(rel)?;
        let content = std::fs::read_to_string(&full).map_err(|err| format!("failed to read `{rel}`: {err}"))?;
        Ok(json!({ "path": rel, "content": content }))
    }

    fn handle_file_write(&self, kind: &str, payload: &Map<String, Value>, signal: &Signal) -> Result<Value, String> {
        if kind == "files.before_write" {
            return Ok(json!({ "results": [] }));
        }
        if self.cancelled.load(Ordering::Acquire) || signal.is_aborted() {
            return Err("rlm_cancelled: refused post-cancel file write".to_owned());
        }
        if kind == "files.edit" {
            return self.handle_file_edit(payload, signal);
        }
        let rel = payload
            .get("path")
            .and_then(Value::as_str)
            .ok_or_else(|| "file write requires string `path`".to_owned())?;
        let content = payload
            .get("content")
            .and_then(Value::as_str)
            .ok_or_else(|| "file write requires string `content`".to_owned())?;
        if let Some(work_gate) = self.deps.work_gate.as_ref() {
            let target = work_gate
                .authorize_and_resolve(
                    &self.scope.session_id,
                    WorkGateOperation::Write,
                    Some(rel),
                    self.rlm_grant_id(),
                )
                .map_err(|err| err.to_string())?;
            let (_tx, cancel_rx) = watch::channel(self.cancelled.load(Ordering::Acquire) || signal.is_aborted());
            let card = execute_write(
                work_gate,
                &target,
                &WriteToolInput {
                    path: rel.to_owned(),
                    content: content.to_owned(),
                },
                &cancel_rx,
            )
            .map_err(|err| err.to_string())?;
            return Ok(json!({ "path": card.path, "bytesWritten": card.bytes_written, "sha256": card.sha256 }));
        }
        let full = self.resolve_confined_path(rel)?;
        let parent = full.parent().ok_or_else(|| format!("invalid target path `{rel}`"))?;
        std::fs::create_dir_all(parent).map_err(|err| format!("failed to prepare dir for `{rel}`: {err}"))?;
        let tmp = tempfile::NamedTempFile::new_in(parent)
            .map_err(|err| format!("failed to allocate temp file for `{rel}`: {err}"))?;
        std::fs::write(tmp.path(), content.as_bytes())
            .map_err(|err| format!("failed to stage write for `{rel}`: {err}"))?;
        if self.cancelled.load(Ordering::Acquire) || signal.is_aborted() {
            return Err("rlm_cancelled: refused post-cancel atomic rename".to_owned());
        }
        let tmp_path = tmp.into_temp_path();
        rustix::fs::rename(&*tmp_path, &full).map_err(|err| format!("atomic rename failed for `{rel}`: {err}"))?;
        Ok(json!({ "path": rel, "bytesWritten": content.len() }))
    }

    fn handle_file_edit(&self, payload: &Map<String, Value>, signal: &Signal) -> Result<Value, String> {
        let input: EditToolInput = serde_json::from_value(Value::Object(payload.clone()))
            .map_err(|err| format!("invalid edit payload: {err}"))?;
        let Some(work_gate) = self.deps.work_gate.as_ref() else {
            return Err("work gate is not attached for RLM file edit".to_owned());
        };
        let target = work_gate
            .authorize_and_resolve(
                &self.scope.session_id,
                WorkGateOperation::Edit,
                Some(&input.path),
                self.rlm_grant_id(),
            )
            .map_err(|err| err.to_string())?;
        let (_tx, cancel_rx) = watch::channel(self.cancelled.load(Ordering::Acquire) || signal.is_aborted());
        let card = execute_edit(work_gate, &target, &input, &cancel_rx).map_err(|err| err.to_string())?;
        serde_json::to_value(card).map_err(|err| err.to_string())
    }

    fn parse_command_argv(payload: &Map<String, Value>) -> Result<(String, Vec<String>), String> {
        if let Some(program) = payload.get("program").and_then(Value::as_str) {
            let args = payload
                .get("args")
                .and_then(Value::as_array)
                .map_or_default(|arr| arr.iter().filter_map(Value::as_str).map(str::to_owned).collect());
            return Ok((program.to_owned(), args));
        }
        let cmd = payload
            .get("command")
            .and_then(Value::as_str)
            .ok_or_else(|| "command requires `program` or `command` string".to_owned())?;
        let mut parts = cmd.split_whitespace();
        let program = parts
            .next()
            .ok_or_else(|| "command string cannot be empty".to_owned())?
            .to_owned();
        let args = parts.map(str::to_owned).collect();
        Ok((program, args))
    }

    fn handle_command(&self, payload: &Map<String, Value>, signal: &Signal) -> Result<Value, String> {
        if self.cancelled.load(Ordering::Acquire) || signal.is_aborted() {
            return Err("rlm_cancelled: refused post-cancel command".to_owned());
        }
        let (program, args) = Self::parse_command_argv(payload)?;
        let clean_env = scrub_kernel_environment(std::env::vars(), &[]);
        let output = Command::new(&program)
            .args(&args)
            .current_dir(&self.deps.workspace_root)
            .env_clear()
            .envs(clean_env)
            .output()
            .map_err(|err| format!("command `{program}` spawn failed: {err}"))?;
        let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        let exit_code = output.status.code().unwrap_or(-1);
        Ok(json!({
            "exit_code": exit_code,
            "output": format!("{stdout}{stderr}"),
            "stdout": stdout,
            "stderr": stderr,
            "cancelled": false,
            "timed_out": false,
            "truncated": false,
        }))
    }

    fn handle_tool(&self, payload: &Map<String, Value>) -> Result<Value, String> {
        let Some(dispatcher) = self.deps.dispatcher.as_ref() else {
            return Err("tool dispatcher is not attached to scoped RLM".to_owned());
        };
        let Some(storage) = self.deps.storage.as_ref() else {
            return Err("session storage is not attached to scoped RLM".to_owned());
        };
        let tool_name = payload
            .get("name")
            .or_else(|| payload.get("tool"))
            .and_then(Value::as_str)
            .ok_or_else(|| "tool.call requires string `name`".to_owned())?;
        let arguments = payload
            .get("arguments")
            .or_else(|| payload.get("args"))
            .cloned()
            .unwrap_or_else(|| json!({}));
        let seq = self.call_seq.fetch_add(1, Ordering::Relaxed) + 1;
        let call_id = payload.get("callId").and_then(Value::as_str).map_or_else(
            || format!("rlm-{}-{}-{seq}", self.scope.session_id, self.scope.epoch),
            str::to_owned,
        );
        let req = ToolCallRequest {
            call_id,
            turn_id: format!("rlm-turn-{}", self.scope.epoch),
            session_id: self.scope.session_id.clone(),
            tool_name: tool_name.to_owned(),
            arguments,
            caller_access: self.access.clone(),
            deadline_ms: payload.get("deadlineMs").and_then(Value::as_u64),
        };
        let (_tx, rx) = watch::channel(self.cancelled.load(Ordering::Acquire));
        let outcome = self
            .deps
            .runtime
            .block_on(dispatcher.dispatch(storage.as_ref(), req, rx));
        match outcome {
            ToolCallOutcome::Succeeded { output, .. } => Ok(output),
            ToolCallOutcome::Denied { reason, .. } => Err(format!("tool_denied: {reason}")),
            ToolCallOutcome::Failed { error, .. } => Err(format!("tool_failed: {error}")),
            ToolCallOutcome::TimedOut { .. } => Err("tool_timed_out".to_owned()),
            ToolCallOutcome::Cancelled { .. } => Err("tool_cancelled".to_owned()),
            ToolCallOutcome::AmbiguousSideEffect { reason, .. } => Err(format!("tool_ambiguous: {reason}")),
            ToolCallOutcome::ValidationFailed { errors, .. } => {
                Err(format!("tool_validation_failed: {}", errors.join("; ")))
            }
        }
    }

    fn handle_model(&self, payload: &Map<String, Value>) -> Result<Value, String> {
        let Some(cb) = self.deps.model_callback.as_ref() else {
            return Err("model callback is not configured for scoped RLM".to_owned());
        };
        cb(&self.scope, payload)
    }

    fn handle_child(&self, payload: &Map<String, Value>) -> Result<Value, String> {
        let Some(cb) = self.deps.child_callback.as_ref() else {
            return Err("child spawn callback is not configured for scoped RLM".to_owned());
        };
        cb(&self.scope, payload)
    }
}

impl HostHandler for RoamRlmInnerHandler {
    fn handle(&self, kind: &str, payload: Map<String, Value>, signal: &Signal) -> Result<Value, String> {
        match classify_callback(kind) {
            ScopedCapability::FileRead => self.handle_file_read(&payload),
            ScopedCapability::FileWrite => self.handle_file_write(kind, &payload, signal),
            ScopedCapability::Command => self.handle_command(&payload, signal),
            ScopedCapability::Tool => self.handle_tool(&payload),
            ScopedCapability::Model => self.handle_model(&payload),
            ScopedCapability::Child => self.handle_child(&payload),
            ScopedCapability::OutputHandle | ScopedCapability::Other => {
                Err(format!("unsupported inner callback `{kind}`"))
            }
        }
    }
}
