//! Shared test helpers: RAII temporary directories, repository paths, and JSON builders.

#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use kernel::{HostHandler, KernelOptions, Signal};
use ultron_json::{JsonMap, JsonValue};

static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

/// RAII temporary directory removed when dropped.
pub struct TempDir {
    path: PathBuf,
}

impl TempDir {
    pub fn new(prefix: &str) -> Self {
        let id = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let path = std::env::temp_dir().join(format!("{prefix}-{pid}-{id}"));
        std::fs::create_dir_all(&path).expect("create temp dir");
        Self { path }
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

pub fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../repo")
}

pub fn rlm_dir() -> PathBuf {
    repo_root()
        .join("packages/coding-agent/src/ultron/rlm")
        .canonicalize()
        .expect("rlm dir")
}

pub fn runtime_path() -> PathBuf {
    rlm_dir().join("runtime.py")
}

pub fn clean_test_env() -> Vec<(String, String)> {
    std::env::vars()
        .filter(|(key, _)| key == kernel::env::PYTHON_ENV || !key.starts_with("ULTRON_"))
        .collect()
}

pub fn test_options(cwd: impl Into<PathBuf>) -> KernelOptions {
    let mut options = KernelOptions::new(cwd, runtime_path());
    options.base_env = Some(clean_test_env());
    options
}

pub fn null_handler() -> Arc<dyn HostHandler> {
    Arc::new(|_: &str, _: JsonMap, _: &Signal| Ok(JsonValue::Null))
}

pub fn json_obj(entries: impl IntoIterator<Item = (&'static str, JsonValue)>) -> JsonValue {
    let map: JsonMap = entries
        .into_iter()
        .map(|(key, value)| (key.to_string(), value))
        .collect();
    JsonValue::Object(map)
}

pub fn json_arr(items: impl IntoIterator<Item = JsonValue>) -> JsonValue {
    JsonValue::Array(items.into_iter().collect())
}
