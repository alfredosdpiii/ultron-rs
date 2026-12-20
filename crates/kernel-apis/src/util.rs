//! The clock seam and small checks the modules share. The JavaScript semantics they use are in [`jsrt`].

use std::path::{Path, PathBuf};
use std::sync::Arc;
use ultron_json::{JsonMap, JsonValue};

static NULL: JsonValue = JsonValue::Null;

/// Read and write helpers for dynamic JSON values (replaces `serde_json` indexing).
pub(crate) trait JsonExt {
    fn at(&self, key: &str) -> &JsonValue;
    fn idx(&self, index: usize) -> &JsonValue;
    fn set(&mut self, key: &str, value: JsonValue);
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
}

/// Milliseconds since the epoch (`Date.now()`); injected so fixtures can fix it.
pub type Clock = Arc<dyn Fn() -> i64 + Send + Sync>;

pub fn system_clock() -> Clock {
    Arc::new(jsrt::date::now_ms)
}

/// RAII temporary directory removed on drop.
pub(crate) struct TempDir {
    path: PathBuf,
}

impl TempDir {
    pub(crate) fn new_in(parent: &Path, prefix: &str) -> std::io::Result<Self> {
        let path = parent.join(format!("{prefix}{}", jsrt::random::uuid_v4()));
        std::fs::create_dir_all(&path)?;
        Ok(Self { path })
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

pub(crate) fn object(entries: Vec<(&str, JsonValue)>) -> JsonValue {
    JsonValue::Object(
        entries
            .into_iter()
            .map(|(key, value)| (key.to_string(), value))
            .collect(),
    )
}

/// A versioned definition reference, `<id>@<version>` (`/^[a-z][a-z0-9-]*@[0-9]+$/`).
pub(crate) fn valid_definition(text: &str) -> bool {
    let Some((id, version)) = text.split_once('@') else {
        return false;
    };
    id.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && !version.is_empty()
        && version.bytes().all(|b| b.is_ascii_digit())
}
