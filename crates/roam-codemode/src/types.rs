use crate::image::ImageFitMetadata;
use crate::source::CodemodeSourceOptions;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;
use tokio::sync::watch;

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

pub const CODEMODE_DEFAULT_HEAP_BYTES: usize = 64 * 1024 * 1024;
pub const CODEMODE_DEFAULT_MAX_MEMORY_BYTES: usize = 96 * 1024 * 1024;
pub const CODEMODE_DEFAULT_MAX_STACK_BYTES: usize = 1024 * 1024;
pub const CODEMODE_DEFAULT_MAX_FUEL: u64 = 50_000_000;
pub const CODEMODE_DEFAULT_WALL_CLOCK_MS: u64 = 30_000;
pub const CODEMODE_DEFAULT_MAX_OUTPUT_BYTES: usize = 16 * 1024 * 1024;
pub const CODEMODE_DEFAULT_MAX_OUTPUT_ITEMS: usize = 100_000;
pub const MAX_STORE_VALUE_CHARS: usize = 256 * 1024;
pub const MAX_STORE_TOTAL_CHARS: usize = 1024 * 1024;
pub const DEFAULT_MAX_IMAGE_EDGE_PX: u32 = 1568;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodemodeLimits {
    pub max_memory_bytes: usize,
    pub max_heap_bytes: usize,
    pub max_stack_bytes: usize,
    pub max_fuel: u64,
    pub wall_clock_ms: u64,
    pub max_output_bytes: usize,
    pub max_output_items: usize,
    pub max_image_edge_px: u32,
}

impl Default for CodemodeLimits {
    fn default() -> Self {
        Self {
            max_memory_bytes: CODEMODE_DEFAULT_MAX_MEMORY_BYTES,
            max_heap_bytes: CODEMODE_DEFAULT_HEAP_BYTES,
            max_stack_bytes: CODEMODE_DEFAULT_MAX_STACK_BYTES,
            max_fuel: CODEMODE_DEFAULT_MAX_FUEL,
            wall_clock_ms: CODEMODE_DEFAULT_WALL_CLOCK_MS,
            max_output_bytes: CODEMODE_DEFAULT_MAX_OUTPUT_BYTES,
            max_output_items: CODEMODE_DEFAULT_MAX_OUTPUT_ITEMS,
            max_image_edge_px: DEFAULT_MAX_IMAGE_EDGE_PX,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodemodeToolSpec {
    pub name: String,
    pub namespace: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub input_schema: Option<Value>,
    #[serde(default)]
    pub output_schema: Option<Value>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodemodeOutputHandle {
    pub ref_id: String,
    pub receiver_session_id: String,
    pub byte_len: usize,
    pub preview: String,
    pub status: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum CodemodeOutputItem {
    Text {
        text: String,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        console: bool,
    },
    Image {
        data: String,
        #[serde(rename = "mimeType")]
        mime_type: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fit: Option<ImageFitMetadata>,
    },
    OutputHandle {
        handle: CodemodeOutputHandle,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CodemodeCallStatus {
    Ok,
    Error,
    Cancelled,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodemodeCallRecord {
    pub call_id: String,
    pub name: String,
    pub status: CodemodeCallStatus,
    pub duration_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nested_status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_handle: Option<CodemodeOutputHandle>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CodemodeErrorKind {
    Script,
    Timeout,
    Aborted,
    FuelExhausted,
    MemoryLimitExceeded,
    Sandbox,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodemodeError {
    pub kind: CodemodeErrorKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stack: Option<String>,
}

impl std::fmt::Display for CodemodeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if let Some(name) = &self.name {
            write!(f, "{name}: {}", self.message)
        } else {
            write!(f, "{}", self.message)
        }
    }
}

impl std::error::Error for CodemodeError {}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodemodeStoreWrites {
    #[serde(default)]
    pub set: BTreeMap<String, Value>,
    #[serde(default)]
    pub delete: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodemodeToolCallInput {
    pub call_id: String,
    pub session_id: String,
    pub turn_id: String,
    pub tool_name: String,
    /// `None` preserves an omitted JS argument (`fn()` or `fn(undefined)`), whereas
    /// `Some(Value::Null)` preserves an explicit `fn(null)`.
    pub argument: Option<Value>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodemodeToolCallReply {
    pub status: CodemodeCallStatus,
    pub value: Option<Value>,
    pub error_message: Option<String>,
    pub nested_status: Option<String>,
    pub output_handle: Option<CodemodeOutputHandle>,
}

impl CodemodeToolCallReply {
    pub fn ok(value: Value) -> Self {
        Self {
            status: CodemodeCallStatus::Ok,
            value: Some(value),
            error_message: None,
            nested_status: Some("ok".to_owned()),
            output_handle: None,
        }
    }

    pub fn err(message: impl Into<String>) -> Self {
        Self {
            status: CodemodeCallStatus::Error,
            value: None,
            error_message: Some(message.into()),
            nested_status: Some("error".to_owned()),
            output_handle: None,
        }
    }

    pub fn cancelled(message: impl Into<String>) -> Self {
        Self {
            status: CodemodeCallStatus::Cancelled,
            value: None,
            error_message: Some(message.into()),
            nested_status: Some("cancelled".to_owned()),
            output_handle: None,
        }
    }
}

pub trait CodemodeHostBridge: Send + Sync {
    fn tools(&self) -> Vec<CodemodeToolSpec>;
    fn namespace_descriptions(&self) -> BTreeMap<String, String> {
        BTreeMap::new()
    }
    fn invoke<'a>(
        &'a self,
        input: CodemodeToolCallInput,
        cancel: watch::Receiver<bool>,
    ) -> BoxFuture<'a, CodemodeToolCallReply>;
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodemodeExecutionRequest {
    pub session_id: String,
    pub turn_id: String,
    pub source: String,
    #[serde(default)]
    pub store_snapshot: BTreeMap<String, Value>,
    #[serde(default)]
    pub limits: CodemodeLimits,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodemodeExecutionResult {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<CodemodeError>,
    pub output: Vec<CodemodeOutputItem>,
    pub calls: Vec<CodemodeCallRecord>,
    pub store_writes: CodemodeStoreWrites,
    pub parsed_options: CodemodeSourceOptions,
    pub fuel_consumed: u64,
    pub elapsed_ms: u64,
}

type BoxedSyncToolFn = Box<dyn Fn(CodemodeToolCallInput) -> CodemodeToolCallReply + Send + Sync>;

/// Lightweight in-memory host bridge for standalone tests and benchmarks.
#[derive(Default)]
pub struct InMemoryHostBridge {
    specs: Vec<CodemodeToolSpec>,
    namespaces: BTreeMap<String, String>,
    handlers: BTreeMap<String, BoxedSyncToolFn>,
}

impl InMemoryHostBridge {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_namespace_description(mut self, ns: impl Into<String>, desc: impl Into<String>) -> Self {
        self.namespaces.insert(ns.into(), desc.into());
        self
    }

    pub fn register<F>(&mut self, spec: CodemodeToolSpec, handler: F)
    where
        F: Fn(CodemodeToolCallInput) -> CodemodeToolCallReply + Send + Sync + 'static,
    {
        let name = spec.name.clone();
        self.specs.push(spec);
        self.handlers.insert(name, Box::new(handler));
    }
}

impl CodemodeHostBridge for InMemoryHostBridge {
    fn tools(&self) -> Vec<CodemodeToolSpec> {
        self.specs.clone()
    }

    fn namespace_descriptions(&self) -> BTreeMap<String, String> {
        self.namespaces.clone()
    }

    fn invoke<'a>(
        &'a self,
        input: CodemodeToolCallInput,
        cancel: watch::Receiver<bool>,
    ) -> BoxFuture<'a, CodemodeToolCallReply> {
        let reply = if *cancel.borrow() {
            CodemodeToolCallReply::cancelled("execution cancelled before tool dispatch")
        } else if let Some(handler) = self.handlers.get(&input.tool_name) {
            handler(input)
        } else {
            CodemodeToolCallReply::err(format!("unknown tool `{}`", input.tool_name))
        };
        Box::pin(async move { reply })
    }
}
