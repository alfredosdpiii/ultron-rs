//! Tool results as model content (`protocol/content.ts`): text and base64 images pass through,
//! other blocks become short text placeholders.

use crate::json_object;
use ultron_json::JsonValue;

fn text_block(content: impl Into<String>) -> JsonValue {
    json_object([
        ("type", JsonValue::from("text")),
        ("text", JsonValue::from(content.into())),
    ])
}

fn image_block(data: Option<&JsonValue>, mime_type: Option<&JsonValue>) -> JsonValue {
    json_object([
        ("type", JsonValue::from("image")),
        ("data", data.cloned().unwrap_or(JsonValue::Null)),
        ("mimeType", mime_type.cloned().unwrap_or(JsonValue::Null)),
    ])
}

fn field_str<'a>(block: &'a JsonValue, key: &str) -> &'a str {
    block.get(key).and_then(JsonValue::as_str).unwrap_or_default()
}

fn resource_block_to_llm(resource: &JsonValue) -> JsonValue {
    if let Some(body) = resource.get("text") {
        return text_block(body.as_str().unwrap_or_default());
    }
    match resource.get("mimeType").and_then(JsonValue::as_str) {
        Some(mime) if mime.starts_with("image/") => {
            image_block(resource.get("blob"), resource.get("mimeType"))
        }
        mime => {
            let uri = field_str(resource, "uri");
            let label = mime.unwrap_or("unknown type");
            text_block(format!("[binary resource {uri} ({label}) omitted]"))
        }
    }
}

fn block_to_llm_content(block: &JsonValue) -> JsonValue {
    match field_str(block, "type") {
        "text" => text_block(field_str(block, "text")),
        "image" => image_block(block.get("data"), block.get("mimeType")),
        "audio" => text_block(format!("[audio {} omitted]", field_str(block, "mimeType"))),
        "resource_link" => text_block(format!(
            "{}: {}",
            field_str(block, "name"),
            field_str(block, "uri")
        )),
        "resource" => resource_block_to_llm(block.get("resource").unwrap_or(&JsonValue::Null)),
        other => text_block(format!("[unsupported MCP content {other}]")),
    }
}

/// Converts a `tools/call` result to model content; a result with no blocks but
/// `structuredContent` becomes its JSON.
pub fn to_llm_content(result: &JsonValue) -> Vec<JsonValue> {
    let mut content: Vec<JsonValue> = result
        .get("content")
        .and_then(JsonValue::as_array)
        .into_iter()
        .flatten()
        .map(block_to_llm_content)
        .collect();

    if content.is_empty()
        && let Some(structured) = result.get("structuredContent")
    {
        content.push(text_block(jsrt::json::stringify_pretty(structured)));
    }

    content
}
