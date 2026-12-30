//! Agent-to-agent network tools registered on `ThingToolRegistry`.

use super::manager::AgentBrokerManager;
use super::types::{ReplyMessageRequest, SendMessageRequest, StopAgentRequest, UpdateInboxRequest};
use crate::things_admin::ShareRole;
use crate::turn::{FnToolHandler, ThingToolRegistry, ToolCallRequest, ToolDefinition, ToolDispatcher, TurnError};
use serde_json::{Value, json};
use std::sync::Arc;

pub const AGENT_NETWORK_LIST_TOOL: &str = "agent_network_list";
pub const AGENT_MESSAGE_TOOL: &str = "agent_message";
pub const AGENT_ASK_TOOL: &str = "agent_ask";
pub const AGENT_REPLY_TOOL: &str = "agent_reply";
pub const AGENT_STOP_TOOL: &str = "agent_stop";
pub const AGENT_INBOX_SET_TOOL: &str = "agent_inbox_set";

const NAMESPACE: &str = "pi.agent-to-agent";

pub fn register_agent_network_tools(
    registry: &ThingToolRegistry,
    manager: Arc<AgentBrokerManager>,
) -> Result<(), TurnError> {
    register_list_tool(registry, Arc::clone(&manager))?;
    register_message_tool(registry, Arc::clone(&manager))?;
    register_ask_tool(registry, Arc::clone(&manager))?;
    register_reply_tool(registry, Arc::clone(&manager))?;
    register_stop_tool(registry, Arc::clone(&manager))?;
    register_inbox_tool(registry, manager)?;
    Ok(())
}

fn str_arg(req: &ToolCallRequest, key: &str) -> String {
    req.arguments.get(key).and_then(Value::as_str).unwrap_or("").to_owned()
}

fn opt_str_arg(req: &ToolCallRequest, key: &str) -> Option<String> {
    req.arguments.get(key).and_then(Value::as_str).map(ToOwned::to_owned)
}

fn register_list_tool(registry: &ThingToolRegistry, mgr: Arc<AgentBrokerManager>) -> Result<(), TurnError> {
    let def = ToolDefinition {
        name: AGENT_NETWORK_LIST_TOOL.to_owned(),
        namespace: NAMESPACE.to_owned(),
        description: "List authorized peer sessions reachable in the caller's agent network.".to_owned(),
        input_schema: json!({ "type": "object", "properties": {} }),
        required_role: ShareRole::Viewer,
        has_external_side_effect: false,
        default_timeout_ms: 5_000,
    };
    let handler = Arc::new(FnToolHandler::new(move |req, _cancel| {
        let mgr = Arc::clone(&mgr);
        Box::pin(async move {
            let res = mgr.list_peers(&req.session_id).map_err(|err| err.to_string())?;
            serde_json::to_value(res).map_err(|err| err.to_string())
        })
    }));
    registry.register(def, handler)
}

fn register_message_tool(registry: &ThingToolRegistry, mgr: Arc<AgentBrokerManager>) -> Result<(), TurnError> {
    let def = ToolDefinition {
        name: AGENT_MESSAGE_TOOL.to_owned(),
        namespace: NAMESPACE.to_owned(),
        description: "Send a durable message to an authorized peer session in the shared agent network.".to_owned(),
        input_schema: json!({
            "type": "object",
            "required": ["recipientSessionId", "payload"],
            "properties": {
                "recipientSessionId": { "type": "string" },
                "payload": { "type": "string" },
                "correlationId": { "type": "string" }
            }
        }),
        required_role: ShareRole::Editor,
        has_external_side_effect: false,
        default_timeout_ms: 10_000,
    };
    let handler = Arc::new(FnToolHandler::new(move |req, _cancel| {
        let mgr = Arc::clone(&mgr);
        Box::pin(async move {
            let send_req = SendMessageRequest {
                sender_session_id: req.session_id.clone(),
                recipient_session_id: str_arg(&req, "recipientSessionId"),
                payload: str_arg(&req, "payload"),
                correlation_id: opt_str_arg(&req, "correlationId"),
            };
            let msg = mgr.send_message(send_req).await.map_err(|err| err.to_string())?;
            serde_json::to_value(msg).map_err(|err| err.to_string())
        })
    }));
    registry.register(def, handler)
}

fn register_ask_tool(registry: &ThingToolRegistry, mgr: Arc<AgentBrokerManager>) -> Result<(), TurnError> {
    let def = ToolDefinition {
        name: AGENT_ASK_TOOL.to_owned(),
        namespace: NAMESPACE.to_owned(),
        description: "Ask an authorized peer session a correlated question, rejecting cycles.".to_owned(),
        input_schema: json!({
            "type": "object",
            "required": ["recipientSessionId", "payload"],
            "properties": {
                "recipientSessionId": { "type": "string" },
                "payload": { "type": "string" },
                "correlationId": { "type": "string" }
            }
        }),
        required_role: ShareRole::Editor,
        has_external_side_effect: false,
        default_timeout_ms: 10_000,
    };
    let handler = Arc::new(FnToolHandler::new(move |req, _cancel| {
        let mgr = Arc::clone(&mgr);
        Box::pin(async move {
            let ask_req = SendMessageRequest {
                sender_session_id: req.session_id.clone(),
                recipient_session_id: str_arg(&req, "recipientSessionId"),
                payload: str_arg(&req, "payload"),
                correlation_id: opt_str_arg(&req, "correlationId"),
            };
            let msg = mgr.ask(ask_req).await.map_err(|err| err.to_string())?;
            serde_json::to_value(msg).map_err(|err| err.to_string())
        })
    }));
    registry.register(def, handler)
}

fn register_reply_tool(registry: &ThingToolRegistry, mgr: Arc<AgentBrokerManager>) -> Result<(), TurnError> {
    let def = ToolDefinition {
        name: AGENT_REPLY_TOOL.to_owned(),
        namespace: NAMESPACE.to_owned(),
        description: "Reply once to an open correlated ask from another session.".to_owned(),
        input_schema: json!({
            "type": "object",
            "required": ["correlationId", "payload"],
            "properties": {
                "correlationId": { "type": "string" },
                "payload": { "type": "string" }
            }
        }),
        required_role: ShareRole::Editor,
        has_external_side_effect: false,
        default_timeout_ms: 10_000,
    };
    let handler = Arc::new(FnToolHandler::new(move |req, _cancel| {
        let mgr = Arc::clone(&mgr);
        Box::pin(async move {
            let reply_req = ReplyMessageRequest {
                sender_session_id: req.session_id.clone(),
                correlation_id: str_arg(&req, "correlationId"),
                payload: str_arg(&req, "payload"),
            };
            let msg = mgr.reply(reply_req).await.map_err(|err| err.to_string())?;
            serde_json::to_value(msg).map_err(|err| err.to_string())
        })
    }));
    registry.register(def, handler)
}

fn register_stop_tool(registry: &ThingToolRegistry, mgr: Arc<AgentBrokerManager>) -> Result<(), TurnError> {
    let def = ToolDefinition {
        name: AGENT_STOP_TOOL.to_owned(),
        namespace: NAMESPACE.to_owned(),
        description: "Stop an authorized peer session worker and withdraw its queued agent messages.".to_owned(),
        input_schema: json!({
            "type": "object",
            "required": ["recipientSessionId"],
            "properties": {
                "recipientSessionId": { "type": "string" },
                "reason": { "type": "string" }
            }
        }),
        required_role: ShareRole::Editor,
        has_external_side_effect: true,
        default_timeout_ms: 10_000,
    };
    let handler = Arc::new(FnToolHandler::new(move |req, _cancel| {
        let mgr = Arc::clone(&mgr);
        Box::pin(async move {
            let stop_req = StopAgentRequest {
                sender_session_id: req.session_id.clone(),
                recipient_session_id: str_arg(&req, "recipientSessionId"),
                reason: opt_str_arg(&req, "reason"),
            };
            let res = mgr.stop_agent(stop_req).await.map_err(|err| err.to_string())?;
            serde_json::to_value(res).map_err(|err| err.to_string())
        })
    }));
    registry.register(def, handler)
}

fn register_inbox_tool(registry: &ThingToolRegistry, mgr: Arc<AgentBrokerManager>) -> Result<(), TurnError> {
    let def = ToolDefinition {
        name: AGENT_INBOX_SET_TOOL.to_owned(),
        namespace: NAMESPACE.to_owned(),
        description: "Update inbox enabled, hold, or replies-only settings for a session.".to_owned(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "sessionId": { "type": "string" },
                "enabled": { "type": "boolean" },
                "held": { "type": "boolean" },
                "repliesOnly": { "type": "boolean" }
            }
        }),
        required_role: ShareRole::Editor,
        has_external_side_effect: false,
        default_timeout_ms: 10_000,
    };
    let handler = Arc::new(FnToolHandler::new(move |req, _cancel| {
        let mgr = Arc::clone(&mgr);
        Box::pin(async move {
            let session_id = opt_str_arg(&req, "sessionId").unwrap_or_else(|| req.session_id.clone());
            let update_req = UpdateInboxRequest {
                session_id,
                enabled: req.arguments.get("enabled").and_then(Value::as_bool),
                held: req.arguments.get("held").and_then(Value::as_bool),
                replies_only: req.arguments.get("repliesOnly").and_then(Value::as_bool),
            };
            let (inbox, released) = mgr.set_inbox(update_req).await.map_err(|err| err.to_string())?;
            Ok(json!({ "inbox": inbox, "releasedMessages": released }))
        })
    }));
    registry.register(def, handler)
}
