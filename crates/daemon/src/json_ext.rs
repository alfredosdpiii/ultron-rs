//! Read and write helpers for dynamic [`ultron_json::JsonValue`] objects and arrays.

use ultron_json::{JsonMap, JsonValue};

static NULL: JsonValue = JsonValue::Null;

/// Convenience indexing, JSON-pointer lookup, and mutation for dynamic JSON values.
#[allow(dead_code)]
pub(crate) trait JsonExt {
    fn at(&self, key: &str) -> &JsonValue;
    fn idx(&self, index: usize) -> &JsonValue;
    fn set(&mut self, key: &str, value: JsonValue);
    fn pointer(&self, path: &str) -> Option<&JsonValue>;
    fn pointer_mut(&mut self, path: &str) -> Option<&mut JsonValue>;
    fn take_value(&mut self) -> JsonValue;
}

impl JsonExt for JsonValue {
    fn at(&self, key: &str) -> &JsonValue {
        self.get(key).unwrap_or(&NULL)
    }

    fn idx(&self, index: usize) -> &JsonValue {
        self.get_index(index).unwrap_or(&NULL)
    }

    fn set(&mut self, key: &str, value: JsonValue) {
        if let Some(map) = self.as_object_mut() {
            map.insert(key.to_string(), value);
        }
    }

    fn pointer(&self, path: &str) -> Option<&JsonValue> {
        if path.is_empty() {
            return Some(self);
        }
        let rest = path.strip_prefix('/')?;
        let mut current = self;
        for raw in rest.split('/') {
            let token = raw.replace("~1", "/").replace("~0", "~");
            current = match current {
                JsonValue::Object(map) => map.get(&token)?,
                JsonValue::Array(arr) => arr.get(token.parse::<usize>().ok()?)?,
                _ => return None,
            };
        }
        Some(current)
    }

    fn pointer_mut(&mut self, path: &str) -> Option<&mut JsonValue> {
        if path.is_empty() {
            return Some(self);
        }
        let rest = path.strip_prefix('/')?;
        let mut current = self;
        for raw in rest.split('/') {
            let token = raw.replace("~1", "/").replace("~0", "~");
            current = match current {
                JsonValue::Object(map) => map.get_mut(&token)?,
                JsonValue::Array(arr) => arr.get_mut(token.parse::<usize>().ok()?)?,
                _ => return None,
            };
        }
        Some(current)
    }

    fn take_value(&mut self) -> JsonValue {
        std::mem::replace(self, JsonValue::Null)
    }
}

impl JsonExt for JsonMap {
    fn at(&self, key: &str) -> &JsonValue {
        self.get(key).unwrap_or(&NULL)
    }

    fn idx(&self, _index: usize) -> &JsonValue {
        &NULL
    }

    fn set(&mut self, key: &str, value: JsonValue) {
        self.insert(key.to_string(), value);
    }

    fn pointer(&self, path: &str) -> Option<&JsonValue> {
        let rest = path.strip_prefix('/')?;
        let mut segments = rest.split('/');
        let first = segments.next()?.replace("~1", "/").replace("~0", "~");
        let mut current = self.get(&first)?;
        for raw in segments {
            let token = raw.replace("~1", "/").replace("~0", "~");
            current = match current {
                JsonValue::Object(map) => map.get(&token)?,
                JsonValue::Array(arr) => arr.get(token.parse::<usize>().ok()?)?,
                _ => return None,
            };
        }
        Some(current)
    }

    fn pointer_mut(&mut self, path: &str) -> Option<&mut JsonValue> {
        let rest = path.strip_prefix('/')?;
        let mut segments = rest.split('/');
        let first = segments.next()?.replace("~1", "/").replace("~0", "~");
        let mut current = self.get_mut(&first)?;
        for raw in segments {
            let token = raw.replace("~1", "/").replace("~0", "~");
            current = match current {
                JsonValue::Object(map) => map.get_mut(&token)?,
                JsonValue::Array(arr) => arr.get_mut(token.parse::<usize>().ok()?)?,
                _ => return None,
            };
        }
        Some(current)
    }

    fn take_value(&mut self) -> JsonValue {
        JsonValue::Object(std::mem::take(self))
    }
}
