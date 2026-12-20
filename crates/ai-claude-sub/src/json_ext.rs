//! Ergonomic constructors and helpers for `ultron_json::JsonValue` / `JsonMap`.

use ultron_json::{JsonMap, JsonValue, stringify_exact};

/// Builds a [`JsonValue::Object`] from an iterator of `(key, value)` pairs.
pub fn json_obj<const N: usize>(entries: [(&str, JsonValue); N]) -> JsonValue {
    let mut map = JsonMap::with_capacity(N);
    for (key, value) in entries {
        map.insert(key.to_string(), value);
    }
    JsonValue::Object(map)
}

/// Inserts or replaces a key in a `JsonValue::Object`.
pub fn set_field(value: &mut JsonValue, key: &str, entry: JsonValue) {
    if let Some(map) = value.as_object_mut() {
        map.insert(key.to_string(), entry);
    }
}

/// Parses a UTF-8 byte slice as JSON.
pub fn parse_slice(bytes: &[u8]) -> Result<JsonValue, ultron_json::JsonParseError> {
    let text = std::str::from_utf8(bytes).map_err(|_| ultron_json::JsonParseError {
        message: "invalid UTF-8 in JSON payload".into(),
        position: 0,
        line: 1,
        column: 1,
    })?;
    ultron_json::parse(text)
}

/// Encodes a [`JsonValue`] to compact UTF-8 JSON bytes.
pub fn to_vec(value: &JsonValue) -> Vec<u8> {
    stringify_exact(value).into_bytes()
}
