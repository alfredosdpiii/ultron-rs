//! Workspace and thing discovery tools (`pi__things__workspace__things`, `pi__things__workspace__workspaces`).

use crate::things_admin::ShareRole;
use crate::turn::tools::{FnToolHandler, ThingToolRegistry, ToolDefinition, ToolDispatcher};
use crate::turn::types::{DEFAULT_TOOL_TIMEOUT_MS, TurnError};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::{Arc, RwLock};

pub const WORKSPACE_THINGS_TOOL: &str = "pi__things__workspace__things";
pub const WORKSPACE_WORKSPACES_TOOL: &str = "pi__things__workspace__workspaces";
pub const WORKSPACE_NAMESPACE: &str = "pi__things__workspace";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodemodeWorkspaceEntry {
    pub workspace: String,
    pub name: String,
    pub role: ShareRole,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodemodeThingEntry {
    pub thing: String,
    pub kind: String,
    pub workspace: String,
    pub in_effect: bool,
    pub from: String,
    pub may: Vec<String>,
}

/// Thread-safe registry of workspaces and things exposed to codemode scripts.
#[derive(Debug)]
pub struct WorkspaceCatalogStore {
    workspaces: RwLock<BTreeMap<String, CodemodeWorkspaceEntry>>,
    things: RwLock<Vec<CodemodeThingEntry>>,
}

impl Default for WorkspaceCatalogStore {
    fn default() -> Self {
        let mut workspaces = BTreeMap::new();
        workspaces.insert(
            "ws-default".to_owned(),
            CodemodeWorkspaceEntry {
                workspace: "ws-default".to_owned(),
                name: "Default Workspace".to_owned(),
                role: ShareRole::Admin,
            },
        );
        let things = vec![CodemodeThingEntry {
            thing: "thing-codemode-default".to_owned(),
            kind: "pi__harness__codemode".to_owned(),
            workspace: "ws-default".to_owned(),
            in_effect: true,
            from: "ws-default".to_owned(),
            may: vec!["read".to_owned(), "edit".to_owned()],
        }];
        Self {
            workspaces: RwLock::new(workspaces),
            things: RwLock::new(things),
        }
    }
}

impl WorkspaceCatalogStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn upsert_workspace(&self, record: CodemodeWorkspaceEntry) {
        if let Ok(mut guard) = self.workspaces.write() {
            guard.insert(record.workspace.clone(), record);
        }
    }

    pub fn add_thing(&self, record: CodemodeThingEntry) {
        if let Ok(mut guard) = self.things.write() {
            guard.push(record);
        }
    }

    pub fn list_workspaces(&self) -> Vec<CodemodeWorkspaceEntry> {
        self.workspaces.read().map_or_default(|g| g.values().cloned().collect())
    }

    pub fn list_things(&self, kind: Option<&str>, workspace: Option<&str>) -> Vec<CodemodeThingEntry> {
        let Ok(guard) = self.things.read() else {
            return Vec::new();
        };
        guard
            .iter()
            .filter(|t| kind.is_none_or(|k| t.kind == k) && workspace.is_none_or(|w| t.workspace == w))
            .cloned()
            .collect()
    }
}

fn register_things_tool(registry: &ThingToolRegistry, store: Arc<WorkspaceCatalogStore>) -> Result<(), TurnError> {
    if registry.definition(WORKSPACE_THINGS_TOOL).is_some() {
        return Ok(());
    }
    let def = ToolDefinition {
        name: WORKSPACE_THINGS_TOOL.to_owned(),
        namespace: WORKSPACE_NAMESPACE.to_owned(),
        description: "Lists things visible in a workspace, optionally filtered by kind or workspace".to_owned(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "kind": { "type": "string", "description": "Optional thing kind slug filter" },
                "workspace": { "type": "string", "description": "Optional workspace id filter" }
            },
            "additionalProperties": false
        }),
        required_role: ShareRole::Viewer,
        has_external_side_effect: false,
        default_timeout_ms: DEFAULT_TOOL_TIMEOUT_MS,
    };
    registry.register(
        def,
        Arc::new(FnToolHandler::new(move |req, _cancel| {
            let s = Arc::clone(&store);
            Box::pin(async move {
                let kind = req.arguments.get("kind").and_then(Value::as_str);
                let ws = req.arguments.get("workspace").and_then(Value::as_str);
                serde_json::to_value(s.list_things(kind, ws)).map_err(|e| format!("serialize things: {e}"))
            })
        })),
    )
}

fn register_workspaces_tool(registry: &ThingToolRegistry, store: Arc<WorkspaceCatalogStore>) -> Result<(), TurnError> {
    if registry.definition(WORKSPACE_WORKSPACES_TOOL).is_some() {
        return Ok(());
    }
    let def = ToolDefinition {
        name: WORKSPACE_WORKSPACES_TOOL.to_owned(),
        namespace: WORKSPACE_NAMESPACE.to_owned(),
        description: "Lists workspaces accessible to the caller with their effective roles".to_owned(),
        input_schema: json!({
            "type": "object",
            "properties": {},
            "additionalProperties": false
        }),
        required_role: ShareRole::Viewer,
        has_external_side_effect: false,
        default_timeout_ms: DEFAULT_TOOL_TIMEOUT_MS,
    };
    registry.register(
        def,
        Arc::new(FnToolHandler::new(move |_req, _cancel| {
            let s = Arc::clone(&store);
            Box::pin(async move {
                serde_json::to_value(s.list_workspaces()).map_err(|e| format!("serialize workspaces: {e}"))
            })
        })),
    )
}

/// Registers `pi__things__workspace__things` and `pi__things__workspace__workspaces` on `registry`.
pub fn register_workspace_tools(
    registry: &ThingToolRegistry,
    store: Arc<WorkspaceCatalogStore>,
) -> Result<(), TurnError> {
    register_things_tool(registry, Arc::clone(&store))?;
    register_workspaces_tool(registry, store)
}
