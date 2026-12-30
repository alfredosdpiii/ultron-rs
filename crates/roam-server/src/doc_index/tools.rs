use super::index::DocIndex;
use crate::prompt_sources::{PromptAssembler, PromptAssemblyRequest};
use crate::things_admin::ShareRole;
use crate::turn::{FnToolHandler, ThingToolRegistry, ToolDefinition, ToolDispatcher, TurnError};
use serde_json::{Value, json};
use std::sync::Arc;

pub const DOCS_LIST_TOOL: &str = "docs_list";
pub const DOCS_READ_TOOL: &str = "docs_read";
pub const DOCS_OUTLINE_TOOL: &str = "docs_outline";
pub const DOCS_SECTION_TOOL: &str = "docs_section";
pub const PROMPT_PREVIEW_TOOL: &str = "prompt_preview";

pub fn register_doc_tools(
    registry: &ThingToolRegistry,
    docs: Arc<DocIndex>,
    prompt: Arc<PromptAssembler>,
) -> Result<(), TurnError> {
    register_docs_list(registry, Arc::clone(&docs))?;
    register_docs_read(registry, Arc::clone(&docs))?;
    register_docs_outline(registry, Arc::clone(&docs))?;
    register_docs_section(registry, docs)?;
    register_prompt_preview(registry, prompt)?;
    Ok(())
}

fn register_docs_list(registry: &ThingToolRegistry, docs: Arc<DocIndex>) -> Result<(), TurnError> {
    registry.register(
        ToolDefinition {
            name: DOCS_LIST_TOOL.to_owned(),
            namespace: "pi.docs".to_owned(),
            description: "List built-in pi: topics, recipes, and active plugin documentation".to_owned(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "prefix": { "type": "string" },
                    "includeInactive": { "type": "boolean" }
                },
                "additionalProperties": false
            }),
            required_role: ShareRole::Viewer,
            has_external_side_effect: false,
            default_timeout_ms: 5_000,
        },
        Arc::new(FnToolHandler::new(move |req, _cancel| {
            let docs = Arc::clone(&docs);
            Box::pin(async move {
                let prefix = req.arguments.get("prefix").and_then(Value::as_str);
                let include_inactive = req
                    .arguments
                    .get("includeInactive")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let list = docs.list(prefix, include_inactive);
                serde_json::to_value(json!({ "docs": list })).map_err(|e| e.to_string())
            })
        })),
    )
}

fn register_docs_read(registry: &ThingToolRegistry, docs: Arc<DocIndex>) -> Result<(), TurnError> {
    registry.register(
        ToolDefinition {
            name: DOCS_READ_TOOL.to_owned(),
            namespace: "pi.docs".to_owned(),
            description: "Read a built-in pi: doc or plugin doc by ID".to_owned(),
            input_schema: json!({
                "type": "object",
                "required": ["doc"],
                "properties": {
                    "doc": { "type": "string" },
                    "maxBytes": { "type": "integer", "minimum": 64 }
                },
                "additionalProperties": false
            }),
            required_role: ShareRole::Viewer,
            has_external_side_effect: false,
            default_timeout_ms: 5_000,
        },
        Arc::new(FnToolHandler::new(move |req, _cancel| {
            let docs = Arc::clone(&docs);
            Box::pin(async move {
                let doc_id = req
                    .arguments
                    .get("doc")
                    .and_then(Value::as_str)
                    .ok_or_else(|| "missing required string argument `doc`".to_owned())?;
                let max_bytes = req
                    .arguments
                    .get("maxBytes")
                    .and_then(Value::as_u64)
                    .map(|n| n as usize);
                let result = docs.read(doc_id, max_bytes).map_err(|e| e.to_string())?;
                serde_json::to_value(result).map_err(|e| e.to_string())
            })
        })),
    )
}

fn register_docs_outline(registry: &ThingToolRegistry, docs: Arc<DocIndex>) -> Result<(), TurnError> {
    registry.register(
        ToolDefinition {
            name: DOCS_OUTLINE_TOOL.to_owned(),
            namespace: "pi.docs".to_owned(),
            description: "Return the heading outline of a built-in or plugin doc".to_owned(),
            input_schema: json!({
                "type": "object",
                "required": ["doc"],
                "properties": {
                    "doc": { "type": "string" }
                },
                "additionalProperties": false
            }),
            required_role: ShareRole::Viewer,
            has_external_side_effect: false,
            default_timeout_ms: 5_000,
        },
        Arc::new(FnToolHandler::new(move |req, _cancel| {
            let docs = Arc::clone(&docs);
            Box::pin(async move {
                let doc_id = req
                    .arguments
                    .get("doc")
                    .and_then(Value::as_str)
                    .ok_or_else(|| "missing required string argument `doc`".to_owned())?;
                let outline = docs.outline(doc_id).map_err(|e| e.to_string())?;
                serde_json::to_value(outline).map_err(|e| e.to_string())
            })
        })),
    )
}

fn register_docs_section(registry: &ThingToolRegistry, docs: Arc<DocIndex>) -> Result<(), TurnError> {
    registry.register(
        ToolDefinition {
            name: DOCS_SECTION_TOOL.to_owned(),
            namespace: "pi.docs".to_owned(),
            description: "Read a single named section from a built-in or plugin doc".to_owned(),
            input_schema: json!({
                "type": "object",
                "required": ["doc", "section"],
                "properties": {
                    "doc": { "type": "string" },
                    "section": { "type": "string" }
                },
                "additionalProperties": false
            }),
            required_role: ShareRole::Viewer,
            has_external_side_effect: false,
            default_timeout_ms: 5_000,
        },
        Arc::new(FnToolHandler::new(move |req, _cancel| {
            let docs = Arc::clone(&docs);
            Box::pin(async move {
                let doc_id = req
                    .arguments
                    .get("doc")
                    .and_then(Value::as_str)
                    .ok_or_else(|| "missing required string argument `doc`".to_owned())?;
                let section = req
                    .arguments
                    .get("section")
                    .and_then(Value::as_str)
                    .ok_or_else(|| "missing required string argument `section`".to_owned())?;
                let sec = docs.section(doc_id, section).map_err(|e| e.to_string())?;
                serde_json::to_value(sec).map_err(|e| e.to_string())
            })
        })),
    )
}

fn register_prompt_preview(registry: &ThingToolRegistry, prompt: Arc<PromptAssembler>) -> Result<(), TurnError> {
    registry.register(
        ToolDefinition {
            name: PROMPT_PREVIEW_TOOL.to_owned(),
            namespace: "pi.prompt".to_owned(),
            description: "Preview the assembled effective prompt with origins and diagnostics".to_owned(),
            input_schema: json!({
                "type": "object",
                "required": ["target"],
                "properties": {
                    "target": { "type": "object" },
                    "systemInstruction": { "type": "string" },
                    "tokenBudget": { "type": "integer", "minimum": 1 }
                }
            }),
            required_role: ShareRole::Viewer,
            has_external_side_effect: false,
            default_timeout_ms: 5_000,
        },
        Arc::new(FnToolHandler::new(move |req, _cancel| {
            let prompt = Arc::clone(&prompt);
            Box::pin(async move {
                let parsed: PromptAssemblyRequest = serde_json::from_value(req.arguments)
                    .map_err(|e| format!("invalid prompt_preview request: {e}"))?;
                let assembled = prompt.assemble(&parsed);
                serde_json::to_value(assembled).map_err(|e| e.to_string())
            })
        })),
    )
}
