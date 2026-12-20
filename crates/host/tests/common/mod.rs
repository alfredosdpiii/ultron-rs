//! Shared test helpers: RAII temporary directories, repository paths, executable installer, and JSON builders.

#![allow(dead_code)]

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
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

pub fn tempdir() -> TempDir {
    TempDir::new("ultron-host-test")
}

pub fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../repo")
}

pub fn runtime_path() -> PathBuf {
    repo_root()
        .join("packages/coding-agent/src/ultron/rlm/runtime.py")
        .canonicalize()
        .expect("runtime.py")
}

pub fn json_obj(entries: impl IntoIterator<Item = (&'static str, JsonValue)>) -> JsonValue {
    let map: JsonMap = entries
        .into_iter()
        .map(|(key, value)| (key.to_string(), value))
        .collect();
    JsonValue::Object(map)
}

pub fn json_map(entries: impl IntoIterator<Item = (&'static str, JsonValue)>) -> JsonMap {
    entries
        .into_iter()
        .map(|(key, value)| (key.to_string(), value))
        .collect()
}

pub fn json_arr(items: impl IntoIterator<Item = JsonValue>) -> JsonValue {
    JsonValue::Array(items.into_iter().collect())
}

pub fn parse_json(text: &str) -> JsonValue {
    ultron_json::parse(text).expect("valid JSON")
}

pub fn field<'a>(value: &'a JsonValue, key: &str) -> &'a JsonValue {
    value.get(key).unwrap_or(&JsonValue::Null)
}

/// Writes an executable script atomically via a child `sh` to avoid ETXTBSY under parallel tests.
pub fn install_executable(path: &Path, text: &str) {
    let mut child = Command::new("/bin/sh")
        .args([
            "-c",
            r#"cat > "$1.part" && chmod 755 "$1.part" && mv -f "$1.part" "$1""#,
            "sh",
        ])
        .arg(path)
        .stdin(Stdio::piped())
        .spawn()
        .expect("sh starts");
    let mut stdin = child.stdin.take().expect("stdin");
    stdin.write_all(text.as_bytes()).expect("script reaches sh");
    drop(stdin);
    let status = child.wait().expect("sh ends");
    assert!(status.success(), "writing {} failed: {status}", path.display());
}
