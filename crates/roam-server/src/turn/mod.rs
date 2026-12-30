//! Durable agent turn runtime (`TurnDriver`, `ThingHarness`, `ThingToolRegistry`,
//! `RoamSessionStorage`, streaming provider client, and authenticated HTTP/WS routes).

pub mod driver;
pub mod http;
pub mod provider;
pub mod storage;
pub mod tools;
pub mod types;

pub use driver::{ImageInput, StartTurnInput, ThingHarness, TurnDriver};
pub use http::{
    HARNESS_CANCEL_PATH, HARNESS_COMPACT_PATH, HARNESS_QUEUE_PATH, HARNESS_RESTART_WORKER_PATH, HARNESS_STATE_PATH,
    HARNESS_TURN_PATH, HARNESS_WS_COMPAT_PATH, HARNESS_WS_PATH, HARNESS_WS_SUBPROTOCOL, handle_harness_ws_upgrade,
    mount_harness_routes,
};
pub use provider::{
    HttpSseProvider, ProviderChunk, ProviderEvent, ProviderRequest, ScriptedProvider, StreamingProvider,
};
pub use storage::{EpochFence, RoamSessionStorage};
pub use tools::{
    DefaultToolAuthorizer, FnToolHandler, SessionAccessContext, ThingToolRegistry, ToolAccessAuthorizer,
    ToolCallRequest, ToolDefinition, ToolDispatcher, ToolHandler, validate_json_schema,
};
pub use types::{
    CompactionMarker, DEFAULT_LARGE_OUTPUT_THRESHOLD_BYTES, DEFAULT_MAX_IMAGE_EDGE_PX, DEFAULT_TOOL_TIMEOUT_MS,
    DEFAULT_TURN_TIMEOUT_MS, HarnessStreamEvent, ImageAttachment, ImageFitSpec, OutputRef, QueuedInputKind,
    QueuedTurnInput, ToolCallOutcome, TurnDeadline, TurnError, TurnPart, TurnProvenance, TurnState,
    TurnTranscriptSnapshot, TurnUsage, fit_image_metadata,
};
