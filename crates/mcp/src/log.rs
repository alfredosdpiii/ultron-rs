//! Server log messages (`extensions/mcp/log.ts`): `notifications/message` from MCP servers,
//! appended to `mcp.log` in the agent directory. Several processes may write the same file, so
//! every message is one append; the file is rotated to `mcp.log.1` once it grows past 5 MiB.
//! Write errors are ignored: logging must not break tools.

use crate::json_object;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use ultron_json::JsonValue;

const MAX_LOG_BYTES: u64 = 5 * 1024 * 1024;

/// `formatMcpLogMessage`: one log line for a `notifications/message` from `server`; continuation
/// lines are indented.
pub fn format_log_message(server: &str, params: Option<&JsonValue>, now_ms: i64) -> String {
    let wrapped;
    let message = match params {
        Some(JsonValue::Object(_)) => params.unwrap_or(&JsonValue::Null),
        other => {
            wrapped = json_object([("data", other.cloned().unwrap_or(JsonValue::Null))]);
            &wrapped
        }
    };

    let level = message
        .get("level")
        .and_then(JsonValue::as_str)
        .unwrap_or("info");
    let logger = message
        .get("logger")
        .and_then(JsonValue::as_str)
        .filter(|name| !name.is_empty())
        .map_or_else(Default::default, |name| format!(" {name}:"));
    let data = match message.get("data") {
        Some(JsonValue::String(text)) => text.clone(),
        None => "undefined".into(),
        Some(other) => other.to_string(),
    };

    let text = data.replace("\r\n", "\n").replace('\n', "\n    ");
    format!(
        "{} [{server}] {level}{logger} {text}\n",
        jsrt::date::iso_string(now_ms)
    )
}

/// Appends server log messages to one file (`McpServerLog`).
pub struct ServerLog {
    pub path: PathBuf,
    size: Mutex<Option<u64>>,
}

impl ServerLog {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            size: Mutex::new(None),
        }
    }

    pub fn write(&self, server: &str, params: Option<&JsonValue>) {
        let line = format_log_message(server, params, jsrt::date::now_ms());
        let mut size = jsrt::sync::lock(&self.size);
        drop(self.append(&mut size, &line));
    }

    fn append(&self, size: &mut Option<u64>, line: &str) -> std::io::Result<()> {
        if size.is_none() {
            if let Some(dir) = self.path.parent() {
                std::fs::create_dir_all(dir)?;
            }
            *size = Some(current_size(&self.path));
        }

        if size.unwrap_or(0) > MAX_LOG_BYTES {
            if current_size(&self.path) > MAX_LOG_BYTES {
                let mut rotated = self.path.clone().into_os_string();
                rotated.push(".1");
                std::fs::rename(&self.path, rotated)?;
            }
            *size = Some(current_size(&self.path));
        }

        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)?
            .write_all(line.as_bytes())?;
        *size = Some(size.unwrap_or(0) + line.len() as u64);
        Ok(())
    }
}

fn current_size(path: &Path) -> u64 {
    std::fs::metadata(path).map_or(0, |meta| meta.len())
}
