//! Shared RAII temp-directory guard replacing the `tempfile` dev-dependency.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use ultron_json::{JsonMap, JsonValue};

static NULL: JsonValue = JsonValue::Null;

/// Convenience indexing and mutation for dynamic JSON values in integration tests.
#[allow(dead_code)]
pub trait JsonExt {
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

static NEXT_ID: AtomicUsize = AtomicUsize::new(0);

pub struct TempDir(PathBuf);

impl TempDir {
    pub fn new(tag: &str) -> Self {
        Self::new_in(&std::env::temp_dir(), tag)
    }

    pub fn new_in(base: &Path, tag: &str) -> Self {
        let id = NEXT_ID.fetch_add(1, Ordering::SeqCst);
        let path = base.join(format!(
            "delegation-{tag}-{}-{:?}-{id}",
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
