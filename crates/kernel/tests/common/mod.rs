//! Shared test helpers: RAII temporary directories, repository paths, and JSON builders.

#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use ultron_json::{JsonMap, JsonValue};

static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

/// RAII temporary directory removed when dropped.
pub struct TempDir {
    path: PathBuf,
}

impl TempDir {
    pub fn new(prefix: &str) -> Self {
        Self::in_dir(&std::env::temp_dir(), prefix)
    }

    pub fn in_dir(base: &Path, prefix: &str) -> Self {
        let id = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let path = base.join(format!("{prefix}-{pid}-{id}"));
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

pub fn json_obj(entries: impl IntoIterator<Item = (&'static str, JsonValue)>) -> JsonValue {
    let map: JsonMap = entries
        .into_iter()
        .map(|(k, v)| (k.to_string(), v))
        .collect();
    JsonValue::Object(map)
}

pub fn json_arr(items: impl IntoIterator<Item = JsonValue>) -> JsonValue {
    JsonValue::Array(items.into_iter().collect())
}

pub fn clean_test_env() -> Vec<(String, String)> {
    std::env::vars()
        .filter(|(k, _)| k == kernel::env::PYTHON_ENV || !k.starts_with("ULTRON_"))
        .collect()
}

pub fn test_options(
    cwd: impl Into<PathBuf>,
    runtime: impl Into<PathBuf>,
) -> kernel::KernelOptions {
    let mut options = kernel::KernelOptions::new(cwd, runtime);
    options.base_env = Some(clean_test_env());
    options
}
