//! The inert MCP inventory server (`inert_mcp.py`): advertises the request's manifest (Ultron's
//! `rlm` tool) to Claude Code and executes nothing. `tools/call` always answers with a denial;
//! Ultron's host executes tool calls.

use crate::json_ext::json_obj;
use std::io::{BufRead, Write};
use ultron_json::{JsonMap, JsonValue};

pub const SERVER_NAME: &str = "ultron-inert-inventory";
pub const DENIAL: &str = "Denied: native tools are inert; only Ultron executes tools.";

/// Reply to one JSON-RPC request line; `None` for notifications or unreadable lines.
pub fn reply(manifest: &JsonValue, line: &str) -> Option<JsonValue> {
    let row = ultron_json::parse(line).ok()?;
    let request_id = row.get("id")?.clone();
    let result = match row.get("method").and_then(JsonValue::as_str) {
        Some("initialize") => json_obj([
            ("protocolVersion", JsonValue::from("2024-11-05")),
            (
                "capabilities",
                json_obj([("tools", JsonValue::Object(JsonMap::new()))]),
            ),
            (
                "serverInfo",
                json_obj([
                    ("name", JsonValue::from(SERVER_NAME)),
                    ("version", JsonValue::from("1")),
                ]),
            ),
        ]),
        Some("tools/list") => json_obj([("tools", manifest.clone())]),
        Some("tools/call") => json_obj([
            ("isError", JsonValue::Bool(true)),
            (
                "content",
                JsonValue::Array(vec![json_obj([
                    ("type", JsonValue::from("text")),
                    ("text", JsonValue::from(DENIAL)),
                ])]),
            ),
        ]),
        _ => JsonValue::Object(JsonMap::new()),
    };

    Some(json_obj([
        ("jsonrpc", JsonValue::from("2.0")),
        ("id", request_id),
        ("result", result),
    ]))
}

/// Serves `manifest` over line-delimited JSON-RPC until `input` reaches EOF.
pub fn serve(
    manifest: &JsonValue,
    input: impl BufRead,
    mut output: impl Write,
) -> std::io::Result<()> {
    for line in input.lines() {
        if let Some(response) = reply(manifest, &line?) {
            writeln!(output, "{response}")?;
            output.flush()?;
        }
    }
    Ok(())
}

/// CLI entry point for `ultron __internal inert-mcp <manifest>`.
pub fn run(args: &[String]) -> Result<(), String> {
    let [path] = args else {
        return Err("usage: ultron __internal inert-mcp <manifest>".into());
    };
    let text = std::fs::read_to_string(path).map_err(|err| format!("{path}: {err}"))?;
    let manifest = ultron_json::parse(&text).map_err(|err| format!("{path}: {err}"))?;
    serve(&manifest, std::io::stdin().lock(), std::io::stdout().lock())
        .map_err(|err| err.to_string())
}
