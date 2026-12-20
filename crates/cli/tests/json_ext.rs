//! Read, write, and comparison helpers for dynamic [`ultron_json::JsonValue`] in tests.
#![allow(dead_code)]

use std::fmt;
use std::ops::Deref;
use ultron_json::{JsonMap, JsonValue};

static NULL: JsonValue = JsonValue::Null;

/// Borrowed wrapper around [`JsonValue`] supporting ergonomic `==` comparisons in tests.
/// Intentionally does not implement `Clone` so `.clone()` derefs to `JsonValue::clone()`.
pub struct JsonRef<'a>(pub &'a JsonValue);

impl<'a> JsonRef<'a> {
    pub fn as_value(&self) -> &'a JsonValue {
        self.0
    }

    pub fn at(&self, key: &str) -> JsonRef<'a> {
        JsonRef(self.0.get(key).unwrap_or(&NULL))
    }

    pub fn idx(&self, index: usize) -> JsonRef<'a> {
        JsonRef(self.0.get_index(index).unwrap_or(&NULL))
    }

    pub fn k(&self, key: &str) -> JsonRef<'a> {
        self.at(key)
    }

    pub fn i(&self, index: usize) -> JsonRef<'a> {
        self.idx(index)
    }

    pub fn as_str(&self) -> Option<&'a str> {
        self.0.as_str()
    }

    pub fn as_array(&self) -> Option<&'a Vec<JsonValue>> {
        self.0.as_array()
    }

    pub fn as_object(&self) -> Option<&'a JsonMap> {
        self.0.as_object()
    }

    pub fn get(&self, key: &str) -> Option<&'a JsonValue> {
        self.0.get(key)
    }

    pub fn pointer(&self, path: &str) -> Option<&'a JsonValue> {
        self.0.pointer(path)
    }
}

impl Deref for JsonRef<'_> {
    type Target = JsonValue;

    fn deref(&self) -> &Self::Target {
        self.0
    }
}

impl fmt::Debug for JsonRef<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self.0, f)
    }
}

impl fmt::Display for JsonRef<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self.0, f)
    }
}

impl PartialEq for JsonRef<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.0 == other.0
    }
}

impl PartialEq<JsonValue> for JsonRef<'_> {
    fn eq(&self, other: &JsonValue) -> bool {
        self.0 == other
    }
}

impl PartialEq<&JsonValue> for JsonRef<'_> {
    fn eq(&self, other: &&JsonValue) -> bool {
        self.0 == *other
    }
}

impl PartialEq<JsonRef<'_>> for JsonValue {
    fn eq(&self, other: &JsonRef<'_>) -> bool {
        self == other.0
    }
}

impl PartialEq<str> for JsonRef<'_> {
    fn eq(&self, other: &str) -> bool {
        self.0.as_str() == Some(other)
    }
}

impl PartialEq<&str> for JsonRef<'_> {
    fn eq(&self, other: &&str) -> bool {
        self.0.as_str() == Some(*other)
    }
}

impl PartialEq<String> for JsonRef<'_> {
    fn eq(&self, other: &String) -> bool {
        self.0.as_str() == Some(other.as_str())
    }
}

impl PartialEq<JsonRef<'_>> for String {
    fn eq(&self, other: &JsonRef<'_>) -> bool {
        other.0.as_str() == Some(self.as_str())
    }
}

impl PartialEq<JsonRef<'_>> for &str {
    fn eq(&self, other: &JsonRef<'_>) -> bool {
        other.0.as_str() == Some(*self)
    }
}

impl PartialEq<bool> for JsonRef<'_> {
    fn eq(&self, other: &bool) -> bool {
        self.0.as_bool() == Some(*other)
    }
}

impl PartialEq<i64> for JsonRef<'_> {
    fn eq(&self, other: &i64) -> bool {
        self.0.as_i64() == Some(*other)
    }
}

impl PartialEq<i32> for JsonRef<'_> {
    fn eq(&self, other: &i32) -> bool {
        self.0.as_i64() == Some(i64::from(*other))
    }
}

impl PartialEq<u64> for JsonRef<'_> {
    fn eq(&self, other: &u64) -> bool {
        self.0.as_u64() == Some(*other)
    }
}

impl PartialEq<u32> for JsonRef<'_> {
    fn eq(&self, other: &u32) -> bool {
        self.0.as_u64() == Some(u64::from(*other))
    }
}

impl PartialEq<usize> for JsonRef<'_> {
    fn eq(&self, other: &usize) -> bool {
        self.0.as_u64() == Some(*other as u64)
    }
}

impl PartialEq<f64> for JsonRef<'_> {
    fn eq(&self, other: &f64) -> bool {
        self.0.as_f64() == Some(*other)
    }
}

impl ultron_json::JsonEncode for JsonRef<'_> {
    fn to_json(&self) -> JsonValue {
        self.0.clone()
    }
}

/// Convenience indexing, JSON-pointer lookup, and mutation for dynamic JSON values.
pub trait JsonExt {
    fn at(&self, key: &str) -> JsonRef<'_>;
    fn idx(&self, index: usize) -> JsonRef<'_>;
    fn set(&mut self, key: &str, value: JsonValue);
    fn pointer(&self, path: &str) -> Option<&JsonValue>;
    fn pointer_mut(&mut self, path: &str) -> Option<&mut JsonValue>;
}

impl JsonExt for JsonValue {
    fn at(&self, key: &str) -> JsonRef<'_> {
        JsonRef(self.get(key).unwrap_or(&NULL))
    }

    fn idx(&self, index: usize) -> JsonRef<'_> {
        JsonRef(self.get_index(index).unwrap_or(&NULL))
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
}

impl JsonExt for JsonMap {
    fn at(&self, key: &str) -> JsonRef<'_> {
        JsonRef(self.get(key).unwrap_or(&NULL))
    }

    fn idx(&self, _index: usize) -> JsonRef<'_> {
        JsonRef(&NULL)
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
}

/// Alias matching `review::tests::common::JsonIndexExt` for shared cross-crate test helpers.
pub trait JsonIndexExt: JsonExt {
    fn k(&self, key: &str) -> JsonRef<'_> {
        self.at(key)
    }

    fn i(&self, index: usize) -> JsonRef<'_> {
        self.idx(index)
    }

    fn set(&mut self, key: &str, value: JsonValue) {
        JsonExt::set(self, key, value);
    }
}

impl JsonIndexExt for JsonValue {}
impl JsonIndexExt for JsonMap {}
