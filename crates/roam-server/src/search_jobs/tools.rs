use super::service::{ContextReadRequest, ContextSearchRequest, SearchJobsService};
use crate::things_admin::ShareRole;
use crate::turn::{FnToolHandler, ThingToolRegistry, ToolDefinition, ToolDispatcher, TurnError};
use serde_json::json;
use std::sync::Arc;

pub const CONTEXT_SEARCH_HISTORY_TOOL: &str = "context_search_history";
pub const CONTEXT_READ_MESSAGE_TOOL: &str = "context_read_message";

pub fn register_context_tools(registry: &ThingToolRegistry, service: Arc<SearchJobsService>) -> Result<(), TurnError> {
    register_context_search_history(registry, Arc::clone(&service))?;
    register_context_read_message(registry, service)?;
    Ok(())
}

fn register_context_search_history(
    registry: &ThingToolRegistry,
    service: Arc<SearchJobsService>,
) -> Result<(), TurnError> {
    registry.register(
        ToolDefinition {
            name: CONTEXT_SEARCH_HISTORY_TOOL.to_owned(),
            namespace: "pi.context".to_owned(),
            description: "Search earlier messages in this agent's own authorized session history".to_owned(),
            input_schema: json!({
                "type": "object",
                "required": ["query"],
                "properties": {
                    "query": { "type": "string" },
                    "sessionId": { "type": "string" },
                    "beforeEntryId": { "type": "string" },
                    "beforeSeq": { "type": "integer", "minimum": 1 },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 20 }
                },
                "additionalProperties": false
            }),
            required_role: ShareRole::Viewer,
            has_external_side_effect: false,
            default_timeout_ms: 5_000,
        },
        Arc::new(FnToolHandler::new(move |req, _cancel| {
            let service = Arc::clone(&service);
            Box::pin(async move {
                let parsed: ContextSearchRequest = serde_json::from_value(req.arguments)
                    .map_err(|e| format!("invalid context_search_history arguments: {e}"))?;
                let live_auth = service
                    .resolve_live_auth_for_person(&req.caller_access.person_id)
                    .map_err(|e| e.to_string())?;
                let res = service
                    .context_search_history(&req.session_id, &live_auth, &parsed)
                    .map_err(|e| e.to_string())?;
                serde_json::to_value(res).map_err(|e| e.to_string())
            })
        })),
    )
}

fn register_context_read_message(
    registry: &ThingToolRegistry,
    service: Arc<SearchJobsService>,
) -> Result<(), TurnError> {
    registry.register(
        ToolDefinition {
            name: CONTEXT_READ_MESSAGE_TOOL.to_owned(),
            namespace: "pi.context".to_owned(),
            description: "Read earlier messages by stable reference, range, or tail in this agent's own session"
                .to_owned(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "sessionId": { "type": "string" },
                    "mode": { "type": "string", "enum": ["items", "range", "tail"] },
                    "entryRef": { "type": "string" },
                    "entries": { "type": "array", "items": { "type": "string" } },
                    "around": { "type": "integer", "minimum": 0, "maximum": 5 },
                    "fromSeq": { "type": "integer", "minimum": 0 },
                    "toSeq": { "type": "integer", "minimum": 0 },
                    "beforeSeq": { "type": "integer", "minimum": 1 },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 50 },
                    "count": { "type": "integer", "minimum": 1, "maximum": 20 }
                },
                "additionalProperties": false
            }),
            required_role: ShareRole::Viewer,
            has_external_side_effect: false,
            default_timeout_ms: 5_000,
        },
        Arc::new(FnToolHandler::new(move |req, _cancel| {
            let service = Arc::clone(&service);
            Box::pin(async move {
                let parsed: ContextReadRequest = serde_json::from_value(req.arguments)
                    .map_err(|e| format!("invalid context_read_message arguments: {e}"))?;
                let live_auth = service
                    .resolve_live_auth_for_person(&req.caller_access.person_id)
                    .map_err(|e| e.to_string())?;
                let res = service
                    .context_read_message(&req.session_id, &live_auth, &parsed)
                    .map_err(|e| e.to_string())?;
                serde_json::to_value(res).map_err(|e| e.to_string())
            })
        })),
    )
}
