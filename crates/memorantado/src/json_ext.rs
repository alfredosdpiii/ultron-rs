//! Small `ultron_json` read/write helpers shared by the memorantado modules.

use ultron_json::{JsonMap, JsonValue};

static NULL: JsonValue = JsonValue::Null;

pub(crate) trait JsonExt {
    fn at(&self, key: &str) -> &JsonValue;
    fn set(&mut self, key: &str, value: JsonValue);
}

impl JsonExt for JsonValue {
    fn at(&self, key: &str) -> &JsonValue {
        self.get(key).unwrap_or(&NULL)
    }

    fn set(&mut self, key: &str, value: JsonValue) {
        if let Some(map) = self.as_object_mut() {
            map.insert(key.to_string(), value);
        }
    }
}

pub(crate) fn object(entries: impl IntoIterator<Item = (&'static str, JsonValue)>) -> JsonValue {
    let mut map = JsonMap::new();
    for (key, value) in entries {
        map.insert(key.to_string(), value);
    }
    JsonValue::Object(map)
}

pub(crate) fn empty_object() -> JsonValue {
    JsonValue::Object(JsonMap::new())
}

pub(crate) fn parse_bytes(bytes: &[u8]) -> Option<JsonValue> {
    std::str::from_utf8(bytes)
        .ok()
        .and_then(|text| ultron_json::parse(text).ok())
}

pub(crate) fn optional_str(value: Option<&str>) -> JsonValue {
    match value {
        Some(text) => JsonValue::String(text.to_string()),
        None => JsonValue::Null,
    }
}

pub(crate) fn optional_string(value: Option<String>) -> JsonValue {
    match value {
        Some(text) => JsonValue::String(text),
        None => JsonValue::Null,
    }
}
