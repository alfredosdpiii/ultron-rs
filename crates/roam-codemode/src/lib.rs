//! Isolated JavaScript `codemode` runtime hosting pinned `quickjs-wasi` (`3.6.2`)
//! inside `wasmtime` + `wasmtime-wasi` with zero workspace `unsafe`, bounded memory,
//! fuel, and wall-clock limits.

#![forbid(unsafe_code)]

pub mod discovery;
mod host_bridge;
pub mod image;
pub mod names;
pub mod prelude;
pub mod ranking;
pub mod source;
pub mod types;
pub mod wasm_runtime;

pub use discovery::{
    NamespaceCatalog, NamespaceEntry, SearchCatalogResult, describe_namespace, render_declarations, search_catalog,
};
pub use image::{ImageFitMetadata, ParsedImageItem, fit_image_dimensions, parse_image_input};
pub use names::{comparable_name, find_tool_named, pending_namespace_of, to_codemode_identifier};
pub use ranking::{SearchDocument, rank_documents, tokenize_query};
pub use source::{
    CODEMODE_OPTIONS_PREFIX, CodemodeSourceError, CodemodeSourceOptions, MAX_TIMEOUT_MS, ParsedCodemodeSource,
    parse_codemode_source,
};
pub use types::{
    BoxFuture, CODEMODE_DEFAULT_HEAP_BYTES, CODEMODE_DEFAULT_MAX_FUEL, CODEMODE_DEFAULT_MAX_MEMORY_BYTES,
    CODEMODE_DEFAULT_MAX_OUTPUT_BYTES, CODEMODE_DEFAULT_MAX_OUTPUT_ITEMS, CODEMODE_DEFAULT_MAX_STACK_BYTES,
    CODEMODE_DEFAULT_WALL_CLOCK_MS, CodemodeCallRecord, CodemodeCallStatus, CodemodeError, CodemodeErrorKind,
    CodemodeExecutionRequest, CodemodeExecutionResult, CodemodeHostBridge, CodemodeLimits, CodemodeOutputHandle,
    CodemodeOutputItem, CodemodeStoreWrites, CodemodeToolCallInput, CodemodeToolCallReply, CodemodeToolSpec,
    DEFAULT_MAX_IMAGE_EDGE_PX, InMemoryHostBridge, MAX_STORE_TOTAL_CHARS, MAX_STORE_VALUE_CHARS,
};
pub use wasm_runtime::{QUICKJS_WASM_SHA256, QUICKJS_WASM_VERSION, QuickJsWasmEngine};
