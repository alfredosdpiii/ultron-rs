#![allow(dead_code, reason = "shared helpers across integration test modules")]

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use ultron_http::{Client, Request};
use ultron_json::{JsonMap, JsonValue};

static NEXT_TEMP_ID: AtomicU64 = AtomicU64::new(1);

pub struct TempDir {
    path: PathBuf,
}

impl TempDir {
    pub fn new() -> Self {
        let pid = std::process::id();
        let seq = NEXT_TEMP_ID.fetch_add(1, Ordering::Relaxed);
        let suffix = ultron_hash::random_hex(4);
        let path = std::env::temp_dir().join(format!("ultron-mcp-test-{pid}-{seq}-{suffix}"));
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
    TempDir::new()
}

pub fn python() -> String {
    kernel::env::python(|name| std::env::var(name).ok())
}

pub fn parse_json(text: &str) -> JsonValue {
    ultron_json::parse(text).expect("valid json")
}

pub fn json_obj<const N: usize>(entries: [(&str, JsonValue); N]) -> JsonValue {
    let mut map = JsonMap::with_capacity(N);
    for (key, value) in entries {
        map.insert(key.to_string(), value);
    }
    JsonValue::Object(map)
}

pub fn json_map<const N: usize>(entries: [(&str, JsonValue); N]) -> JsonMap {
    let mut map = JsonMap::with_capacity(N);
    for (key, value) in entries {
        map.insert(key.to_string(), value);
    }
    map
}

pub fn pretty_json(value: &JsonValue) -> String {
    ultron_json::to_json_string_pretty(value)
}

pub fn http_get_text(url: &str) -> Result<String, String> {
    let request = Request::get(url).map_err(|error| error.detail)?;
    let response = Client::plain()
        .send(&request)
        .map_err(|error| error.detail)?;
    Ok(response.text())
}

pub fn http_post_json(url: &str, body: &str) -> Result<String, String> {
    let request = Request::post(url, body.as_bytes().to_vec()).map_err(|error| error.detail)?;
    let response = Client::plain()
        .send(&request)
        .map_err(|error| error.detail)?;
    Ok(response.text())
}
