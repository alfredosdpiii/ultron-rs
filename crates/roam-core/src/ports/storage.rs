use crate::id::{ConversationId, Sequence, SubmissionId, TaskId};
use crate::wire::codec_error::{ChordError, ChordErrorCode, ChordErrorReason};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

pub const CHORD_SQLITE_SCHEMA_VERSION: u32 = 4;
pub const CHORD_WAL_AUTOCHECKPOINT_PAGES: u32 = 1000;
pub const CHORD_MIGRATION_CHUNK_SIZE: usize = 100;
pub const CHORD_ROW_VERSION_COLUMN: &str = "$v";
pub const CHORD_SYSTEM_TABLES: [&str; 5] = [
    "chord_meta",
    "chord_tables",
    "chord_documents",
    "chord_revisions",
    "chord_outbox",
];
pub const DURABLE_SQLITE_SCHEMA_VERSION: u32 = 3;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChordStoreConfig {
    pub journal_mode: String,
    pub synchronous: String,
    pub wal_autocheckpoint: u32,
    pub schema_version: u32,
    pub migration_chunk_size: usize,
    pub checkpoint_truncate_on_close: bool,
}

impl Default for ChordStoreConfig {
    fn default() -> Self {
        Self {
            journal_mode: "WAL".to_owned(),
            synchronous: "NORMAL".to_owned(),
            wal_autocheckpoint: CHORD_WAL_AUTOCHECKPOINT_PAGES,
            schema_version: CHORD_SQLITE_SCHEMA_VERSION,
            migration_chunk_size: CHORD_MIGRATION_CHUNK_SIZE,
            checkpoint_truncate_on_close: true,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskSignalWait {
    pub signal: String,
    pub key: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum TaskState {
    Pending,
    Running,
    Sleeping {
        checkpoint: Value,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        until: Option<i64>,
        #[serde(default)]
        signals: Vec<TaskSignalWait>,
    },
    Completed {
        result: Value,
    },
    Failed {
        error: Value,
    },
    Aborted,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SubmissionType {
    User,
    Steer,
    FollowUp,
    Continue,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DurableTaskRecord {
    pub id: TaskId,
    pub conversation_id: ConversationId,
    pub kind: String,
    pub version: u32,
    pub background: bool,
    pub abort_requested: bool,
    pub input: Value,
    pub state: TaskState,
    #[serde(default)]
    pub memos: Map<String, Value>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DurableSubmissionRecord {
    pub id: SubmissionId,
    pub conversation_id: ConversationId,
    pub request_id: String,
    #[serde(rename = "type")]
    pub submission_type: SubmissionType,
    pub status: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CommitBatch {
    pub commands: Vec<Value>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BatchReceipt {
    pub seq: Sequence,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CommitResult {
    Stored { stored: usize },
    Refused { stored: usize, refused_message: String },
}

/// Validates plain-text indexed strings for Durable SQLite schema v3 (rejects NUL bytes; Rust `&str` already
/// forbids lone UTF-16 surrogates, while JSON string boundaries may carry escaped surrogates before decoding).
pub fn validate_durable_plain_text(text: &str) -> Result<(), ChordError> {
    if text.as_bytes().contains(&0) {
        return Err(ChordError {
            code: ChordErrorCode::Invalid,
            reason: Some(ChordErrorReason::Args),
            message: "durable indexed string must not contain NUL bytes".to_owned(),
            details: None,
        });
    }
    Ok(())
}

/// Durable storage port supporting multi-batch partial-prefix commit semantics (Gate B).
pub trait DurableStoragePort: Send + Sync {
    fn schema_version(&self) -> u32;

    /// Commits `batches` in order, invoking `on_receipt` for each stored batch and stopping at the first
    /// refused or malformed batch while preserving the committed prefix.
    fn commit(
        &self,
        batches: &[CommitBatch],
        on_receipt: &mut dyn FnMut(BatchReceipt),
    ) -> Result<CommitResult, ChordError>;

    fn list_sleeping_tasks(&self, conversation: Option<&ConversationId>) -> Result<Vec<DurableTaskRecord>, ChordError>;

    fn read_submission(&self, id: &SubmissionId) -> Result<Option<DurableSubmissionRecord>, ChordError>;
}
