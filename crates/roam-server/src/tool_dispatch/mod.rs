//! Work-gated coding tools (`read`, `write`, `edit`, `bash`) with code-mode declarations,
//! streaming progress, diff/output cards, truncation, timeouts, sandbox launch, and
//! process-group cancellation routed strictly through live `Work` and `MachineRule` grants.

pub mod bash_tool;
pub mod fs_tools;
pub mod gate;
pub mod http;

pub use bash_tool::{
    BashExecContext, BashOutputCard, BashTiming, BashToolInput, DEFAULT_BASH_TIMEOUT_MS, build_filtered_env,
    execute_bash, is_secret_env_key,
};
pub use fs_tools::{
    EditDiffCard, EditDiffLine, EditToolInput, ReadCard, ReadToolInput, WriteCard, WriteToolInput,
    atomic_write_verified, build_edit_diff, execute_edit, execute_read, execute_write, file_sha256_hex,
    is_probably_binary,
};
pub use gate::{
    AuthorizedWorkTarget, ToolDispatchError, ToolWorkGate, ToolWorkGrant, WorkGateOperation, resolve_confined_work_path,
};
pub use http::{
    TOOLS_BASH_PATH, TOOLS_CANCEL_PATH, TOOLS_DECLARATIONS_PATH, TOOLS_EDIT_PATH, TOOLS_READ_PATH, TOOLS_WRITE_PATH,
    mount_coding_tool_routes,
};

use crate::machine::process::ProcessRegistry;
use crate::things_admin::ShareRole;
use crate::turn::{DEFAULT_TOOL_TIMEOUT_MS, FnToolHandler, ToolCallRequest, ToolDefinition, ToolDispatcher, TurnError};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use tokio::sync::{broadcast, watch};

pub const CODING_TOOLS_NAMESPACE: &str = "pi__tools__coding";
pub const CODING_TOOL_NAMES: &[&str] = &["read", "write", "edit", "bash"];
pub const DEFAULT_MAX_LINES: usize = 2000;
pub const DEFAULT_MAX_BYTES: usize = 50 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodingToolLimits {
    pub max_lines: usize,
    pub max_bytes: usize,
}

impl Default for CodingToolLimits {
    fn default() -> Self {
        Self {
            max_lines: DEFAULT_MAX_LINES,
            max_bytes: DEFAULT_MAX_BYTES,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolProgressEvent {
    pub session_id: String,
    pub call_id: String,
    pub tool: String,
    pub stream: String,
    pub chunk: String,
    pub total_bytes: usize,
}

struct ActiveCall {
    session_id: String,
    cancel_tx: watch::Sender<bool>,
}

/// Runtime coordinating Work-gated execution, progress events, and cancellation for `read`,
/// `write`, `edit`, and `bash`.
pub struct CodingToolsDispatcher {
    work_gate: Arc<ToolWorkGate>,
    process_registry: ProcessRegistry,
    limits: RwLock<CodingToolLimits>,
    active_calls: RwLock<HashMap<String, ActiveCall>>,
    progress_tx: broadcast::Sender<ToolProgressEvent>,
    force_sandbox_unavailable: AtomicBool,
}

impl CodingToolsDispatcher {
    pub fn new(work_gate: Arc<ToolWorkGate>) -> Self {
        let (progress_tx, _) = broadcast::channel(256);
        Self {
            work_gate,
            process_registry: ProcessRegistry::new(),
            limits: RwLock::new(CodingToolLimits::default()),
            active_calls: RwLock::new(HashMap::new()),
            progress_tx,
            force_sandbox_unavailable: AtomicBool::new(false),
        }
    }

    pub fn work_gate(&self) -> Arc<ToolWorkGate> {
        Arc::clone(&self.work_gate)
    }

    pub fn process_registry(&self) -> &ProcessRegistry {
        &self.process_registry
    }

    pub fn limits(&self) -> CodingToolLimits {
        self.limits.read().map_or_default(|g| *g)
    }

    pub fn set_limits(&self, limits: CodingToolLimits) {
        if let Ok(mut guard) = self.limits.write() {
            *guard = limits;
        }
    }

    pub fn set_force_sandbox_unavailable(&self, force: bool) {
        self.force_sandbox_unavailable.store(force, Ordering::Release);
    }

    pub fn subscribe_progress(&self) -> broadcast::Receiver<ToolProgressEvent> {
        self.progress_tx.subscribe()
    }

    pub fn cancel_call(&self, call_id: &str) -> bool {
        if let Ok(map) = self.active_calls.read()
            && let Some(active) = map.get(call_id)
        {
            active.cancel_tx.send_replace(true);
            return true;
        }
        false
    }

    pub fn cancel_session(&self, session_id: &str) -> usize {
        let mut count = 0usize;
        if let Ok(map) = self.active_calls.read() {
            for active in map.values() {
                if active.session_id == session_id {
                    active.cancel_tx.send_replace(true);
                    count += 1;
                }
            }
        }
        count
    }

    fn register_active_call(
        &self,
        call_id: &str,
        session_id: &str,
        external_cancel: watch::Receiver<bool>,
    ) -> watch::Receiver<bool> {
        let (tx, rx) = watch::channel(*external_cancel.borrow());
        if let Ok(mut map) = self.active_calls.write() {
            map.insert(
                call_id.to_owned(),
                ActiveCall {
                    session_id: session_id.to_owned(),
                    cancel_tx: tx.clone(),
                },
            );
        }
        let mut ext = external_cancel;
        tokio::spawn(async move {
            while !*ext.borrow() {
                if ext.changed().await.is_err() {
                    return;
                }
            }
            tx.send_replace(true);
        });
        rx
    }

    fn unregister_active_call(&self, call_id: &str) {
        if let Ok(mut map) = self.active_calls.write() {
            map.remove(call_id);
        }
    }

    pub async fn run_read(
        &self,
        session_id: &str,
        expected_grant_id: Option<&str>,
        input: ReadToolInput,
    ) -> Result<ReadCard, ToolDispatchError> {
        let target = self.work_gate.authorize_and_resolve(
            session_id,
            WorkGateOperation::Read,
            Some(&input.path),
            expected_grant_id,
        )?;
        let limits = self.limits();
        tokio::task::spawn_blocking(move || execute_read(&target, &input, limits))
            .await
            .map_err(|err| ToolDispatchError::Io {
                message: format!("read worker join failed: {err}"),
            })?
    }

    pub async fn run_write(
        &self,
        call_id: &str,
        session_id: &str,
        expected_grant_id: Option<&str>,
        input: WriteToolInput,
        cancel: watch::Receiver<bool>,
    ) -> Result<WriteCard, ToolDispatchError> {
        let target = self.work_gate.authorize_and_resolve(
            session_id,
            WorkGateOperation::Write,
            Some(&input.path),
            expected_grant_id,
        )?;
        let combined_cancel = self.register_active_call(call_id, session_id, cancel);
        let gate = Arc::clone(&self.work_gate);
        let res = tokio::task::spawn_blocking(move || execute_write(&gate, &target, &input, &combined_cancel))
            .await
            .map_err(|err| ToolDispatchError::Io {
                message: format!("write worker join failed: {err}"),
            })?;
        self.unregister_active_call(call_id);
        res
    }

    pub async fn run_edit(
        &self,
        call_id: &str,
        session_id: &str,
        expected_grant_id: Option<&str>,
        input: EditToolInput,
        cancel: watch::Receiver<bool>,
    ) -> Result<EditDiffCard, ToolDispatchError> {
        let target = self.work_gate.authorize_and_resolve(
            session_id,
            WorkGateOperation::Edit,
            Some(&input.path),
            expected_grant_id,
        )?;
        let combined_cancel = self.register_active_call(call_id, session_id, cancel);
        let gate = Arc::clone(&self.work_gate);
        let res = tokio::task::spawn_blocking(move || execute_edit(&gate, &target, &input, &combined_cancel))
            .await
            .map_err(|err| ToolDispatchError::Io {
                message: format!("edit worker join failed: {err}"),
            })?;
        self.unregister_active_call(call_id);
        res
    }

    pub async fn run_bash(
        &self,
        call_id: &str,
        session_id: &str,
        expected_grant_id: Option<&str>,
        input: BashToolInput,
        cancel: watch::Receiver<bool>,
    ) -> Result<BashOutputCard, ToolDispatchError> {
        let target = self.work_gate.authorize_and_resolve(
            session_id,
            WorkGateOperation::Bash,
            input.cwd.as_deref(),
            expected_grant_id,
        )?;
        let revoke_rx = self
            .work_gate
            .subscribe_revocation(session_id)
            .unwrap_or_else(|| watch::channel(true).1);
        let combined_cancel = self.register_active_call(call_id, session_id, cancel);
        let ctx = BashExecContext {
            call_id,
            session_id,
            limits: self.limits(),
            process_registry: &self.process_registry,
            progress_tx: &self.progress_tx,
            force_sandbox_unavailable: self.force_sandbox_unavailable.load(Ordering::Acquire),
        };
        let res = execute_bash(&target, &input, ctx, combined_cancel, revoke_rx).await;
        self.unregister_active_call(call_id);
        res
    }
}

/// Returns JSON Schema definitions for `read`, `write`, `edit`, and `bash`.
pub fn coding_tool_definitions() -> Vec<ToolDefinition> {
    vec![
        ToolDefinition {
            name: "read".to_owned(),
            namespace: CODING_TOOLS_NAMESPACE.to_owned(),
            description: "Read a file inside the session's granted Work folder with bounded lines/bytes and binary detection.".to_owned(),
            input_schema: json!({
                "type": "object",
                "required": ["path"],
                "properties": {
                    "path": { "type": "string" },
                    "offset": { "type": "integer", "minimum": 1 },
                    "limit": { "type": "integer", "minimum": 1 },
                    "byteOffset": { "type": "integer", "minimum": 0 },
                    "maxBytes": { "type": "integer", "minimum": 1 }
                }
            }),
            required_role: ShareRole::Viewer,
            has_external_side_effect: false,
            default_timeout_ms: DEFAULT_TOOL_TIMEOUT_MS,
        },
        ToolDefinition {
            name: "write".to_owned(),
            namespace: CODING_TOOLS_NAMESPACE.to_owned(),
            description: "Atomically write a file inside the session's granted Work folder.".to_owned(),
            input_schema: json!({
                "type": "object",
                "required": ["path", "content"],
                "properties": {
                    "path": { "type": "string" },
                    "content": { "type": "string" }
                }
            }),
            required_role: ShareRole::Editor,
            has_external_side_effect: true,
            default_timeout_ms: DEFAULT_TOOL_TIMEOUT_MS,
        },
        ToolDefinition {
            name: "edit".to_owned(),
            namespace: CODING_TOOLS_NAMESPACE.to_owned(),
            description: "Apply an exact text replacement inside the session's granted Work folder and return a diff card.".to_owned(),
            input_schema: json!({
                "type": "object",
                "required": ["path", "oldText", "newText"],
                "properties": {
                    "path": { "type": "string" },
                    "oldText": { "type": "string" },
                    "newText": { "type": "string" },
                    "expectedSha256": { "type": "string" },
                    "replaceAll": { "type": "boolean" }
                }
            }),
            required_role: ShareRole::Editor,
            has_external_side_effect: true,
            default_timeout_ms: DEFAULT_TOOL_TIMEOUT_MS,
        },
        ToolDefinition {
            name: "bash".to_owned(),
            namespace: CODING_TOOLS_NAMESPACE.to_owned(),
            description: "Run a shell command inside the session's granted Work folder with filtered env, bounded output, timeout, sandbox, and cancellation.".to_owned(),
            input_schema: json!({
                "type": "object",
                "required": ["command"],
                "properties": {
                    "command": { "type": "string" },
                    "cwd": { "type": "string" },
                    "timeoutMs": { "type": "integer", "minimum": 1 },
                    "maxBytes": { "type": "integer", "minimum": 1 },
                    "maxLines": { "type": "integer", "minimum": 1 },
                    "env": { "type": "object" },
                    "sandboxMode": { "type": "string", "enum": ["off", "auto", "required"] }
                }
            }),
            required_role: ShareRole::Editor,
            has_external_side_effect: true,
            default_timeout_ms: DEFAULT_BASH_TIMEOUT_MS,
        },
    ]
}

/// Code-mode TypeScript declarations for `read`, `write`, `edit`, and `bash`.
pub fn coding_tool_codemode_declarations() -> String {
    [
        "declare namespace pi__tools__coding {",
        "  function read(args: { path: string; offset?: number; limit?: number; byteOffset?: number; maxBytes?: number }): Promise<ReadCard>;",
        "  function write(args: { path: string; content: string }): Promise<WriteCard>;",
        "  function edit(args: { path: string; oldText: string; newText: string; expectedSha256?: string; replaceAll?: boolean }): Promise<EditDiffCard>;",
        "  function bash(args: { command: string; cwd?: string; timeoutMs?: number; maxBytes?: number; maxLines?: number; env?: Record<string, string>; sandboxMode?: 'off' | 'auto' | 'required' }): Promise<BashOutputCard>;",
        "}",
    ]
    .join("\n")
}

/// Registers `read`, `write`, `edit`, and `bash` on any [`ToolDispatcher`] (`ThingToolRegistry`).
pub fn register_coding_tools(
    dispatcher: &dyn ToolDispatcher,
    runtime: Arc<CodingToolsDispatcher>,
) -> Result<(), TurnError> {
    for def in coding_tool_definitions() {
        dispatcher.register(def, build_coding_tool_handler(Arc::clone(&runtime)))?;
    }
    Ok(())
}

fn build_coding_tool_handler(runtime: Arc<CodingToolsDispatcher>) -> Arc<dyn crate::turn::ToolHandler> {
    Arc::new(FnToolHandler::new(
        move |req: ToolCallRequest, cancel: watch::Receiver<bool>| {
            let rt = Arc::clone(&runtime);
            Box::pin(async move { dispatch_registered_tool(&rt, req, cancel).await })
        },
    ))
}

async fn dispatch_registered_tool(
    rt: &CodingToolsDispatcher,
    req: ToolCallRequest,
    cancel: watch::Receiver<bool>,
) -> Result<Value, String> {
    let grant_id = non_empty_grant(&req.caller_access.work_lease_id);
    match req.tool_name.as_str() {
        "read" => encode_tool_card(
            rt.run_read(&req.session_id, grant_id, parse_tool_args(req.arguments)?)
                .await,
        ),
        "write" => encode_tool_card(
            rt.run_write(
                &req.call_id,
                &req.session_id,
                grant_id,
                parse_tool_args(req.arguments)?,
                cancel,
            )
            .await,
        ),
        "edit" => encode_tool_card(
            rt.run_edit(
                &req.call_id,
                &req.session_id,
                grant_id,
                parse_tool_args(req.arguments)?,
                cancel,
            )
            .await,
        ),
        "bash" => encode_tool_card(
            rt.run_bash(
                &req.call_id,
                &req.session_id,
                grant_id,
                parse_tool_args(req.arguments)?,
                cancel,
            )
            .await,
        ),
        other => Err(format!("unknown coding tool `{other}`")),
    }
}

fn parse_tool_args<T: DeserializeOwned>(value: Value) -> Result<T, String> {
    serde_json::from_value(value).map_err(|err| format!("invalid tool arguments: {err}"))
}

fn encode_tool_card<T: Serialize>(result: Result<T, ToolDispatchError>) -> Result<Value, String> {
    let card = result.map_err(|err| err.to_string())?;
    serde_json::to_value(card).map_err(|err| err.to_string())
}

fn non_empty_grant(lease_id: &str) -> Option<&str> {
    if lease_id.is_empty() || lease_id == "work-default" {
        None
    } else {
        Some(lease_id)
    }
}
