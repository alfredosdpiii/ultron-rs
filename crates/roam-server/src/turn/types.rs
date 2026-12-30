//! Core domain types for `TurnDriver`, `thingHarness`, and `thingTools`.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fmt;

pub const DEFAULT_LARGE_OUTPUT_THRESHOLD_BYTES: usize = 4096;
pub const DEFAULT_MAX_IMAGE_EDGE_PX: u32 = 1568;
pub const DEFAULT_TURN_TIMEOUT_MS: u64 = 120_000;
pub const DEFAULT_TOOL_TIMEOUT_MS: u64 = 30_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TurnState {
    Idle,
    Streaming,
    WaitingTool,
    Cancelled,
    Completed,
    Failed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QueuedInputKind {
    Steering,
    FollowUp,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QueuedTurnInput {
    pub id: String,
    pub kind: QueuedInputKind,
    pub text: String,
    pub enqueued_at_ms: i64,
    #[serde(default)]
    pub drained: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TurnDeadline {
    pub turn_timeout_ms: u64,
    pub tool_timeout_ms: u64,
}

impl Default for TurnDeadline {
    fn default() -> Self {
        Self {
            turn_timeout_ms: DEFAULT_TURN_TIMEOUT_MS,
            tool_timeout_ms: DEFAULT_TOOL_TIMEOUT_MS,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TurnUsage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    #[serde(default)]
    pub cache_read_tokens: u64,
    #[serde(default)]
    pub cache_write_tokens: u64,
}

impl TurnUsage {
    pub fn total_tokens(&self) -> u64 {
        self.input_tokens
            .saturating_add(self.output_tokens)
            .saturating_add(self.cache_read_tokens)
            .saturating_add(self.cache_write_tokens)
    }

    pub fn accumulate(&mut self, other: &Self) {
        self.input_tokens = self.input_tokens.saturating_add(other.input_tokens);
        self.output_tokens = self.output_tokens.saturating_add(other.output_tokens);
        self.cache_read_tokens = self.cache_read_tokens.saturating_add(other.cache_read_tokens);
        self.cache_write_tokens = self.cache_write_tokens.saturating_add(other.cache_write_tokens);
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OutputRef {
    pub digest: String,
    pub byte_len: usize,
    pub content_type: String,
    pub preview: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImageFitSpec {
    pub original_width: u32,
    pub original_height: u32,
    pub fitted_width: u32,
    pub fitted_height: u32,
    pub scale_factor: f64,
    pub estimated_tokens: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImageAttachment {
    pub mime_type: String,
    pub byte_len: usize,
    pub ref_digest: Option<String>,
    pub fit: ImageFitSpec,
}

pub fn fit_image_metadata(width: u32, height: u32, max_edge: u32) -> ImageFitSpec {
    let w = width.max(1);
    let h = height.max(1);
    let cap = max_edge.max(1);
    let longest = w.max(h);
    let (fitted_width, fitted_height, scale_factor) = if longest <= cap {
        (w, h, 1.0)
    } else {
        let scale = f64::from(cap) / f64::from(longest);
        let fw = ((f64::from(w) * scale).round() as u32).max(1);
        let fh = ((f64::from(h) * scale).round() as u32).max(1);
        (fw, fh, scale)
    };
    let pixels = u64::from(fitted_width).saturating_mul(u64::from(fitted_height));
    let estimated_tokens = pixels.div_ceil(750).max(1);
    ImageFitSpec {
        original_width: w,
        original_height: h,
        fitted_width,
        fitted_height,
        scale_factor,
        estimated_tokens,
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum ToolCallOutcome {
    Succeeded {
        output: Value,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        output_ref: Option<OutputRef>,
        duration_ms: u64,
    },
    Denied {
        reason: String,
    },
    ValidationFailed {
        errors: Vec<String>,
    },
    TimedOut {
        deadline_ms: u64,
    },
    Cancelled {
        reason: String,
    },
    AmbiguousSideEffect {
        call_id: String,
        reason: String,
    },
    Failed {
        error: String,
    },
}

impl ToolCallOutcome {
    pub const fn status_label(&self) -> &'static str {
        match self {
            Self::Succeeded { .. } => "succeeded",
            Self::Denied { .. } => "denied",
            Self::ValidationFailed { .. } => "validation_failed",
            Self::TimedOut { .. } => "timed_out",
            Self::Cancelled { .. } => "cancelled",
            Self::AmbiguousSideEffect { .. } => "ambiguous_side_effect",
            Self::Failed { .. } => "failed",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TurnPart {
    TextDelta {
        turn_id: String,
        seq: u64,
        text: String,
    },
    ThinkingDelta {
        turn_id: String,
        seq: u64,
        text: String,
    },
    ToolCall {
        turn_id: String,
        seq: u64,
        call_id: String,
        tool_name: String,
        arguments: Value,
    },
    ToolResult {
        turn_id: String,
        seq: u64,
        call_id: String,
        tool_name: String,
        outcome: ToolCallOutcome,
    },
    Usage {
        turn_id: String,
        seq: u64,
        usage: TurnUsage,
    },
    StopReason {
        turn_id: String,
        seq: u64,
        reason: String,
    },
    Error {
        turn_id: String,
        seq: u64,
        message: String,
    },
    Compaction {
        entry_id: String,
        summary: String,
        compacted_entry_count: usize,
    },
    ImageAttachment {
        turn_id: String,
        seq: u64,
        attachment: ImageAttachment,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TurnProvenance {
    pub turn_id: String,
    pub session_id: String,
    pub worker_epoch: u64,
    pub provider: String,
    pub model: String,
    pub started_at_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_provider_byte_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_ws_part_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completed_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_entry_id: Option<String>,
    pub state: TurnState,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompactionMarker {
    pub entry_id: String,
    pub summary: String,
    pub compacted_entry_count: usize,
    pub created_at_ms: i64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TurnTranscriptSnapshot {
    pub session_id: String,
    pub worker_epoch: u64,
    pub active_state: TurnState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_turn_id: Option<String>,
    pub turns: Vec<TurnProvenance>,
    pub parts: Vec<TurnPart>,
    pub queued_inputs: Vec<QueuedTurnInput>,
    pub compactions: Vec<CompactionMarker>,
    pub usage_total: TurnUsage,
    pub post_cancel_writes_rejected: u64,
    pub stale_epoch_writes_rejected: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum HarnessStreamEvent {
    TurnStarted {
        session_id: String,
        turn_id: String,
        worker_epoch: u64,
        started_at_ms: i64,
    },
    Part {
        session_id: String,
        turn_id: String,
        worker_epoch: u64,
        emitted_at_ms: i64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        first_provider_byte_ms: Option<i64>,
        part: Box<TurnPart>,
    },
    TurnFinished {
        session_id: String,
        turn_id: String,
        worker_epoch: u64,
        state: TurnState,
        completed_at_ms: i64,
    },
    WorkerRestarted {
        session_id: String,
        worker_epoch: u64,
        recovered_ambiguous_calls: Vec<String>,
    },
    QueueUpdated {
        session_id: String,
        queued_inputs: Vec<QueuedTurnInput>,
    },
    Compacted {
        session_id: String,
        marker: CompactionMarker,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TurnError {
    AlreadyRunning { turn_id: String },
    Cancelled,
    EpochFenced { presented: u64, current: u64 },
    Storage(String),
    Provider(String),
    InvalidRequest(String),
    Unauthorized(String),
    NotFound(String),
}

impl TurnError {
    pub const fn code(&self) -> &'static str {
        match self {
            Self::AlreadyRunning { .. } => "turn_already_running",
            Self::Cancelled => "turn_cancelled",
            Self::EpochFenced { .. } => "epoch_fenced",
            Self::Storage(_) => "storage_error",
            Self::Provider(_) => "provider_error",
            Self::InvalidRequest(_) => "invalid_request",
            Self::Unauthorized(_) => "unauthorized",
            Self::NotFound(_) => "not_found",
        }
    }
}

impl fmt::Display for TurnError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AlreadyRunning { turn_id } => write!(f, "turn `{turn_id}` is already active"),
            Self::Cancelled => f.write_str("turn was cancelled"),
            Self::EpochFenced { presented, current } => {
                write!(f, "stale worker epoch {presented} fenced by current epoch {current}")
            }
            Self::Storage(msg)
            | Self::Provider(msg)
            | Self::InvalidRequest(msg)
            | Self::Unauthorized(msg)
            | Self::NotFound(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for TurnError {}

impl From<roam_core::ports::session_storage::StoragePortError> for TurnError {
    fn from(err: roam_core::ports::session_storage::StoragePortError) -> Self {
        Self::Storage(err.to_string())
    }
}
