//! RAII temporary directory and JSON test helpers.

use std::path::{Path, PathBuf};
use ultron_json::{JsonMap, JsonValue};

static NULL: JsonValue = JsonValue::Null;

pub struct TempDir {
    path: PathBuf,
}

impl TempDir {
    pub fn new(prefix: &str) -> std::io::Result<Self> {
        let path = std::env::temp_dir().join(format!("{prefix}{}", jsrt::random::uuid_v4()));
        std::fs::create_dir_all(&path)?;
        Ok(Self { path })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

pub fn create() -> TempDir {
    TempDir::new("ultron-memorantado-test-").expect("create temp dir")
}

pub fn parse_json(text: &str) -> JsonValue {
    ultron_json::parse(text).expect("valid test JSON")
}

pub fn obj(entries: impl IntoIterator<Item = (&'static str, JsonValue)>) -> JsonValue {
    let mut map = JsonMap::new();
    for (key, value) in entries {
        map.insert(key.to_string(), value);
    }
    JsonValue::Object(map)
}

pub fn arr(items: impl IntoIterator<Item = JsonValue>) -> JsonValue {
    JsonValue::Array(items.into_iter().collect())
}

pub fn at<'a>(value: &'a JsonValue, key: &str) -> &'a JsonValue {
    value.get(key).unwrap_or(&NULL)
}
