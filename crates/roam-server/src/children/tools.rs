//! Subagent delegation tools registered on `ThingToolRegistry`.

use super::manager::ChildDelegationManager;
use super::types::StartChildRequest;
use crate::things_admin::ShareRole;
use crate::turn::{FnToolHandler, ThingToolRegistry, ToolCallRequest, ToolDefinition, ToolDispatcher, TurnError};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::sync::Arc;

pub const START_SUBAGENT_TOOL: &str = "start_subagent";
pub const SUBAGENT_PROGRESS_TOOL: &str = "subagent_progress";
pub const COLLECT_SUBAGENT_TOOL: &str = "collect_subagent";
pub const CANCEL_SUBAGENT_TOOL: &str = "cancel_subagent";

fn extract_string_set(val: Option<&Value>) -> BTreeSet<String> {
    val.and_then(Value::as_array).map_or_default(|arr| {
        arr.iter()
            .filter_map(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .collect()
    })
}

fn parse_start_request(req: &ToolCallRequest) -> StartChildRequest {
    let args = &req.arguments;
    StartChildRequest {
        parent_session_id: req.session_id.clone(),
        name: args.get("name").and_then(Value::as_str).unwrap_or("").to_owned(),
        task: args.get("task").and_then(Value::as_str).unwrap_or("").to_owned(),
        parent_grants: extract_string_set(args.get("parentGrants")),
        scope_grants: extract_string_set(args.get("scopeGrants")),
        lease_epoch: Some(req.caller_access.epoch),
        max_depth: None,
        timeout_ms: args.get("timeoutMs").and_then(Value::as_u64),
        forked_from_entry_id: args
            .get("forkedFromEntryId")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned),
        root_session_id: None,
        ancestors: Vec::new(),
        parent_depth: 0,
        child_id: None,
    }
}

pub fn register_subagent_tools(
    registry: &ThingToolRegistry,
    manager: Arc<ChildDelegationManager>,
) -> Result<(), TurnError> {
    register_start_tool(registry, Arc::clone(&manager))?;
    register_progress_tool(registry, Arc::clone(&manager))?;
    register_collect_tool(registry, Arc::clone(&manager))?;
    register_cancel_tool(registry, manager)?;
    Ok(())
}

fn register_start_tool(registry: &ThingToolRegistry, mgr: Arc<ChildDelegationManager>) -> Result<(), TurnError> {
    let def = ToolDefinition {
        name: START_SUBAGENT_TOOL.to_owned(),
        namespace: "pi.subagents".to_owned(),
        description: "Start a scoped child subagent under the current session lease with narrower authority."
            .to_owned(),
        input_schema: json!({
            "type": "object",
            "required": ["name", "task"],
            "properties": {
                "name": { "type": "string" },
                "task": { "type": "string" },
                "parentGrants": { "type": "array", "items": { "type": "string" } },
                "scopeGrants": { "type": "array", "items": { "type": "string" } },
                "timeoutMs": { "type": "integer" },
                "forkedFromEntryId": { "type": "string" }
            }
        }),
        required_role: ShareRole::Editor,
        has_external_side_effect: false,
        default_timeout_ms: 15_000,
    };
    let handler = Arc::new(FnToolHandler::new(move |req, _cancel| {
        let mgr = Arc::clone(&mgr);
        Box::pin(async move {
            let start_req = parse_start_request(&req);
            let handle = mgr.start_child(start_req).map_err(|err| err.to_string())?;
            serde_json::to_value(handle).map_err(|err| err.to_string())
        })
    }));
    registry.register(def, handler)
}

fn register_progress_tool(registry: &ThingToolRegistry, mgr: Arc<ChildDelegationManager>) -> Result<(), TurnError> {
    let def = ToolDefinition {
        name: SUBAGENT_PROGRESS_TOOL.to_owned(),
        namespace: "pi.subagents".to_owned(),
        description: "Inspect status, elapsed time, and active tool progress for a scoped child subagent.".to_owned(),
        input_schema: json!({
            "type": "object",
            "required": ["childId"],
            "properties": {
                "childId": { "type": "string" }
            }
        }),
        required_role: ShareRole::Viewer,
        has_external_side_effect: false,
        default_timeout_ms: 5_000,
    };
    let handler = Arc::new(FnToolHandler::new(move |req, _cancel| {
        let mgr = Arc::clone(&mgr);
        Box::pin(async move {
            let child_id = req.arguments.get("childId").and_then(Value::as_str).unwrap_or("");
            let view = mgr.progress(child_id).map_err(|err| err.to_string())?;
            serde_json::to_value(view).map_err(|err| err.to_string())
        })
    }));
    registry.register(def, handler)
}

fn register_collect_tool(registry: &ThingToolRegistry, mgr: Arc<ChildDelegationManager>) -> Result<(), TurnError> {
    let def = ToolDefinition {
        name: COLLECT_SUBAGENT_TOOL.to_owned(),
        namespace: "pi.subagents".to_owned(),
        description: "Idempotently collect the terminal result reference of a scoped child subagent.".to_owned(),
        input_schema: json!({
            "type": "object",
            "required": ["childId"],
            "properties": {
                "childId": { "type": "string" }
            }
        }),
        required_role: ShareRole::Viewer,
        has_external_side_effect: false,
        default_timeout_ms: 5_000,
    };
    let handler = Arc::new(FnToolHandler::new(move |req, _cancel| {
        let mgr = Arc::clone(&mgr);
        Box::pin(async move {
            let child_id = req.arguments.get("childId").and_then(Value::as_str).unwrap_or("");
            let res = mgr.collect(child_id).map_err(|err| err.to_string())?;
            serde_json::to_value(res).map_err(|err| err.to_string())
        })
    }));
    registry.register(def, handler)
}

fn register_cancel_tool(registry: &ThingToolRegistry, mgr: Arc<ChildDelegationManager>) -> Result<(), TurnError> {
    let def = ToolDefinition {
        name: CANCEL_SUBAGENT_TOOL.to_owned(),
        namespace: "pi.subagents".to_owned(),
        description: "Cancel a running child subagent and any nested descendants.".to_owned(),
        input_schema: json!({
            "type": "object",
            "required": ["childId"],
            "properties": {
                "childId": { "type": "string" },
                "reason": { "type": "string" }
            }
        }),
        required_role: ShareRole::Editor,
        has_external_side_effect: false,
        default_timeout_ms: 5_000,
    };
    let handler = Arc::new(FnToolHandler::new(move |req, _cancel| {
        let mgr = Arc::clone(&mgr);
        Box::pin(async move {
            let child_id = req.arguments.get("childId").and_then(Value::as_str).unwrap_or("");
            let reason = req
                .arguments
                .get("reason")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned);
            let res = mgr.cancel_child(child_id, reason).map_err(|err| err.to_string())?;
            serde_json::to_value(res).map_err(|err| err.to_string())
        })
    }));
    registry.register(def, handler)
}
