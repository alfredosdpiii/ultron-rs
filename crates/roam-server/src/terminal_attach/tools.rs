use super::manager::TerminalManager;
use super::types::{OpenTerminalRequest, TerminalError};
use crate::identity::wall_now_ms;
use crate::things_admin::ShareRole;
use crate::turn::{DEFAULT_TOOL_TIMEOUT_MS, FnToolHandler, ToolCallRequest, ToolDefinition, ToolDispatcher, TurnError};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::Arc;
use tokio::sync::watch;

pub const TERMINALS_TOOLS_NAMESPACE: &str = "pi.terminals";

pub const TERMINAL_TOOL_NAMES: &[&str] = &[
    "terminal_open",
    "terminal_write",
    "terminal_read",
    "terminal_resize",
    "terminal_list",
    "terminal_close",
];

fn tool_def(
    name: &str,
    description: &str,
    input_schema: Value,
    required_role: ShareRole,
    has_external_side_effect: bool,
) -> ToolDefinition {
    ToolDefinition {
        name: name.to_owned(),
        namespace: TERMINALS_TOOLS_NAMESPACE.to_owned(),
        description: description.to_owned(),
        input_schema,
        required_role,
        has_external_side_effect,
        default_timeout_ms: DEFAULT_TOOL_TIMEOUT_MS,
    }
}

pub fn terminal_tool_definitions() -> Vec<ToolDefinition> {
    vec![
        tool_def(
            "terminal_open",
            "Open a persistent env-owned PTY terminal that survives pane close and server restart.",
            json!({
                "type": "object",
                "properties": {
                    "id": { "type": "string" },
                    "machineId": { "type": "string" },
                    "program": { "type": "string" },
                    "args": { "type": "array", "items": { "type": "string" } },
                    "cwd": { "type": "string" },
                    "cols": { "type": "integer", "minimum": 10, "maximum": 500 },
                    "rows": { "type": "integer", "minimum": 4, "maximum": 200 }
                }
            }),
            ShareRole::Editor,
            true,
        ),
        tool_def(
            "terminal_write",
            "Write input bytes to a running persistent terminal (requires write grant).",
            json!({
                "type": "object",
                "required": ["id", "data"],
                "properties": {
                    "id": { "type": "string" },
                    "data": { "type": "string" }
                }
            }),
            ShareRole::Editor,
            true,
        ),
        tool_def(
            "terminal_read",
            "Read monotonic scrollback chunks after a sequence number with gap detection.",
            json!({
                "type": "object",
                "required": ["id"],
                "properties": {
                    "id": { "type": "string" },
                    "afterSeq": { "type": "integer", "minimum": 0 },
                    "maxBytes": { "type": "integer", "minimum": 0 }
                }
            }),
            ShareRole::Viewer,
            false,
        ),
        tool_def(
            "terminal_resize",
            "Resize a persistent terminal with multi-reader conflict mediation.",
            json!({
                "type": "object",
                "required": ["id", "cols", "rows"],
                "properties": {
                    "id": { "type": "string" },
                    "cols": { "type": "integer", "minimum": 10, "maximum": 500 },
                    "rows": { "type": "integer", "minimum": 4, "maximum": 200 }
                }
            }),
            ShareRole::Viewer,
            false,
        ),
        tool_def(
            "terminal_list",
            "List persistent env-owned terminals and their current state and sequence numbers.",
            json!({ "type": "object", "properties": {} }),
            ShareRole::Viewer,
            false,
        ),
        tool_def(
            "terminal_close",
            "Explicitly close a persistent terminal and terminate its underlying OS PTY process.",
            json!({
                "type": "object",
                "required": ["id"],
                "properties": { "id": { "type": "string" } }
            }),
            ShareRole::Editor,
            true,
        ),
    ]
}

pub fn register_terminal_tools(
    dispatcher: &dyn ToolDispatcher,
    manager: Arc<TerminalManager>,
) -> Result<(), TurnError> {
    for def in terminal_tool_definitions() {
        let mgr = Arc::clone(&manager);
        let handler = FnToolHandler::new(move |req: ToolCallRequest, _cancel: watch::Receiver<bool>| {
            let mgr = Arc::clone(&mgr);
            Box::pin(async move { dispatch_terminal_tool(&mgr, &req) })
        });
        dispatcher.register(def, Arc::new(handler))?;
    }
    Ok(())
}

pub fn dispatch_terminal_tool(manager: &TerminalManager, req: &ToolCallRequest) -> Result<Value, String> {
    let principal = if req.caller_access.person_id.is_empty() {
        "agent"
    } else {
        req.caller_access.person_id.as_str()
    };
    let result = match req.tool_name.as_str() {
        "terminal_open" => handle_open(manager, &req.arguments, principal),
        "terminal_write" => handle_write(manager, &req.arguments, principal),
        "terminal_read" => handle_read(manager, &req.arguments),
        "terminal_resize" => handle_resize(manager, &req.arguments, principal),
        "terminal_list" => Ok(json!({ "terminals": manager.list() })),
        "terminal_close" => handle_close(manager, &req.arguments, principal),
        other => Err(TerminalError::InvalidInput(format!("unknown terminal tool `{other}`"))),
    };
    result.map_err(|err| format!("{}: {err}", err.code()))
}

fn handle_open(manager: &TerminalManager, args: &Value, principal: &str) -> Result<Value, TerminalError> {
    let open_req = OpenTerminalRequest {
        id: args.get("id").and_then(Value::as_str).map(ToOwned::to_owned),
        machine_id: args.get("machineId").and_then(Value::as_str).map(ToOwned::to_owned),
        program: args.get("program").and_then(Value::as_str).map(ToOwned::to_owned),
        args: args
            .get("args")
            .and_then(Value::as_array)
            .map_or_default(|a| a.iter().filter_map(|v| v.as_str().map(ToOwned::to_owned)).collect()),
        cwd: args.get("cwd").and_then(Value::as_str).map(ToOwned::to_owned),
        env: BTreeMap::new(),
        cols: args
            .get("cols")
            .and_then(Value::as_u64)
            .and_then(|v| u16::try_from(v).ok()),
        rows: args
            .get("rows")
            .and_then(Value::as_u64)
            .and_then(|v| u16::try_from(v).ok()),
    };
    let handle = manager.open_terminal(open_req, principal, wall_now_ms())?;
    serde_json::to_value(handle).map_err(|e| TerminalError::Io(e.to_string()))
}

fn handle_write(manager: &TerminalManager, args: &Value, principal: &str) -> Result<Value, TerminalError> {
    let id = req_str(args, "id")?;
    let data = req_str(args, "data")?;
    let written = manager.write_input(id, principal, data, wall_now_ms())?;
    Ok(json!({ "id": id, "written": written }))
}

fn handle_read(manager: &TerminalManager, args: &Value) -> Result<Value, TerminalError> {
    let id = req_str(args, "id")?;
    let after_seq = args.get("afterSeq").and_then(Value::as_u64).unwrap_or(0);
    let max_bytes = args
        .get("maxBytes")
        .and_then(Value::as_u64)
        .and_then(|v| usize::try_from(v).ok())
        .unwrap_or(0);
    let replay = manager.read_scrollback(id, after_seq, max_bytes)?;
    serde_json::to_value(replay).map_err(|e| TerminalError::Io(e.to_string()))
}

fn req_u16(args: &Value, key: &str) -> Result<u16, TerminalError> {
    args.get(key)
        .and_then(Value::as_u64)
        .and_then(|v| u16::try_from(v).ok())
        .ok_or_else(|| TerminalError::InvalidInput(format!("missing `{key}`")))
}

fn handle_resize(manager: &TerminalManager, args: &Value, principal: &str) -> Result<Value, TerminalError> {
    let id = req_str(args, "id")?;
    let (cols, rows) = manager.resize(
        id,
        None,
        principal,
        req_u16(args, "cols")?,
        req_u16(args, "rows")?,
        wall_now_ms(),
    )?;
    Ok(json!({ "id": id, "cols": cols, "rows": rows }))
}

fn handle_close(manager: &TerminalManager, args: &Value, principal: &str) -> Result<Value, TerminalError> {
    let id = req_str(args, "id")?;
    let handle = manager.close(id, principal, wall_now_ms())?;
    serde_json::to_value(handle).map_err(|e| TerminalError::Io(e.to_string()))
}

fn req_str<'a>(args: &'a Value, key: &str) -> Result<&'a str, TerminalError> {
    args.get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| TerminalError::InvalidInput(format!("missing `{key}`")))
}
