//! Agent tools (`open`, `list`, `withdraw`) registered on `ThingToolRegistry`.

use super::manager::PortForwardManager;
use super::types::{ForwardVisibility, OpenForwardRequest};
use crate::things_admin::ShareRole;
use crate::turn::tools::{FnToolHandler, ThingToolRegistry, ToolDefinition, ToolDispatcher};
use crate::turn::types::TurnError;
use serde_json::{Value, json};
use std::sync::Arc;

pub const PORTS_TOOL_NAMESPACE: &str = "pi.ports.forwards";
pub const PORTS_OPEN_TOOL: &str = "pi__ports__forwards__open";
pub const PORTS_LIST_TOOL: &str = "pi__ports__forwards__list";
pub const PORTS_WITHDRAW_TOOL: &str = "pi__ports__forwards__withdraw";

pub fn register_port_tools(registry: &ThingToolRegistry, manager: Arc<PortForwardManager>) -> Result<(), TurnError> {
    register_open_tool(registry, Arc::clone(&manager))?;
    register_list_tool(registry, Arc::clone(&manager))?;
    register_withdraw_tool(registry, manager)?;
    Ok(())
}

fn register_open_tool(registry: &ThingToolRegistry, manager: Arc<PortForwardManager>) -> Result<(), TurnError> {
    let def = ToolDefinition {
        name: PORTS_OPEN_TOOL.to_owned(),
        namespace: PORTS_TOOL_NAMESPACE.to_owned(),
        description: "Open a scoped port forward for a target host and port on a machine.".to_owned(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "machineId": { "type": "string" },
                "targetHost": { "type": "string" },
                "targetPort": { "type": "integer", "minimum": 1, "maximum": 65535 },
                "preferredPublicAddr": { "type": "string" },
                "visibility": { "type": "string", "enum": ["private", "public"] },
                "publicExposureConfirmed": { "type": "boolean" },
                "name": { "type": "string" },
                "carrierId": { "type": "string" }
            },
            "required": ["targetPort"]
        }),
        required_role: ShareRole::Editor,
        has_external_side_effect: true,
        default_timeout_ms: 10_000,
    };

    registry.register(
        def,
        Arc::new(FnToolHandler::new(move |req, _cancel| {
            let mgr = Arc::clone(&manager);
            Box::pin(async move {
                let args = &req.arguments;
                let port = args
                    .get("targetPort")
                    .or_else(|| args.get("port"))
                    .and_then(Value::as_u64)
                    .and_then(|v| u16::try_from(v).ok())
                    .ok_or_else(|| "missing or invalid targetPort".to_owned())?;
                let open_req = OpenForwardRequest {
                    owner_id: req.caller_access.person_id,
                    machine_id: args
                        .get("machineId")
                        .and_then(Value::as_str)
                        .unwrap_or("local")
                        .to_owned(),
                    target_host: args
                        .get("targetHost")
                        .and_then(Value::as_str)
                        .unwrap_or("127.0.0.1")
                        .to_owned(),
                    target_port: port,
                    preferred_public_addr: args
                        .get("preferredPublicAddr")
                        .and_then(Value::as_str)
                        .map(ToOwned::to_owned),
                    visibility: match args.get("visibility").and_then(Value::as_str) {
                        Some("public") => ForwardVisibility::Public,
                        _ => ForwardVisibility::Private,
                    },
                    public_exposure_confirmed: args
                        .get("publicExposureConfirmed")
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                    name: args.get("name").and_then(Value::as_str).map(ToOwned::to_owned),
                    carrier_id: args.get("carrierId").and_then(Value::as_str).map(ToOwned::to_owned),
                };
                let fwd = mgr.open_forward(open_req).map_err(|e| e.to_string())?;
                serde_json::to_value(&fwd).map_err(|e| e.to_string())
            })
        })),
    )
}

fn register_list_tool(registry: &ThingToolRegistry, manager: Arc<PortForwardManager>) -> Result<(), TurnError> {
    let def = ToolDefinition {
        name: PORTS_LIST_TOOL.to_owned(),
        namespace: PORTS_TOOL_NAMESPACE.to_owned(),
        description: "List active port forwards and carrier availability.".to_owned(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "machineId": { "type": "string" },
                "includeWithdrawn": { "type": "boolean" }
            }
        }),
        required_role: ShareRole::Viewer,
        has_external_side_effect: false,
        default_timeout_ms: 5_000,
    };

    registry.register(
        def,
        Arc::new(FnToolHandler::new(move |req, _cancel| {
            let mgr = Arc::clone(&manager);
            Box::pin(async move {
                let machine = req.arguments.get("machineId").and_then(Value::as_str);
                let include_withdrawn = req
                    .arguments
                    .get("includeWithdrawn")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let forwards = mgr.list_forwards(machine, include_withdrawn);
                let carriers = mgr.carriers().list();
                Ok(json!({ "forwards": forwards, "carriers": carriers }))
            })
        })),
    )
}

fn register_withdraw_tool(registry: &ThingToolRegistry, manager: Arc<PortForwardManager>) -> Result<(), TurnError> {
    let def = ToolDefinition {
        name: PORTS_WITHDRAW_TOOL.to_owned(),
        namespace: PORTS_TOOL_NAMESPACE.to_owned(),
        description: "Withdraw an active port forward and close all live traffic.".to_owned(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "forwardId": { "type": "string" }
            },
            "required": ["forwardId"]
        }),
        required_role: ShareRole::Editor,
        has_external_side_effect: true,
        default_timeout_ms: 5_000,
    };

    registry.register(
        def,
        Arc::new(FnToolHandler::new(move |req, _cancel| {
            let mgr = Arc::clone(&manager);
            Box::pin(async move {
                let fid = req
                    .arguments
                    .get("forwardId")
                    .and_then(Value::as_str)
                    .ok_or_else(|| "missing forwardId".to_owned())?;
                let withdrawn = mgr.withdraw_forward(fid).map_err(|e| e.to_string())?;
                serde_json::to_value(&withdrawn).map_err(|e| e.to_string())
            })
        })),
    )
}
