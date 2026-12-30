//! Persistent per-session Python RLM kernel supervisor (`ScopedRlmManager`).

use super::gate::{RlmCapabilityPolicy, RoamCapabilityGate, SessionPolicyState};
use super::handler::{RlmChildCallback, RlmModelCallback, RoamRlmHandlerDeps, RoamRlmInnerHandler};
use super::{RLM_TOOL_NAME, RlmError, RlmExecuteRequest, RlmExecuteResult, RlmSessionStatus, ScopedRlmConfig};
use crate::things_admin::ShareRole;
use crate::tool_dispatch::ToolWorkGate;
use crate::turn::{
    DEFAULT_TOOL_TIMEOUT_MS, FnToolHandler, RoamSessionStorage, ToolDefinition, ToolDispatcher, TurnError,
};
use host::Guard;
use kernel::{HostHandler, Kernel, KernelOptions, Signal, Status};
use kernel_apis::scoped_host::{
    CapabilityGate, OutputHandleEntry, OutputHandleRegistry, ScopeIdentity, ScopedHostHandler, scrub_kernel_environment,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};
use tempfile::TempDir;
use tokio::runtime::Handle;

/// Outcome of cancelling a session's active Python RLM kernel.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RlmCancelReport {
    pub session_id: String,
    pub previous_epoch: u64,
    pub new_epoch: u64,
    pub cancelled_active: bool,
}

/// Outcome of restarting a session's isolated Python RLM kernel.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RlmRestartReport {
    pub session_id: String,
    pub previous_epoch: u64,
    pub new_epoch: u64,
}

struct ScopedKernelSlot {
    epoch: u64,
    _session_workdir: TempDir,
    kernel: Arc<Kernel>,
    cancelled: Arc<AtomicBool>,
    active_signal: Mutex<Option<Signal>>,
    last_error: Mutex<Option<String>>,
}

impl ScopedKernelSlot {
    fn set_active_signal(&self, sig: Option<Signal>) {
        *self
            .active_signal
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = sig;
    }

    fn record_error(&self, msg: String) {
        *self
            .last_error
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(msg);
    }

    fn abort_and_shutdown(&self, reason: &str) -> bool {
        self.cancelled.store(true, Ordering::Release);
        let active = self
            .active_signal
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        let had_active = active.is_some();
        if let Some(sig) = active {
            sig.abort(reason);
        }
        self.kernel.shutdown();
        had_active
    }
}

fn build_kernel_options(config: &ScopedRlmConfig, workdir: &Path, runtime_path: std::path::PathBuf) -> KernelOptions {
    let mut opts = KernelOptions::new(workdir, runtime_path);
    opts.python = config.python_bin.clone();
    let workdir_str = workdir.to_string_lossy().into_owned();
    let mut base_env = scrub_kernel_environment(std::env::vars(), &[]);
    base_env.retain(|(k, _)| k != "HOME" && k != "TMPDIR");
    base_env.push(("HOME".to_owned(), workdir_str.clone()));
    base_env.push(("TMPDIR".to_owned(), workdir_str));
    base_env.push(("PYTHONUTF8".to_owned(), "1".to_owned()));
    base_env.push(("PYTHONDONTWRITEBYTECODE".to_owned(), "1".to_owned()));
    opts.base_env = Some(base_env);
    opts
}

fn spill_if_large(
    handles: &OutputHandleRegistry,
    session_id: &str,
    epoch: u64,
    max_bytes: usize,
    mut stdout: String,
) -> (String, Option<String>, bool) {
    if stdout.len() <= max_bytes {
        return (stdout, None, false);
    }
    let entry = handles.create(session_id, epoch, stdout.clone());
    let mut cut = max_bytes.min(stdout.len());
    while cut > 0 && !stdout.is_char_boundary(cut) {
        cut -= 1;
    }
    stdout.truncate(cut);
    (stdout, Some(entry.handle_id), true)
}

/// Owns isolated persistent Python RLM kernels keyed by `(session_id, epoch)`.
pub struct ScopedRlmManager {
    config: ScopedRlmConfig,
    gate: Arc<RoamCapabilityGate>,
    handles: Arc<OutputHandleRegistry>,
    sessions: RwLock<HashMap<String, Arc<ScopedKernelSlot>>>,
    spawn_count: AtomicU64,
    dispatcher: RwLock<Option<Arc<dyn ToolDispatcher>>>,
    storage: RwLock<Option<Arc<RoamSessionStorage>>>,
    work_gate: RwLock<Option<Arc<ToolWorkGate>>>,
    model_callback: RwLock<Option<RlmModelCallback>>,
    child_callback: RwLock<Option<RlmChildCallback>>,
    guard: RwLock<Option<Arc<dyn Guard>>>,
}

impl ScopedRlmManager {
    pub fn new(config: ScopedRlmConfig) -> Self {
        Self {
            config,
            gate: Arc::new(RoamCapabilityGate::new()),
            handles: Arc::new(OutputHandleRegistry::new()),
            sessions: RwLock::new(HashMap::new()),
            spawn_count: AtomicU64::new(0),
            dispatcher: RwLock::new(None),
            storage: RwLock::new(None),
            work_gate: RwLock::new(None),
            model_callback: RwLock::new(None),
            child_callback: RwLock::new(None),
            guard: RwLock::new(None),
        }
    }

    pub fn config(&self) -> &ScopedRlmConfig {
        &self.config
    }

    pub fn gate(&self) -> &Arc<RoamCapabilityGate> {
        &self.gate
    }

    pub fn handles(&self) -> &Arc<OutputHandleRegistry> {
        &self.handles
    }

    pub fn spawn_count(&self) -> u64 {
        self.spawn_count.load(Ordering::Acquire)
    }

    pub fn set_session_policy(&self, session_id: &str, state: SessionPolicyState) {
        self.gate.set_session_policy(session_id, state);
    }

    pub fn attach_tool_dispatcher(&self, dispatcher: Arc<dyn ToolDispatcher>, storage: Arc<RoamSessionStorage>) {
        *self
            .dispatcher
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(dispatcher);
        *self.storage.write().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(storage);
    }

    pub fn set_model_callback(&self, cb: RlmModelCallback) {
        *self
            .model_callback
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(cb);
    }

    pub fn set_child_callback(&self, cb: RlmChildCallback) {
        *self
            .child_callback
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(cb);
    }

    pub fn set_guard(&self, guard: Arc<dyn Guard>) {
        *self.guard.write().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(guard);
    }

    pub fn set_work_gate(&self, work_gate: Arc<ToolWorkGate>) {
        *self
            .work_gate
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(work_gate);
    }

    /// Registers the `rlm` tool on `PR-26`'s [`ToolDispatcher`] so turns invoke Python RLM through one gate.
    pub fn register_tool(self: &Arc<Self>, dispatcher: &dyn ToolDispatcher) -> Result<(), TurnError> {
        let mgr = Arc::clone(self);
        dispatcher.register(
            ToolDefinition {
                name: RLM_TOOL_NAME.to_owned(),
                namespace: "rlm".to_owned(),
                description: "Executes Python code in the session's isolated scoped Ultron RLM kernel".to_owned(),
                input_schema: json!({
                    "type": "object",
                    "required": ["code"],
                    "properties": {
                        "code": { "type": "string" },
                        "deadlineMs": { "type": "integer" },
                        "policy": { "type": "object" }
                    },
                    "additionalProperties": false
                }),
                required_role: ShareRole::Viewer,
                has_external_side_effect: true,
                default_timeout_ms: self.config.call_deadline_ms.max(DEFAULT_TOOL_TIMEOUT_MS),
            },
            Arc::new(FnToolHandler::new(move |req, mut cancel_rx| {
                let mgr = Arc::clone(&mgr);
                Box::pin(async move {
                    let code = req
                        .arguments
                        .get("code")
                        .and_then(Value::as_str)
                        .ok_or_else(|| "rlm tool requires string `code`".to_owned())?
                        .to_owned();
                    let policy = req
                        .arguments
                        .get("policy")
                        .cloned()
                        .and_then(|v| serde_json::from_value::<RlmCapabilityPolicy>(v).ok());
                    let exec_req = RlmExecuteRequest {
                        session_id: req.session_id.clone(),
                        epoch: req.caller_access.epoch.max(1),
                        code,
                        deadline_ms: req
                            .deadline_ms
                            .or_else(|| req.arguments.get("deadlineMs").and_then(Value::as_u64)),
                        access: req.caller_access,
                        policy,
                    };
                    let session_for_cancel = req.session_id.clone();
                    tokio::select! {
                        res = mgr.execute(exec_req) => {
                            let val = res.map_err(|e| format!("{}: {}", e.code(), e))?;
                            serde_json::to_value(val).map_err(|e| e.to_string())
                        }
                        _ = cancel_rx.changed() => {
                            let _ = mgr.cancel(&session_for_cancel, "tool call cancelled");
                            Err("rlm_cancelled: tool call cancelled".to_owned())
                        }
                    }
                })
            })),
        )
    }

    pub fn validate_request(&self, req: &RlmExecuteRequest) -> Result<(), RlmError> {
        if !self.config.enabled {
            return Err(RlmError::Disabled);
        }
        if req.session_id.trim().is_empty() {
            return Err(RlmError::InvalidRequest("sessionId cannot be empty".to_owned()));
        }
        if req.epoch == 0 {
            return Err(RlmError::InvalidRequest("epoch must be >= 1".to_owned()));
        }
        if req.access.work_revoked || req.access.role == ShareRole::None {
            return Err(RlmError::AccessDenied(
                "session access is revoked or unauthorized".to_owned(),
            ));
        }
        self.check_epoch_fence(&req.session_id, req.epoch)?;
        self.gate
            .ensure_session_policy(&req.session_id, req.epoch, &req.access, req.policy.clone());
        Ok(())
    }

    fn check_epoch_fence(&self, session_id: &str, epoch: u64) -> Result<(), RlmError> {
        let Err((current, reason)) = self.gate.check_session_epoch(session_id, epoch) else {
            return Ok(());
        };
        if reason.contains("revoked") {
            return Err(RlmError::AccessDenied(reason));
        }
        Err(RlmError::EpochFenced {
            session_id: session_id.to_owned(),
            presented: epoch,
            current,
        })
    }

    fn build_scoped_handler(
        &self,
        scope: ScopeIdentity,
        access: crate::turn::SessionAccessContext,
        cancelled: Arc<AtomicBool>,
    ) -> Arc<dyn HostHandler> {
        let deps = RoamRlmHandlerDeps {
            workspace_root: self.config.workspace_root.clone(),
            runtime: Handle::current(),
            dispatcher: self
                .dispatcher
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone(),
            storage: self
                .storage
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone(),
            work_gate: self
                .work_gate
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone(),
            model_callback: self
                .model_callback
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone(),
            child_callback: self
                .child_callback
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone(),
        };
        let inner = Arc::new(RoamRlmInnerHandler::new(
            scope.clone(),
            access,
            Arc::clone(&cancelled),
            deps,
        ));
        let mut scoped = ScopedHostHandler::new(
            scope,
            Arc::clone(&self.gate) as Arc<dyn CapabilityGate>,
            inner,
            Arc::clone(&self.handles),
            cancelled,
        );
        if let Some(guard) = self
            .guard
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
        {
            scoped = scoped.with_guard(guard);
        }
        Arc::new(scoped)
    }

    fn spawn_slot(
        &self,
        session_id: &str,
        epoch: u64,
        access: crate::turn::SessionAccessContext,
    ) -> Result<Arc<ScopedKernelSlot>, RlmError> {
        let runtime_path = self.config.resolve_runtime_path()?;
        let sessions_root = self.config.workspace_root.join(".roam-rlm-sessions");
        std::fs::create_dir_all(&sessions_root)
            .map_err(|err| RlmError::KernelFailure(format!("failed to create sessions root: {err}")))?;
        let workdir = tempfile::Builder::new()
            .prefix("session-")
            .tempdir_in(&sessions_root)
            .map_err(|err| RlmError::KernelFailure(format!("failed to create session workdir: {err}")))?;
        let cancelled = Arc::new(AtomicBool::new(false));
        let handler = self.build_scoped_handler(ScopeIdentity::new(session_id, epoch), access, Arc::clone(&cancelled));
        let opts = build_kernel_options(&self.config, workdir.path(), runtime_path);
        let kernel = Kernel::new(opts, handler).map_err(|err| RlmError::KernelFailure(err.to_string()))?;
        self.spawn_count.fetch_add(1, Ordering::AcqRel);
        Ok(Arc::new(ScopedKernelSlot {
            epoch,
            _session_workdir: workdir,
            kernel: Arc::new(kernel),
            cancelled,
            active_signal: Mutex::new(None),
            last_error: Mutex::new(None),
        }))
    }

    fn get_or_spawn_slot(
        &self,
        session_id: &str,
        epoch: u64,
        access: crate::turn::SessionAccessContext,
    ) -> Result<Arc<ScopedKernelSlot>, RlmError> {
        {
            let guard = self.sessions.read().unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(slot) = guard.get(session_id)
                && slot.epoch == epoch
                && !slot.cancelled.load(Ordering::Acquire)
            {
                return Ok(Arc::clone(slot));
            }
        }
        let fresh = self.spawn_slot(session_id, epoch, access)?;
        let old = {
            let mut guard = self.sessions.write().unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.insert(session_id.to_owned(), Arc::clone(&fresh))
        };
        if let Some(old_slot) = old {
            old_slot.abort_and_shutdown("replaced by new epoch slot");
        }
        Ok(fresh)
    }

    fn evict_slot(&self, session_id: &str, expected_epoch: u64) {
        let mut guard = self.sessions.write().unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.get(session_id).is_some_and(|s| s.epoch == expected_epoch) {
            guard.remove(session_id);
        }
    }

    fn reset_session_slot(&self, session_id: &str, reason: &str) -> Result<(u64, u64, bool), RlmError> {
        if !self.config.enabled {
            return Err(RlmError::Disabled);
        }
        if session_id.trim().is_empty() {
            return Err(RlmError::InvalidRequest("sessionId cannot be empty".to_owned()));
        }
        let previous_epoch = self.gate.get_session_policy(session_id).map_or(1, |s| s.active_epoch);
        let removed = self
            .sessions
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(session_id);
        let had_active = removed.is_some_and(|slot| slot.abort_and_shutdown(reason));
        let new_epoch = self.gate.bump_epoch(session_id);
        Ok((previous_epoch, new_epoch, had_active))
    }

    /// Executes one Python cell inside the isolated `(session_id, epoch)` kernel.
    pub async fn execute(&self, req: RlmExecuteRequest) -> Result<RlmExecuteResult, RlmError> {
        self.validate_request(&req)?;
        let slot = self.get_or_spawn_slot(&req.session_id, req.epoch, req.access.clone())?;
        let started = Instant::now();
        let exec = self.run_cell_with_deadline(&slot, &req).await?;
        let duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        Ok(self.build_execute_result(&req, slot.kernel.pid(), duration_ms, exec))
    }

    async fn run_cell_with_deadline(
        &self,
        slot: &Arc<ScopedKernelSlot>,
        req: &RlmExecuteRequest,
    ) -> Result<kernel::ExecutionResult, RlmError> {
        let call_signal = Signal::new();
        slot.set_active_signal(Some(call_signal.clone()));
        let deadline_ms = req.deadline_ms.unwrap_or(self.config.call_deadline_ms).max(1);
        let timed = {
            let handler = self.build_scoped_handler(
                ScopeIdentity::new(&req.session_id, req.epoch),
                req.access.clone(),
                Arc::clone(&slot.cancelled),
            );
            let kernel = Arc::clone(&slot.kernel);
            let code = req.code.clone();
            let sig = call_signal.clone();
            tokio::time::timeout(
                Duration::from_millis(deadline_ms),
                tokio::task::spawn_blocking(move || kernel.execute(&code, Some(&sig), Some(handler))),
            )
            .await
        };
        slot.set_active_signal(None);

        let Ok(join_res) = timed else {
            slot.abort_and_shutdown("execution deadline exceeded");
            self.evict_slot(&req.session_id, req.epoch);
            self.gate.bump_epoch(&req.session_id);
            return Err(RlmError::DeadlineExceeded { deadline_ms });
        };
        let exec_res = join_res.map_err(|err| RlmError::KernelFailure(format!("kernel task panicked: {err}")))?;
        if slot.cancelled.load(Ordering::Acquire) || call_signal.is_aborted() {
            self.evict_slot(&req.session_id, req.epoch);
            return Err(RlmError::Cancelled(
                call_signal
                    .reason()
                    .unwrap_or_else(|| "cancelled mid-execution".to_owned()),
            ));
        }
        exec_res.map_err(|err| {
            let msg = err.to_string();
            slot.record_error(msg.clone());
            self.evict_slot(&req.session_id, req.epoch);
            RlmError::KernelFailure(msg)
        })
    }

    fn build_execute_result(
        &self,
        req: &RlmExecuteRequest,
        pid: Option<u32>,
        duration_ms: u64,
        exec: kernel::ExecutionResult,
    ) -> RlmExecuteResult {
        let (stdout, output_handle_id, truncated) = spill_if_large(
            &self.handles,
            &req.session_id,
            req.epoch,
            self.config.max_output_bytes,
            exec.stdout,
        );
        RlmExecuteResult {
            session_id: req.session_id.clone(),
            epoch: req.epoch,
            status: match exec.status {
                Status::Ok => "ok".to_owned(),
                Status::Error => "error".to_owned(),
            },
            stdout,
            stderr: exec.stderr,
            result: exec.result,
            error: exec.error.and_then(|e| serde_json::to_value(e).ok()),
            output_handle_id,
            truncated,
            duration_ms,
            pid,
        }
    }

    /// Cancels any running cell for `session_id`, kills its process tree, and bumps the session epoch.
    pub fn cancel(&self, session_id: &str, reason: &str) -> Result<RlmCancelReport, RlmError> {
        let (previous_epoch, new_epoch, cancelled_active) = self.reset_session_slot(session_id, reason)?;
        Ok(RlmCancelReport {
            session_id: session_id.to_owned(),
            previous_epoch,
            new_epoch,
            cancelled_active,
        })
    }

    /// Shuts down the session's current kernel and advances the epoch so the next call starts fresh.
    pub fn restart(&self, session_id: &str) -> Result<RlmRestartReport, RlmError> {
        let (previous_epoch, new_epoch, _) = self.reset_session_slot(session_id, "explicit kernel restart")?;
        Ok(RlmRestartReport {
            session_id: session_id.to_owned(),
            previous_epoch,
            new_epoch,
        })
    }

    /// Returns status for `session_id` without spawning any Python process.
    pub fn status(&self, session_id: &str) -> RlmSessionStatus {
        let epoch = self.gate.get_session_policy(session_id).map_or(1, |s| s.active_epoch);
        let slot = self
            .sessions
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(session_id)
            .cloned();
        let (running, pid, last_error) = match slot {
            Some(s) => (
                s.kernel.is_running(),
                s.kernel.pid(),
                s.last_error
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .clone(),
            ),
            None => (false, None, None),
        };
        RlmSessionStatus {
            enabled: self.config.enabled,
            session_id: session_id.to_owned(),
            epoch,
            running,
            pid,
            spawn_count: self.spawn_count(),
            active_handles: self.handles.list_for_scope(session_id, epoch).len(),
            last_error,
        }
    }

    /// Resolves a receiver-scoped output handle for `(session_id, epoch)`.
    pub fn resolve_handle(&self, session_id: &str, epoch: u64, handle_id: &str) -> Result<OutputHandleEntry, RlmError> {
        if !self.config.enabled {
            return Err(RlmError::Disabled);
        }
        self.check_epoch_fence(session_id, epoch)?;
        self.handles
            .resolve(session_id, epoch, handle_id)
            .map_err(RlmError::HandleDenied)
    }

    /// Shuts down all active Python kernels owned by this manager.
    pub fn shutdown_all(&self) {
        let slots: Vec<Arc<ScopedKernelSlot>> = {
            let mut guard = self.sessions.write().unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.drain().map(|(_, s)| s).collect()
        };
        for slot in slots {
            slot.abort_and_shutdown("manager shutdown");
        }
    }
}

impl Drop for ScopedRlmManager {
    fn drop(&mut self) {
        self.shutdown_all();
    }
}
