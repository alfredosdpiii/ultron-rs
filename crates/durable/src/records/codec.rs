//! Monomorphic JSON codecs for durable record and write types.

use super::{
    AbortReason, ConversationOwner, ConversationParent, ConversationRecord, DocumentContent,
    DocumentCopySource, DocumentCreate, DocumentFork, DocumentHistory, DocumentPoint,
    DocumentRecord, DocumentScope, EntryRecord, JoinPolicy, ScanOrder, Seq, StorageWrite,
    SubmissionRecord, SubmissionStatus, SubmissionType, TaskOutcome, TaskOutcomeError, TaskRecord,
    TaskState, TaskStatus,
};
use chord_delta::Op;
use ultron_json::{
    JsonDecode, JsonDecodeError, JsonEncode, JsonMap, JsonValue as Value, expect_object,
    impl_json_string_enum, optional_field, optional_field_or, require_field,
};

pub(super) fn reject_unknown_fields(
    object: &JsonMap,
    allowed: &[&str],
) -> Result<(), JsonDecodeError> {
    for key in object.keys() {
        if !allowed.contains(&key.as_str()) {
            return Err(JsonDecodeError::new(format!("unknown field '{key}'")));
        }
    }
    Ok(())
}

/// `Some(value)` for a present field, `null` included: `data: null` is a stored value, not an absent one.
pub(super) fn present_field(object: &JsonMap, field: &str) -> Option<Value> {
    object.get(field).cloned()
}

pub(super) fn insert_optional<T: JsonEncode>(map: &mut JsonMap, key: &str, value: &Option<T>) {
    if let Some(inner) = value {
        map.insert(String::from(key), inner.to_json());
    }
}

impl_json_string_enum!(TaskStatus {
    Pending => "pending",
    Running => "running",
    Waiting => "waiting",
    Completing => "completing",
    Terminal => "terminal",
});

impl_json_string_enum!(JoinPolicy {
    FailFast => "failFast",
    AllSettled => "allSettled",
});

impl_json_string_enum!(AbortReason {
    Restart => "restart",
});

impl_json_string_enum!(SubmissionType {
    Input => "input",
    Write => "write",
});

impl_json_string_enum!(SubmissionStatus {
    Queued => "queued",
    Placed => "placed",
    Done => "done",
    Unanswered => "unanswered",
});

impl_json_string_enum!(DocumentHistory {
    Latest => "latest",
    Rewindable => "rewindable",
});

impl_json_string_enum!(DocumentFork {
    AsOf => "asOf",
    Current => "current",
    Initial => "initial",
});

impl_json_string_enum!(ScanOrder {
    Ascending => "ascending",
    Descending => "descending",
});

impl JsonEncode for ConversationParent {
    fn to_json(&self) -> Value {
        let mut map = JsonMap::with_capacity(2);
        map.insert(
            String::from("conversationId"),
            self.conversation_id.to_json(),
        );
        map.insert(String::from("at"), self.at.to_json());
        Value::Object(map)
    }
}

impl JsonDecode for ConversationParent {
    fn from_json(value: &Value) -> Result<Self, JsonDecodeError> {
        let object = expect_object(value)?;
        reject_unknown_fields(object, &["conversationId", "at"])?;
        Ok(Self {
            conversation_id: require_field(object, "conversationId")?,
            at: require_field(object, "at")?,
        })
    }
}

impl JsonEncode for ConversationOwner {
    fn to_json(&self) -> Value {
        let mut map = JsonMap::with_capacity(2);
        map.insert(
            String::from("conversationId"),
            self.conversation_id.to_json(),
        );
        map.insert(String::from("taskId"), self.task_id.to_json());
        Value::Object(map)
    }
}

impl JsonDecode for ConversationOwner {
    fn from_json(value: &Value) -> Result<Self, JsonDecodeError> {
        let object = expect_object(value)?;
        reject_unknown_fields(object, &["conversationId", "taskId"])?;
        Ok(Self {
            conversation_id: require_field(object, "conversationId")?,
            task_id: require_field(object, "taskId")?,
        })
    }
}

impl JsonEncode for ConversationRecord {
    fn to_json(&self) -> Value {
        let mut map = JsonMap::with_capacity(3);
        map.insert(String::from("id"), self.id.to_json());
        insert_optional(&mut map, "parent", &self.parent);
        insert_optional(&mut map, "owner", &self.owner);
        Value::Object(map)
    }
}

impl JsonDecode for ConversationRecord {
    fn from_json(value: &Value) -> Result<Self, JsonDecodeError> {
        let object = expect_object(value)?;
        reject_unknown_fields(object, &["id", "parent", "owner"])?;
        Ok(Self {
            id: require_field(object, "id")?,
            parent: optional_field(object, "parent")?,
            owner: optional_field(object, "owner")?,
        })
    }
}

impl JsonEncode for EntryRecord {
    fn to_json(&self) -> Value {
        let mut map = JsonMap::with_capacity(8);
        map.insert(String::from("id"), self.id.to_json());
        map.insert(
            String::from("conversationId"),
            self.conversation_id.to_json(),
        );
        map.insert(String::from("kind"), self.kind.to_json());
        insert_optional(&mut map, "model", &self.model);
        insert_optional(&mut map, "data", &self.data);
        insert_optional(&mut map, "head", &self.head);
        insert_optional(&mut map, "edits", &self.edits);
        insert_optional(&mut map, "byTaskId", &self.by_task_id);
        Value::Object(map)
    }
}

impl JsonDecode for EntryRecord {
    fn from_json(value: &Value) -> Result<Self, JsonDecodeError> {
        let object = expect_object(value)?;
        reject_unknown_fields(
            object,
            &[
                "id",
                "conversationId",
                "kind",
                "model",
                "data",
                "head",
                "edits",
                "byTaskId",
            ],
        )?;
        Ok(Self {
            id: require_field(object, "id")?,
            conversation_id: require_field(object, "conversationId")?,
            kind: require_field(object, "kind")?,
            model: optional_field(object, "model")?,
            data: present_field(object, "data"),
            head: optional_field(object, "head")?,
            edits: optional_field(object, "edits")?,
            by_task_id: optional_field(object, "byTaskId")?,
        })
    }
}

impl JsonEncode for TaskOutcomeError {
    fn to_json(&self) -> Value {
        let mut map = JsonMap::with_capacity(2);
        map.insert(String::from("message"), self.message.to_json());
        insert_optional(&mut map, "detail", &self.detail);
        Value::Object(map)
    }
}

impl JsonDecode for TaskOutcomeError {
    fn from_json(value: &Value) -> Result<Self, JsonDecodeError> {
        let object = expect_object(value)?;
        reject_unknown_fields(object, &["message", "detail"])?;
        Ok(Self {
            message: require_field(object, "message")?,
            detail: present_field(object, "detail"),
        })
    }
}

impl JsonEncode for TaskOutcome {
    fn to_json(&self) -> Value {
        let mut map = JsonMap::with_capacity(3);
        match self {
            TaskOutcome::Completed { result } => {
                map.insert(String::from("status"), Value::from("completed"));
                map.insert(String::from("result"), result.clone());
            }
            TaskOutcome::Failed { error, result } => {
                map.insert(String::from("status"), Value::from("failed"));
                map.insert(String::from("error"), error.to_json());
                insert_optional(&mut map, "result", result);
            }
            TaskOutcome::Aborted { reason, result } => {
                map.insert(String::from("status"), Value::from("aborted"));
                insert_optional(&mut map, "reason", reason);
                insert_optional(&mut map, "result", result);
            }
            TaskOutcome::Orphaned { reason } => {
                map.insert(String::from("status"), Value::from("orphaned"));
                map.insert(String::from("reason"), reason.to_json());
            }
            TaskOutcome::Faulted { error } => {
                map.insert(String::from("status"), Value::from("faulted"));
                map.insert(String::from("error"), error.to_json());
            }
        }
        Value::Object(map)
    }
}

impl JsonDecode for TaskOutcome {
    fn from_json(value: &Value) -> Result<Self, JsonDecodeError> {
        let object = expect_object(value)?;
        let status: String = require_field(object, "status")?;
        match status.as_str() {
            "completed" => {
                reject_unknown_fields(object, &["status", "result"])?;
                Ok(TaskOutcome::Completed {
                    result: require_field(object, "result")?,
                })
            }
            "failed" => {
                reject_unknown_fields(object, &["status", "error", "result"])?;
                Ok(TaskOutcome::Failed {
                    error: require_field(object, "error")?,
                    result: present_field(object, "result"),
                })
            }
            "aborted" => {
                reject_unknown_fields(object, &["status", "reason", "result"])?;
                Ok(TaskOutcome::Aborted {
                    reason: optional_field(object, "reason")?,
                    result: present_field(object, "result"),
                })
            }
            "orphaned" => {
                reject_unknown_fields(object, &["status", "reason"])?;
                Ok(TaskOutcome::Orphaned {
                    reason: require_field(object, "reason")?,
                })
            }
            "faulted" => {
                reject_unknown_fields(object, &["status", "error"])?;
                Ok(TaskOutcome::Faulted {
                    error: require_field(object, "error")?,
                })
            }
            other => Err(
                JsonDecodeError::new(format!("unknown TaskOutcome status '{other}'"))
                    .at_field("status"),
            ),
        }
    }
}

impl JsonEncode for TaskState {
    fn to_json(&self) -> Value {
        let mut map = JsonMap::with_capacity(4);
        match self {
            TaskState::Pending { checkpoint } => {
                map.insert(String::from("status"), Value::from("pending"));
                map.insert(String::from("checkpoint"), checkpoint.clone());
            }
            TaskState::Running { checkpoint } => {
                map.insert(String::from("status"), Value::from("running"));
                map.insert(String::from("checkpoint"), checkpoint.clone());
            }
            TaskState::Waiting {
                checkpoint,
                on,
                policy,
            } => {
                map.insert(String::from("status"), Value::from("waiting"));
                map.insert(String::from("checkpoint"), checkpoint.clone());
                map.insert(String::from("on"), on.to_json());
                map.insert(String::from("policy"), policy.to_json());
            }
            TaskState::Completing { outcome } => {
                map.insert(String::from("status"), Value::from("completing"));
                map.insert(String::from("outcome"), outcome.to_json());
            }
            TaskState::Terminal { outcome } => {
                map.insert(String::from("status"), Value::from("terminal"));
                map.insert(String::from("outcome"), outcome.to_json());
            }
        }
        Value::Object(map)
    }
}

impl JsonDecode for TaskState {
    fn from_json(value: &Value) -> Result<Self, JsonDecodeError> {
        let object = expect_object(value)?;
        let status: String = require_field(object, "status")?;
        match status.as_str() {
            "pending" => {
                reject_unknown_fields(object, &["status", "checkpoint"])?;
                Ok(TaskState::Pending {
                    checkpoint: require_field(object, "checkpoint")?,
                })
            }
            "running" => {
                reject_unknown_fields(object, &["status", "checkpoint"])?;
                Ok(TaskState::Running {
                    checkpoint: require_field(object, "checkpoint")?,
                })
            }
            "waiting" => {
                reject_unknown_fields(object, &["status", "checkpoint", "on", "policy"])?;
                Ok(TaskState::Waiting {
                    checkpoint: require_field(object, "checkpoint")?,
                    on: require_field(object, "on")?,
                    policy: require_field(object, "policy")?,
                })
            }
            "completing" => {
                reject_unknown_fields(object, &["status", "outcome"])?;
                Ok(TaskState::Completing {
                    outcome: require_field(object, "outcome")?,
                })
            }
            "terminal" => {
                reject_unknown_fields(object, &["status", "outcome"])?;
                Ok(TaskState::Terminal {
                    outcome: require_field(object, "outcome")?,
                })
            }
            other => Err(
                JsonDecodeError::new(format!("unknown TaskState status '{other}'"))
                    .at_field("status"),
            ),
        }
    }
}

impl JsonEncode for TaskRecord {
    fn to_json(&self) -> Value {
        let mut map = JsonMap::with_capacity(14);
        map.insert(String::from("id"), self.id.to_json());
        map.insert(
            String::from("conversationId"),
            self.conversation_id.to_json(),
        );
        map.insert(String::from("kind"), self.kind.to_json());
        map.insert(String::from("version"), self.version.to_json());

        map.insert(String::from("input"), self.input.clone());
        insert_optional(&mut map, "owner", &self.owner);
        map.insert(String::from("background"), self.background.to_json());
        map.insert(String::from("abortRequested"), self.abort_requested.to_json());
        insert_optional(&mut map, "abortReason", &self.abort_reason);

        if self.abandon_on_restart {
            map.insert(String::from("abandonOnRestart"), Value::Bool(true));
        }
        insert_optional(&mut map, "startedAt", &self.started_at);
        insert_optional(&mut map, "endedAt", &self.ended_at);

        map.insert(String::from("state"), self.state.to_json());
        insert_optional(&mut map, "memos", &self.memos);
        Value::Object(map)
    }
}

impl JsonDecode for TaskRecord {
    fn from_json(value: &Value) -> Result<Self, JsonDecodeError> {
        let object = expect_object(value)?;
        reject_unknown_fields(
            object,
            &[
                "id",
                "conversationId",
                "kind",
                "version",
                "input",
                "owner",
                "background",
                "abortRequested",
                "abortReason",
                "abandonOnRestart",
                "startedAt",
                "endedAt",
                "state",
                "memos",
            ],
        )?;
        Ok(Self {
            id: require_field(object, "id")?,
            conversation_id: require_field(object, "conversationId")?,
            kind: require_field(object, "kind")?,
            version: require_field(object, "version")?,
            input: require_field(object, "input")?,
            owner: optional_field(object, "owner")?,
            background: require_field(object, "background")?,
            abort_requested: require_field(object, "abortRequested")?,
            abort_reason: optional_field(object, "abortReason")?,
            abandon_on_restart: optional_field_or(object, "abandonOnRestart", false)?,
            started_at: optional_field(object, "startedAt")?,
            ended_at: optional_field(object, "endedAt")?,
            state: require_field(object, "state")?,
            memos: optional_field(object, "memos")?,
        })
    }
}

impl JsonEncode for SubmissionRecord {
    fn to_json(&self) -> Value {
        let mut map = JsonMap::with_capacity(9);
        map.insert(String::from("id"), self.id.to_json());
        map.insert(
            String::from("conversationId"),
            self.conversation_id.to_json(),
        );
        insert_optional(&mut map, "requestId", &self.request_id);
        map.insert(String::from("type"), self.kind.to_json());
        map.insert(String::from("status"), self.status.to_json());
        insert_optional(&mut map, "entry", &self.entry);
        insert_optional(&mut map, "answer", &self.answer);
        insert_optional(&mut map, "reason", &self.reason);
        insert_optional(&mut map, "detail", &self.detail);
        Value::Object(map)
    }
}

impl JsonDecode for SubmissionRecord {
    fn from_json(value: &Value) -> Result<Self, JsonDecodeError> {
        let object = expect_object(value)?;
        reject_unknown_fields(
            object,
            &[
                "id",
                "conversationId",
                "requestId",
                "type",
                "status",
                "entry",
                "answer",
                "reason",
                "detail",
            ],
        )?;
        Ok(Self {
            id: require_field(object, "id")?,
            conversation_id: require_field(object, "conversationId")?,
            request_id: optional_field(object, "requestId")?,
            kind: require_field(object, "type")?,
            status: require_field(object, "status")?,
            entry: optional_field(object, "entry")?,
            answer: optional_field(object, "answer")?,
            reason: optional_field(object, "reason")?,
            detail: present_field(object, "detail"),
        })
    }
}

impl JsonEncode for DocumentScope {
    fn to_json(&self) -> Value {
        let mut map = JsonMap::with_capacity(2);
        match self {
            DocumentScope::Session => {
                map.insert(String::from("kind"), Value::from("session"));
            }
            DocumentScope::Conversation { conversation_id } => {
                map.insert(String::from("kind"), Value::from("conversation"));
                map.insert(String::from("conversationId"), conversation_id.to_json());
            }
            DocumentScope::Task { task_id } => {
                map.insert(String::from("kind"), Value::from("task"));
                map.insert(String::from("taskId"), task_id.to_json());
            }
        }
        Value::Object(map)
    }
}

impl JsonDecode for DocumentScope {
    fn from_json(value: &Value) -> Result<Self, JsonDecodeError> {
        let object = expect_object(value)?;
        let kind: String = require_field(object, "kind")?;
        match kind.as_str() {
            "session" => {
                reject_unknown_fields(object, &["kind"])?;
                Ok(DocumentScope::Session)
            }
            "conversation" => {
                reject_unknown_fields(object, &["kind", "conversationId"])?;
                Ok(DocumentScope::Conversation {
                    conversation_id: require_field(object, "conversationId")?,
                })
            }
            "task" => {
                reject_unknown_fields(object, &["kind", "taskId"])?;
                Ok(DocumentScope::Task {
                    task_id: require_field(object, "taskId")?,
                })
            }
            other => Err(
                JsonDecodeError::new(format!("unknown DocumentScope kind '{other}'"))
                    .at_field("kind"),
            ),
        }
    }
}

fn encode_document_create_fields(record: &DocumentCreate, map: &mut JsonMap) {
    map.insert(String::from("id"), record.id.to_json());
    map.insert(String::from("kind"), record.kind.to_json());
    insert_optional(map, "key", &record.key);
    map.insert(String::from("scope"), record.scope.to_json());
    insert_optional(map, "history", &record.history);
    insert_optional(map, "fork", &record.fork);
}

fn decode_document_create_fields(object: &JsonMap) -> Result<DocumentCreate, JsonDecodeError> {
    Ok(DocumentCreate {
        id: require_field(object, "id")?,
        kind: require_field(object, "kind")?,
        key: optional_field(object, "key")?,
        scope: require_field(object, "scope")?,
        history: optional_field(object, "history")?,
        fork: optional_field(object, "fork")?,
    })
}

impl JsonEncode for DocumentCreate {
    fn to_json(&self) -> Value {
        let mut map = JsonMap::with_capacity(6);
        encode_document_create_fields(self, &mut map);
        Value::Object(map)
    }
}

impl JsonDecode for DocumentCreate {
    fn from_json(value: &Value) -> Result<Self, JsonDecodeError> {
        decode_document_create_fields(expect_object(value)?)
    }
}

impl JsonEncode for DocumentRecord {
    fn to_json(&self) -> Value {
        let mut map = JsonMap::with_capacity(8);
        encode_document_create_fields(&self.identity, &mut map);
        map.insert(String::from("createdAt"), self.created_at.to_json());
        insert_optional(&mut map, "retiredAt", &self.retired_at);
        Value::Object(map)
    }
}

impl JsonDecode for DocumentRecord {
    fn from_json(value: &Value) -> Result<Self, JsonDecodeError> {
        let object = expect_object(value)?;
        Ok(Self {
            identity: decode_document_create_fields(object)?,
            created_at: require_field(object, "createdAt")?,
            retired_at: optional_field(object, "retiredAt")?,
        })
    }
}

fn decode_ops(object: &JsonMap) -> Result<Vec<Op>, JsonDecodeError> {
    let raw: Vec<Value> = require_field(object, "ops")?;
    let mut ops = Vec::with_capacity(raw.len());
    for (index, item) in raw.iter().enumerate() {
        let op = Op::from_json(item).map_err(|error| {
            JsonDecodeError::new(error.to_string())
                .at_index(index)
                .at_field("ops")
        })?;
        ops.push(op);
    }
    Ok(ops)
}

impl JsonEncode for DocumentContent {
    fn to_json(&self) -> Value {
        let mut map = JsonMap::with_capacity(3);
        match self {
            DocumentContent::Base { version, value } => {
                map.insert(String::from("kind"), Value::from("base"));
                map.insert(String::from("version"), version.to_json());
                map.insert(String::from("value"), Value::Object(value.clone()));
            }
            DocumentContent::Delta { version, ops } => {
                map.insert(String::from("kind"), Value::from("delta"));
                map.insert(String::from("version"), version.to_json());
                map.insert(
                    String::from("ops"),
                    Value::Array(ops.iter().map(Op::to_json).collect()),
                );
            }
        }
        Value::Object(map)
    }
}

impl JsonDecode for DocumentContent {
    fn from_json(value: &Value) -> Result<Self, JsonDecodeError> {
        let object = expect_object(value)?;
        let kind: String = require_field(object, "kind")?;
        match kind.as_str() {
            "base" => {
                reject_unknown_fields(object, &["kind", "version", "value"])?;
                Ok(DocumentContent::Base {
                    version: require_field(object, "version")?,
                    value: require_field(object, "value")?,
                })
            }
            "delta" => {
                reject_unknown_fields(object, &["kind", "version", "ops"])?;
                Ok(DocumentContent::Delta {
                    version: require_field(object, "version")?,
                    ops: decode_ops(object)?,
                })
            }
            other => Err(
                JsonDecodeError::new(format!("unknown DocumentContent kind '{other}'"))
                    .at_field("kind"),
            ),
        }
    }
}

impl JsonEncode for DocumentPoint {
    fn to_json(&self) -> Value {
        match self {
            DocumentPoint::Current => Value::from("current"),
            DocumentPoint::At(seq) => seq.to_json(),
        }
    }
}

impl JsonDecode for DocumentPoint {
    fn from_json(value: &Value) -> Result<Self, JsonDecodeError> {
        if let Some(text) = value.as_str() {
            if text == "current" {
                return Ok(DocumentPoint::Current);
            }
        } else if let Some(seq) = value.as_u64() {
            return Ok(DocumentPoint::At(Seq(seq)));
        }
        Err(JsonDecodeError::new(format!(
            "invalid document point: {value}"
        )))
    }
}

impl JsonEncode for DocumentCopySource {
    fn to_json(&self) -> Value {
        let mut map = JsonMap::with_capacity(2);
        map.insert(String::from("id"), self.id.to_json());
        map.insert(String::from("at"), self.at.to_json());
        Value::Object(map)
    }
}

impl JsonDecode for DocumentCopySource {
    fn from_json(value: &Value) -> Result<Self, JsonDecodeError> {
        let object = expect_object(value)?;
        reject_unknown_fields(object, &["id", "at"])?;
        Ok(Self {
            id: require_field(object, "id")?,
            at: require_field(object, "at")?,
        })
    }
}

fn encode_document_write(write: &StorageWrite, map: &mut JsonMap) {
    match write {
        StorageWrite::DocumentCreate { record, content } => {
            map.insert(String::from("type"), Value::from("document.create"));
            map.insert(String::from("record"), record.to_json());
            map.insert(String::from("content"), content.to_json());
        }
        StorageWrite::DocumentCopy { record, source } => {
            map.insert(String::from("type"), Value::from("document.copy"));
            map.insert(String::from("record"), record.to_json());
            map.insert(String::from("source"), source.to_json());
        }
        StorageWrite::DocumentChange { id, content } => {
            map.insert(String::from("type"), Value::from("document.change"));
            map.insert(String::from("id"), id.to_json());
            map.insert(String::from("content"), content.to_json());
        }
        StorageWrite::DocumentRetire { id } => {
            map.insert(String::from("type"), Value::from("document.retire"));
            map.insert(String::from("id"), id.to_json());
        }
        _ => unreachable!("table writes handled in StorageWrite::to_json"),
    }
}

impl JsonEncode for StorageWrite {
    fn to_json(&self) -> Value {
        let mut map = JsonMap::with_capacity(3);
        match self {
            StorageWrite::Conversation { value } => {
                map.insert(String::from("type"), Value::from("conversation"));
                map.insert(String::from("value"), value.to_json());
            }
            StorageWrite::Entry { value } => {
                map.insert(String::from("type"), Value::from("entry"));
                map.insert(String::from("value"), value.to_json());
            }
            StorageWrite::Task { value } => {
                map.insert(String::from("type"), Value::from("task"));
                map.insert(String::from("value"), value.to_json());
            }
            StorageWrite::Submission { value } => {
                map.insert(String::from("type"), Value::from("submission"));
                map.insert(String::from("value"), value.to_json());
            }
            _ => encode_document_write(self, &mut map),
        }
        Value::Object(map)
    }
}

fn decode_document_write(kind: &str, object: &JsonMap) -> Result<StorageWrite, JsonDecodeError> {
    match kind {
        "document.create" => {
            reject_unknown_fields(object, &["type", "record", "content"])?;
            Ok(StorageWrite::DocumentCreate {
                record: require_field(object, "record")?,
                content: require_field(object, "content")?,
            })
        }
        "document.copy" => {
            reject_unknown_fields(object, &["type", "record", "source"])?;
            Ok(StorageWrite::DocumentCopy {
                record: require_field(object, "record")?,
                source: require_field(object, "source")?,
            })
        }
        "document.change" => {
            reject_unknown_fields(object, &["type", "id", "content"])?;
            Ok(StorageWrite::DocumentChange {
                id: require_field(object, "id")?,
                content: require_field(object, "content")?,
            })
        }
        "document.retire" => {
            reject_unknown_fields(object, &["type", "id"])?;
            Ok(StorageWrite::DocumentRetire {
                id: require_field(object, "id")?,
            })
        }
        other => Err(
            JsonDecodeError::new(format!("unknown StorageWrite type '{other}'")).at_field("type"),
        ),
    }
}

impl JsonDecode for StorageWrite {
    fn from_json(value: &Value) -> Result<Self, JsonDecodeError> {
        let object = expect_object(value)?;
        let kind: String = require_field(object, "type")?;
        match kind.as_str() {
            "conversation" => {
                reject_unknown_fields(object, &["type", "value"])?;
                Ok(StorageWrite::Conversation {
                    value: require_field(object, "value")?,
                })
            }
            "entry" => {
                reject_unknown_fields(object, &["type", "value"])?;
                Ok(StorageWrite::Entry {
                    value: require_field(object, "value")?,
                })
            }
            "task" => {
                reject_unknown_fields(object, &["type", "value"])?;
                Ok(StorageWrite::Task {
                    value: require_field(object, "value")?,
                })
            }
            "submission" => {
                reject_unknown_fields(object, &["type", "value"])?;
                Ok(StorageWrite::Submission {
                    value: require_field(object, "value")?,
                })
            }
            other => decode_document_write(other, object),
        }
    }
}
