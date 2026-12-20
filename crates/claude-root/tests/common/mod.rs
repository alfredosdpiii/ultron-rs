//! Shared RAII temp-directory guard and JSON helpers for integration tests.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use ultron_json::{JsonMap, JsonValue};

static NULL: JsonValue = JsonValue::Null;

/// Convenience indexing, JSON-pointer lookup, and mutation for dynamic JSON values.
#[allow(dead_code)]
pub trait JsonExt {
    fn at(&self, key: &str) -> &JsonValue;
    fn idx(&self, index: usize) -> &JsonValue;
    fn set(&mut self, key: &str, value: JsonValue);
    fn pointer(&self, path: &str) -> Option<&JsonValue>;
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
}

static NEXT_ID: AtomicUsize = AtomicUsize::new(0);

#[allow(dead_code)]
pub struct TempDir(PathBuf);

#[allow(dead_code)]
impl TempDir {
    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[allow(dead_code)]
pub fn tempdir() -> std::io::Result<TempDir> {
    tempdir_in(std::env::temp_dir(), "claude-root-it-")
}

#[allow(dead_code)]
pub fn tempdir_in(base: impl AsRef<Path>, prefix: &str) -> std::io::Result<TempDir> {
    let base = base.as_ref();
    std::fs::create_dir_all(base)?;
    let pid = std::process::id();
    for _ in 0..1024 {
        let id = NEXT_ID.fetch_add(1, Ordering::SeqCst);
        let path = base.join(format!("{prefix}{pid}-{id}"));
        match std::fs::create_dir(&path) {
            Ok(()) => return Ok(TempDir(path)),
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err),
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        "failed to create unique temporary directory",
    ))
}
