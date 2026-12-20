//! Durable record, write, and query shapes. Field names and tags serialize exactly as upstream `types.ts`.

mod codec;
mod query_codec;

use chord_delta::Op;
use ultron_json::{JsonDecode, JsonDecodeError, JsonEncode, JsonMap, JsonValue as Value};

/// JSON object used as the root of every durable document.
pub type JsonObject = JsonMap;

/// Backend-owned continuation state that callers only round-trip to the same scan.
pub type Cursor = JsonObject;

macro_rules! id_types {
    ($($(#[$doc:meta])* $name:ident),* $(,)?) => {$(
        $(#[$doc])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub struct $name(pub u64);

        impl JsonEncode for $name {
            fn to_json(&self) -> Value {
                self.0.to_json()
            }
        }

        impl JsonDecode for $name {
            fn from_json(value: &Value) -> Result<Self, JsonDecodeError> {
                u64::from_json(value).map(Self)
            }
        }
    )*};
}

id_types!(
    ConversationId,
    EntryId,
    TaskId,
    SubmissionId,
    DocumentId,
    /// Strictly increasing sequence of one atomic storage commit; gaps are permitted.
    Seq,
);

/// The root conversation always uses this reserved ID.
pub const ROOT_CONVERSATION_ID: ConversationId = ConversationId(1);

/// Largest ID a JavaScript number holds exactly; minting stops past it so IDs stay interchangeable with upstream.
pub const MAX_SAFE_ID: u64 = (1 << 53) - 1;

#[derive(Clone, Debug, PartialEq)]
pub struct ConversationRecord {
    pub id: ConversationId,
    /// Fork source and inclusive parent entry through which history is inherited.
    pub parent: Option<ConversationParent>,
    /// Creator edge used for attribution, subtree abort, and subtree idle waits.
    pub owner: Option<ConversationOwner>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ConversationParent {
    pub conversation_id: ConversationId,
    pub at: EntryId,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ConversationOwner {
    pub conversation_id: ConversationId,
    pub task_id: TaskId,
}

/// Immutable transcript event. `model` and `edits` stay JSON until the message model is ported (phase 4).
#[derive(Clone, Debug, PartialEq)]
pub struct EntryRecord {
    pub id: EntryId,
    pub conversation_id: ConversationId,
    pub kind: String,
    pub model: Option<Vec<Value>>,
    pub data: Option<Value>,
    pub head: Option<EntryId>,
    pub edits: Option<Vec<Value>>,
    pub by_task_id: Option<TaskId>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TaskStatus {
    Pending,
    Running,
    Waiting,
    Completing,
    Terminal,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JoinPolicy {
    FailFast,
    AllSettled,
}

/// Complete durable execution state of a task.
#[derive(Clone, Debug, PartialEq)]
pub enum TaskState {
    Pending {
        checkpoint: Value,
    },
    Running {
        checkpoint: Value,
    },
    Waiting {
        checkpoint: Value,
        on: Vec<TaskId>,
        policy: JoinPolicy,
    },
    Completing {
        outcome: TaskOutcome,
    },
    Terminal {
        outcome: TaskOutcome,
    },
}

impl TaskState {
    pub fn status(&self) -> TaskStatus {
        match self {
            TaskState::Pending { .. } => TaskStatus::Pending,
            TaskState::Running { .. } => TaskStatus::Running,
            TaskState::Waiting { .. } => TaskStatus::Waiting,
            TaskState::Completing { .. } => TaskStatus::Completing,
            TaskState::Terminal { .. } => TaskStatus::Terminal,
        }
    }
}

/// Durable reason and optional result recorded when a task becomes terminal.
#[derive(Clone, Debug, PartialEq)]
pub enum TaskOutcome {
    Completed {
        result: Value,
    },
    Failed {
        error: TaskOutcomeError,
        result: Option<Value>,
    },
    Aborted {
        reason: Option<String>,
        result: Option<Value>,
    },
    Orphaned {
        reason: String,
    },
    Faulted {
        error: TaskOutcomeError,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct TaskOutcomeError {
    pub message: String,
    pub detail: Option<Value>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AbortReason {
    Restart,
}

/// Complete replacement record for one durable task state machine.
#[derive(Clone, Debug, PartialEq)]
pub struct TaskRecord {
    pub id: TaskId,
    pub conversation_id: ConversationId,
    /// Registered task definition name.
    pub kind: String,
    pub version: u64,
    pub input: Value,
    /// Owning task of a child task; absent for a task its conversation owns.
    pub owner: Option<TaskId>,
    pub background: bool,
    pub abort_requested: bool,
    pub abort_reason: Option<AbortReason>,
    pub abandon_on_restart: bool,
    pub started_at: Option<u64>,
    pub ended_at: Option<u64>,
    pub state: TaskState,
    /// Small first-writer-wins values retained while the task can run.
    pub memos: Option<JsonObject>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SubmissionType {
    Input,
    Write,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SubmissionStatus {
    Queued,
    Placed,
    Done,
    Unanswered,
}

/// Durable lifecycle of one admitted user input or passive entry write. The Session supplies valid transitions.
#[derive(Clone, Debug, PartialEq)]
pub struct SubmissionRecord {
    pub id: SubmissionId,
    pub conversation_id: ConversationId,
    /// Host-provided deduplication key, scoped to the conversation.
    pub request_id: Option<String>,
    pub kind: SubmissionType,
    pub status: SubmissionStatus,
    pub entry: Option<EntryId>,
    pub answer: Option<EntryId>,
    pub reason: Option<String>,
    pub detail: Option<Value>,
}

/// Who owns a document.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DocumentScope {
    Session,
    Conversation { conversation_id: ConversationId },
    Task { task_id: TaskId },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DocumentHistory {
    Latest,
    Rewindable,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DocumentFork {
    AsOf,
    Current,
    Initial,
}

/// Fields supplied when storage creates and stamps a new [`DocumentRecord`].
#[derive(Clone, Debug, PartialEq)]
pub struct DocumentCreate {
    /// Unique incarnation ID; never reused when the same logical document is recreated.
    pub id: DocumentId,
    pub kind: String,
    /// Family member key; absent for singleton documents.
    pub key: Option<String>,
    pub scope: DocumentScope,
    /// Conversation documents only.
    pub history: Option<DocumentHistory>,
    /// Conversation documents only.
    pub fork: Option<DocumentFork>,
}

impl DocumentCreate {
    /// Session and task documents, and `latest` conversation documents, keep no history.
    pub fn is_current_only(&self) -> bool {
        !matches!(self.scope, DocumentScope::Conversation { .. })
            || self.history == Some(DocumentHistory::Latest)
    }
}

/// Persisted lifecycle record of one create-to-retire document incarnation.
#[derive(Clone, Debug, PartialEq)]
pub struct DocumentRecord {
    pub identity: DocumentCreate,
    /// Commit that created the incarnation.
    pub created_at: Seq,
    /// Commit that retired the incarnation; absent while it is current.
    pub retired_at: Option<Seq>,
}

impl DocumentRecord {
    pub fn is_alive_at(&self, at: DocumentPoint) -> bool {
        match at {
            DocumentPoint::Current => self.retired_at.is_none(),
            DocumentPoint::At(seq) => {
                self.created_at <= seq && self.retired_at.is_none_or(|retired| seq < retired)
            }
        }
    }
}

/// Complete checkpoint or Chord operation batch.
#[derive(Clone, Debug, PartialEq)]
pub enum DocumentContent {
    Base { version: u64, value: JsonObject },
    Delta { version: u64, ops: Vec<Op> },
}

impl DocumentContent {
    pub fn version(&self) -> u64 {
        match self {
            DocumentContent::Base { version, .. } | DocumentContent::Delta { version, .. } => {
                *version
            }
        }
    }
}

/// Current state or one historical commit, for document membership and content reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DocumentPoint {
    Current,
    At(Seq),
}

/// Exact persisted source of a definition-free document copy.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DocumentCopySource {
    pub id: DocumentId,
    pub at: DocumentPoint,
}

/// One record or document mutation in an atomic storage commit.
#[derive(Clone, Debug, PartialEq)]
#[expect(
    clippy::large_enum_variant,
    reason = "writes are short-lived batch items; boxing adds an allocation each"
)]
pub enum StorageWrite {
    Conversation {
        value: ConversationRecord,
    },
    Entry {
        value: EntryRecord,
    },
    Task {
        value: TaskRecord,
    },
    Submission {
        value: SubmissionRecord,
    },
    /// `content` must be a base.
    DocumentCreate {
        record: DocumentCreate,
        content: DocumentContent,
    },
    DocumentCopy {
        record: DocumentCreate,
        source: DocumentCopySource,
    },
    DocumentChange {
        id: DocumentId,
        content: DocumentContent,
    },
    DocumentRetire {
        id: DocumentId,
    },
}

/// ID order of a scan: `Ascending` is oldest first.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScanOrder {
    Ascending,
    Descending,
}

impl ScanOrder {
    pub fn as_str(self) -> &'static str {
        match self {
            ScanOrder::Ascending => "ascending",
            ScanOrder::Descending => "descending",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ConversationQuery {
    pub owner_conversation_id: Option<ConversationId>,
    pub owner_task_id: Option<TaskId>,
    /// Default ascending; with a cursor, the cursor's order.
    pub order: Option<ScanOrder>,
}

/// Inclusive ID bounds for a scan of one conversation's fork-aware history.
#[derive(Clone, Debug, PartialEq)]
pub struct EntryQuery {
    pub conversation_id: ConversationId,
    pub min_entry_id: Option<EntryId>,
    pub max_entry_id: Option<EntryId>,
    /// Default descending; with a cursor, the cursor's order.
    pub order: Option<ScanOrder>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct TaskQuery {
    pub conversation_id: Option<ConversationId>,
    pub kind: Option<String>,
    pub status: Option<TaskStatus>,
    pub abort_requested: Option<bool>,
    pub background: Option<bool>,
    pub order: Option<ScanOrder>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct SubmissionQuery {
    pub conversation_id: Option<ConversationId>,
    pub status: Option<SubmissionStatus>,
    pub order: Option<ScanOrder>,
}

/// Exact logical identity of a singleton (`key` absent) or one keyed family member.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct DocumentAddress {
    pub kind: String,
    pub scope: DocumentScope,
    pub key: Option<String>,
}

/// Incarnations alive in one exact scope at one point.
#[derive(Clone, Debug, PartialEq)]
pub struct DocumentQuery {
    pub scope: DocumentScope,
    pub at: DocumentPoint,
    pub kind: Option<String>,
}

/// One ordered scan result and its optional continuation.
#[derive(Clone, Debug, PartialEq)]
pub struct Page<T> {
    pub items: Vec<T>,
    pub next: Option<Cursor>,
}

/// An entry and the sequence of the commit that persisted it.
#[derive(Clone, Debug, PartialEq)]
pub struct StoredEntry {
    pub entry: EntryRecord,
    pub commit_seq: Seq,
}

/// Materialized value and stored definition version at a selected point.
#[derive(Clone, Debug, PartialEq)]
pub struct StoredDocument {
    pub record: DocumentRecord,
    pub version: u64,
    pub value: JsonObject,
    /// Deltas replayed after the selected base to materialize `value`.
    pub deltas_since_base: usize,
}
