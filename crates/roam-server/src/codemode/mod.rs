//! Server integration bridging `roam-codemode` (`quickjs-wasi` over `wasmtime`) onto
//! `PR-26`'s `ToolDispatcher` / `ThingToolRegistry`, `ThingHarness`, and authenticated HTTP routes.

pub mod http;
pub mod workspace;

use crate::things_admin::ShareRole;
use crate::turn::driver::TurnDriver;
use crate::turn::storage::RoamSessionStorage;
use crate::turn::tools::{
    FnToolHandler, SessionAccessContext, ThingToolRegistry, ToolCallRequest, ToolDefinition, ToolDispatcher,
};
use crate::turn::types::{DEFAULT_TOOL_TIMEOUT_MS, ToolCallOutcome, TurnError};
use roam_codemode::{
    BoxFuture, CodemodeCallStatus, CodemodeError, CodemodeExecutionRequest, CodemodeExecutionResult,
    CodemodeHostBridge, CodemodeLimits, CodemodeOutputHandle, CodemodeToolCallInput, CodemodeToolCallReply,
    CodemodeToolSpec, NamespaceCatalog, QuickJsWasmEngine,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::{Arc, RwLock};
use tokio::sync::watch;

pub use http::{
    CODEMODE_CANCEL_PATH, CODEMODE_CATALOG_PATH, CODEMODE_DISCOVER_PATH, CODEMODE_EXECUTE_PATH, mount_codemode_routes,
};
pub use workspace::{
    CodemodeThingEntry, CodemodeWorkspaceEntry, WORKSPACE_NAMESPACE, WORKSPACE_THINGS_TOOL, WORKSPACE_WORKSPACES_TOOL,
    WorkspaceCatalogStore, register_workspace_tools,
};

pub const CODEMODE_TOOL_NAME: &str = "codemode";
pub const CODEMODE_NAMESPACE: &str = "pi__harness__codemode";

/// Bridges `roam-codemode` host calls onto `PR-26`'s unified `ToolDispatcher` chokepoint.
pub struct DispatcherCodemodeBridge {
    registry: Arc<ThingToolRegistry>,
    storage: Arc<RoamSessionStorage>,
    access: SessionAccessContext,
    namespace_descriptions: BTreeMap<String, String>,
}

impl DispatcherCodemodeBridge {
    pub fn new(
        registry: Arc<ThingToolRegistry>,
        storage: Arc<RoamSessionStorage>,
        access: SessionAccessContext,
    ) -> Self {
        let mut namespace_descriptions = BTreeMap::new();
        namespace_descriptions.insert(
            WORKSPACE_NAMESPACE.to_owned(),
            "Workspace and thing discovery helpers (`things`, `workspaces`)".to_owned(),
        );
        namespace_descriptions.insert("thingTools".to_owned(), "Core built-in thingTools actions".to_owned());
        Self {
            registry,
            storage,
            access,
            namespace_descriptions,
        }
    }
}

fn outcome_error_message(outcome: &ToolCallOutcome) -> String {
    match outcome {
        ToolCallOutcome::Denied { reason } => format!("denied: {reason}"),
        ToolCallOutcome::ValidationFailed { errors } => format!("validation failed: {}", errors.join("; ")),
        ToolCallOutcome::TimedOut { deadline_ms } => format!("tool timed out after {deadline_ms} ms"),
        ToolCallOutcome::AmbiguousSideEffect { call_id, reason } => {
            format!("ambiguous side effect ({call_id}): {reason}")
        }
        ToolCallOutcome::Failed { error } => error.clone(),
        ToolCallOutcome::Cancelled { reason } => reason.clone(),
        ToolCallOutcome::Succeeded { .. } => String::new(),
    }
}

fn outcome_to_reply(session_id: &str, outcome: ToolCallOutcome) -> CodemodeToolCallReply {
    match outcome {
        ToolCallOutcome::Succeeded { output, output_ref, .. } => CodemodeToolCallReply {
            status: CodemodeCallStatus::Ok,
            value: Some(output),
            error_message: None,
            nested_status: Some("succeeded".to_owned()),
            output_handle: output_ref.map(|r| CodemodeOutputHandle {
                ref_id: r.digest,
                receiver_session_id: session_id.to_owned(),
                byte_len: r.byte_len,
                preview: r.preview,
                status: "spilled".to_owned(),
            }),
        },
        ToolCallOutcome::Cancelled { reason } => CodemodeToolCallReply::cancelled(reason),
        other => CodemodeToolCallReply {
            status: CodemodeCallStatus::Error,
            value: None,
            error_message: Some(outcome_error_message(&other)),
            nested_status: Some(other.status_label().to_owned()),
            output_handle: None,
        },
    }
}

impl CodemodeHostBridge for DispatcherCodemodeBridge {
    fn tools(&self) -> Vec<CodemodeToolSpec> {
        self.registry
            .definitions()
            .into_iter()
            .filter(|def| def.name != CODEMODE_TOOL_NAME)
            .map(|def| CodemodeToolSpec {
                name: def.name,
                namespace: def.namespace,
                description: def.description,
                input_schema: Some(def.input_schema),
                output_schema: None,
            })
            .collect()
    }

    fn namespace_descriptions(&self) -> BTreeMap<String, String> {
        self.namespace_descriptions.clone()
    }

    fn invoke<'a>(
        &'a self,
        input: CodemodeToolCallInput,
        cancel: watch::Receiver<bool>,
    ) -> BoxFuture<'a, CodemodeToolCallReply> {
        let registry = Arc::clone(&self.registry);
        let storage = Arc::clone(&self.storage);
        let access = self.access.clone();
        Box::pin(async move {
            let req = ToolCallRequest {
                call_id: input.call_id,
                turn_id: input.turn_id,
                session_id: input.session_id.clone(),
                tool_name: input.tool_name,
                arguments: input.argument.unwrap_or_else(|| json!({})),
                caller_access: access,
                deadline_ms: None,
            };
            let outcome = registry.dispatch(&storage, req, cancel).await;
            outcome_to_reply(&input.session_id, outcome)
        })
    }
}

/// Shared `quickjs-wasi` codemode runtime owned by `roam-server`.
pub struct RoamCodemodeRuntime {
    engine: Arc<QuickJsWasmEngine>,
    workspaces: Arc<WorkspaceCatalogStore>,
    active_cancels: RwLock<BTreeMap<String, watch::Sender<bool>>>,
}

impl RoamCodemodeRuntime {
    pub fn new() -> Result<Self, CodemodeError> {
        Ok(Self {
            engine: Arc::new(QuickJsWasmEngine::new()?),
            workspaces: Arc::new(WorkspaceCatalogStore::new()),
            active_cancels: RwLock::new(BTreeMap::new()),
        })
    }

    pub fn workspaces(&self) -> &Arc<WorkspaceCatalogStore> {
        &self.workspaces
    }

    pub fn catalog_for(&self, driver: &TurnDriver) -> NamespaceCatalog {
        let bridge = DispatcherCodemodeBridge::new(
            Arc::clone(driver.tools()),
            driver.storage(),
            SessionAccessContext::default(),
        );
        NamespaceCatalog::from_tools(&bridge.tools(), &bridge.namespace_descriptions())
    }

    pub fn cancel_session(&self, session_id: &str) -> bool {
        let Ok(guard) = self.active_cancels.read() else {
            return false;
        };
        guard.get(session_id).is_some_and(|tx| tx.send(true).is_ok())
    }

    pub async fn execute_for_driver(
        &self,
        driver: &TurnDriver,
        access: SessionAccessContext,
        turn_id: String,
        source: String,
        store_snapshot: BTreeMap<String, Value>,
        limits: CodemodeLimits,
    ) -> CodemodeExecutionResult {
        let session_id = driver.session_id().to_owned();
        let (tx, rx) = watch::channel(false);
        if let Ok(mut guard) = self.active_cancels.write() {
            guard.insert(session_id.clone(), tx);
        }
        let bridge = Arc::new(DispatcherCodemodeBridge::new(
            Arc::clone(driver.tools()),
            driver.storage(),
            access,
        ));
        let req = CodemodeExecutionRequest {
            session_id: session_id.clone(),
            turn_id,
            source,
            store_snapshot,
            limits,
        };
        let result = self.engine.execute(req, bridge, rx).await;
        if let Ok(mut guard) = self.active_cancels.write() {
            guard.remove(&session_id);
        }
        result
    }
}

fn limits_from_args(args: &Value) -> CodemodeLimits {
    let mut limits = CodemodeLimits::default();
    if let Some(f) = args.get("maxFuel").and_then(Value::as_u64) {
        limits.max_fuel = f;
    }
    if let Some(w) = args.get("wallClockMs").and_then(Value::as_u64) {
        limits.wall_clock_ms = w;
    }
    if let Some(m) = args
        .get("maxMemoryBytes")
        .and_then(Value::as_u64)
        .and_then(|v| usize::try_from(v).ok())
    {
        limits.max_memory_bytes = m;
    }
    limits
}

/// Registers workspace discovery tools and the `codemode` execution tool on `driver`.
pub fn register_codemode_tools(driver: &TurnDriver, runtime: Arc<RoamCodemodeRuntime>) -> Result<(), TurnError> {
    register_workspace_tools(driver.tools(), Arc::clone(runtime.workspaces()))?;
    if driver.tools().definition(CODEMODE_TOOL_NAME).is_some() {
        return Ok(());
    }
    let registry = Arc::clone(driver.tools());
    let storage = driver.storage();
    let engine = Arc::clone(&runtime.engine);
    let def = ToolDefinition {
        name: CODEMODE_TOOL_NAME.to_owned(),
        namespace: CODEMODE_NAMESPACE.to_owned(),
        description: "Executes an isolated JavaScript codemode script inside quickjs-wasi".to_owned(),
        input_schema: json!({
            "type": "object",
            "required": ["code"],
            "properties": {
                "code": { "type": "string", "description": "JavaScript source to run" },
                "maxFuel": { "type": "integer" },
                "wallClockMs": { "type": "integer" },
                "maxMemoryBytes": { "type": "integer" }
            },
            "additionalProperties": false
        }),
        required_role: ShareRole::Editor,
        has_external_side_effect: false,
        default_timeout_ms: DEFAULT_TOOL_TIMEOUT_MS,
    };
    driver.tools().register(
        def,
        Arc::new(FnToolHandler::new(move |req, cancel| {
            let (reg, st, eng) = (Arc::clone(&registry), Arc::clone(&storage), Arc::clone(&engine));
            Box::pin(async move {
                let code = req
                    .arguments
                    .get("code")
                    .and_then(Value::as_str)
                    .ok_or_else(|| "codemode requires string `code`".to_owned())?
                    .to_owned();
                let limits = limits_from_args(&req.arguments);
                let bridge = Arc::new(DispatcherCodemodeBridge::new(reg, st, req.caller_access));
                let exec = eng
                    .execute(
                        CodemodeExecutionRequest {
                            session_id: req.session_id,
                            turn_id: req.turn_id,
                            source: code,
                            store_snapshot: BTreeMap::new(),
                            limits,
                        },
                        bridge,
                        cancel,
                    )
                    .await;
                serde_json::to_value(exec).map_err(|e| format!("serialize codemode result: {e}"))
            })
        })),
    )
}
