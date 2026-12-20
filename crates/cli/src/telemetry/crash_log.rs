//! The crash log ported from `packages/coding-agent/src/core/crash-log.ts`, as the bug report uses it: reading and
//! clearing `<agent dir>/crashes.json` (written by the TypeScript interactive mode; the native worker path records
//! no crashes), and the loaded-extension record it describes.

use std::fs;
use std::path::{Path, PathBuf};
use ultron_json::{JsonDecode, JsonDecodeError, JsonMap, JsonValue as Value, expect_object, optional_field, require_field};

/// One crash record. Fields are kept as read (unknown ones included) so rewrites preserve them.
#[derive(Debug, Clone, PartialEq)]
pub struct CrashRecord(pub JsonMap);

pub fn crash_log_path(agent_dir: &Path) -> PathBuf {
    agent_dir.join("crashes.json")
}

/// `readCrashLog`: records with a string `timestamp` and `message`; a missing or unreadable file is empty.
pub fn read_crash_log(path: &Path) -> Vec<CrashRecord> {
    let Ok(bytes) = fs::read(path) else { return Vec::new() };
    let Ok(Value::Array(records)) = ultron_json::parse(&String::from_utf8_lossy(&bytes)) else {
        return Vec::new();
    };
    records
        .into_iter()
        .filter_map(|record| match record {
            Value::Object(fields)
                if fields.get("timestamp").is_some_and(Value::is_string)
                    && fields.get("message").is_some_and(Value::is_string) =>
            {
                Some(CrashRecord(fields))
            }
            _ => None,
        })
        .collect()
}

pub fn clear_crash_log(path: &Path) {
    let _ = fs::remove_file(path);
}

/// The parts of a loaded extension the crash log and bug report read.
#[derive(Debug, Clone)]
pub struct Extension {
    pub path: String,
    pub resolved_path: String,
    pub source_info: SourceInfo,
    pub hidden: Option<bool>,
}

impl JsonDecode for Extension {
    fn from_json(value: &Value) -> Result<Self, JsonDecodeError> {
        let obj = expect_object(value)?;
        Ok(Self {
            path: require_field(obj, "path")?,
            resolved_path: require_field(obj, "resolvedPath")?,
            source_info: require_field(obj, "sourceInfo")?,
            hidden: optional_field(obj, "hidden")?,
        })
    }
}

#[derive(Debug, Clone)]
pub struct SourceInfo {
    pub source: String,
    pub scope: String,
    pub origin: String,
    pub base_dir: Option<String>,
}

impl JsonDecode for SourceInfo {
    fn from_json(value: &Value) -> Result<Self, JsonDecodeError> {
        let obj = expect_object(value)?;
        Ok(Self {
            source: require_field(obj, "source")?,
            scope: require_field(obj, "scope")?,
            origin: require_field(obj, "origin")?,
            base_dir: optional_field(obj, "baseDir")?,
        })
    }
}
