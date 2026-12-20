//! Reading Pi message JSON (`{role, content, ...}`), whose content is a string or a list of blocks.

use ultron_json::JsonValue as Value;

/// The text blocks of a message joined (a string content as it is).
pub fn text(message: &Value) -> String {
    match message.get("content") {
        Some(content) => content_text(content, ""),
        None => String::new(),
    }
}

/// A content's text blocks joined by `separator` (a string content as it is).
pub fn content_text(content: &Value, separator: &str) -> String {
    match content {
        Value::String(text) => text.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .filter(|block| block.get("type").and_then(Value::as_str) == Some("text"))
            .map(|block| block.get("text").and_then(Value::as_str).unwrap_or_default())
            .collect::<Vec<_>>()
            .join(separator),
        _ => String::new(),
    }
}
