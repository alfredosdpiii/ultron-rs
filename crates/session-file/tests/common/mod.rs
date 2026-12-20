//! Shared RAII temp-directory guard and JSON helpers for integration tests.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use ultron_json::{JsonMap, JsonValue};

static NEXT_ID: AtomicUsize = AtomicUsize::new(0);

pub struct TempDir(PathBuf);

impl TempDir {
    pub fn new(tag: &str) -> Self {
        let id = NEXT_ID.fetch_add(1, Ordering::SeqCst);
        let path = std::env::temp_dir().join(format!(
            "session-file-{tag}-{}-{:?}-{id}",
            std::process::id(),
            std::thread::current().id()
        ));
        std::fs::create_dir_all(&path).expect("create temp dir");
        Self(path)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub fn json_obj(pairs: impl IntoIterator<Item = (&'static str, JsonValue)>) -> JsonValue {
    let mut map = JsonMap::new();
    for (key, value) in pairs {
        map.insert(key.to_string(), value);
    }
    JsonValue::Object(map)
}

pub fn parse_json(text: &str) -> JsonValue {
    ultron_json::parse(text).expect("valid test json")
}

pub fn opt_str(value: Option<&str>) -> JsonValue {
    value.map_or(JsonValue::Null, JsonValue::from)
}

pub fn opt_string(value: Option<String>) -> JsonValue {
    value.map_or(JsonValue::Null, JsonValue::from)
}

pub fn opt_i64(value: Option<i64>) -> JsonValue {
    value.map_or(JsonValue::Null, JsonValue::from)
}

pub fn field<'a>(value: &'a JsonValue, key: &str) -> &'a JsonValue {
    value.get(key).unwrap_or(&JsonValue::Null)
}
