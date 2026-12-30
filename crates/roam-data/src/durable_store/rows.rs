//! Mapping between typed Durable records and SQLite schema v3 columns, plus plain-text validation.

use durable::{
    DocumentAddress, DocumentCreate, DocumentPoint, DocumentRecord, DocumentScope, StorageError, StorageWrite,
    SubmissionStatus, TaskStatus,
};
use roam_core::ports::storage::validate_durable_plain_text;
use serde::{Serialize, de::DeserializeOwned};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RecordTable {
    Conversation,
    Entry,
    Task,
    Submission,
    Document,
}

impl RecordTable {
    pub fn as_str(self) -> &'static str {
        match self {
            RecordTable::Conversation => "conversation",
            RecordTable::Entry => "entry",
            RecordTable::Task => "task",
            RecordTable::Submission => "submission",
            RecordTable::Document => "document",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, StorageError> {
        match raw {
            "conversation" => Ok(RecordTable::Conversation),
            "entry" => Ok(RecordTable::Entry),
            "task" => Ok(RecordTable::Task),
            "submission" => Ok(RecordTable::Submission),
            "document" => Ok(RecordTable::Document),
            other => Err(StorageError::Corrupt(format!("unknown record_type: {other}"))),
        }
    }
}

pub fn submission_status_str(status: SubmissionStatus) -> &'static str {
    match status {
        SubmissionStatus::Queued => "queued",
        SubmissionStatus::Placed => "placed",
        SubmissionStatus::Done => "done",
        SubmissionStatus::Unanswered => "unanswered",
    }
}

pub fn task_status_str(status: TaskStatus) -> &'static str {
    status.as_str()
}

pub fn encode_record_json<T: Serialize>(value: &T) -> Result<String, StorageError> {
    serde_json::to_string(value).map_err(|err| StorageError::Failed(format!("JSON encode failed: {err}")))
}

pub fn decode_record_json<T: DeserializeOwned>(raw: &str) -> Result<T, StorageError> {
    serde_json::from_str(raw).map_err(|err| StorageError::Corrupt(format!("JSON decode failed: {err}")))
}

pub fn encode_ops_json(ops: &[chord_delta::Op]) -> Result<String, StorageError> {
    let values: Vec<serde_json::Value> = ops.iter().map(chord_delta::Op::to_json).collect();
    encode_record_json(&values)
}

pub fn decode_ops_json(raw: &str) -> Result<Vec<chord_delta::Op>, StorageError> {
    let values: Vec<serde_json::Value> = decode_record_json(raw)?;
    values
        .iter()
        .map(|val| chord_delta::Op::from_json(val).map_err(|err| StorageError::Corrupt(err.to_string())))
        .collect()
}

/// Validates schema v3 plain-text indexed strings (rejects NUL bytes; Rust `&str` forbids lone UTF-16 surrogates).
pub fn validate_indexed_string(value: &str) -> Result<(), StorageError> {
    validate_durable_plain_text(value).map_err(|err| StorageError::Failed(err.message))
}

fn check_unicode_escape(raw_json: &str, idx: usize) -> Result<usize, StorageError> {
    if idx + 6 > raw_json.len() {
        return Ok(idx + 2);
    }
    let Ok(code) = u16::from_str_radix(&raw_json[idx + 2..idx + 6], 16) else {
        return Ok(idx + 2);
    };
    if code == 0 {
        return Err(StorageError::Failed(
            "durable indexed string must not contain NUL bytes".to_owned(),
        ));
    }
    if (0xD800..=0xDBFF).contains(&code) {
        let has_low_pair = idx + 12 <= raw_json.len()
            && &raw_json[idx + 6..idx + 8] == "\\u"
            && u16::from_str_radix(&raw_json[idx + 8..idx + 12], 16).is_ok_and(|low| (0xDC00..=0xDFFF).contains(&low));
        if !has_low_pair {
            return Err(StorageError::Failed(
                "durable indexed string must not contain lone UTF-16 surrogates".to_owned(),
            ));
        }
        return Ok(idx + 12);
    }
    if (0xDC00..=0xDFFF).contains(&code) {
        return Err(StorageError::Failed(
            "durable indexed string must not contain lone UTF-16 surrogates".to_owned(),
        ));
    }
    Ok(idx + 6)
}

/// Rejects escaped lone UTF-16 surrogates or `\u0000` in raw JSON text before decoding at untrusted boundaries.
pub fn validate_raw_json_plain_text(raw_json: &str) -> Result<(), StorageError> {
    let bytes = raw_json.as_bytes();
    let mut idx = 0;
    while idx < bytes.len() {
        if bytes[idx] != b'\\' || idx + 1 >= bytes.len() {
            idx += 1;
            continue;
        }
        if bytes[idx + 1] == b'\\' {
            idx += 2;
            continue;
        }
        if bytes[idx + 1] == b'u' {
            idx = check_unicode_escape(raw_json, idx)?;
            continue;
        }
        idx += 2;
    }
    Ok(())
}

/// Validates every indexed string field carried by a `StorageWrite` under schema v3.
pub fn validate_write_indexed_strings(write: &StorageWrite) -> Result<(), StorageError> {
    match write {
        StorageWrite::Task { value } => validate_indexed_string(&value.kind),
        StorageWrite::Submission { value } => {
            if let Some(request_id) = &value.request_id {
                validate_indexed_string(request_id)?;
            }
            Ok(())
        }
        StorageWrite::DocumentCreate { record, .. } | StorageWrite::DocumentCopy { record, .. } => {
            validate_indexed_string(&record.kind)?;
            if let Some(key) = &record.key {
                validate_indexed_string(key)?;
            }
            Ok(())
        }
        StorageWrite::Conversation { .. }
        | StorageWrite::Entry { .. }
        | StorageWrite::DocumentChange { .. }
        | StorageWrite::DocumentRetire { .. } => Ok(()),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ScopeColumns {
    pub scope_kind: &'static str,
    pub owner_id: i64,
}

pub fn scope_columns(scope: DocumentScope) -> ScopeColumns {
    match scope {
        DocumentScope::Session => ScopeColumns {
            scope_kind: "session",
            owner_id: 0,
        },
        DocumentScope::Conversation { conversation_id } => ScopeColumns {
            scope_kind: "conversation",
            owner_id: conversation_id.0 as i64,
        },
        DocumentScope::Task { task_id } => ScopeColumns {
            scope_kind: "task",
            owner_id: task_id.0 as i64,
        },
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct AddressParts {
    pub kind: String,
    pub scope_kind: &'static str,
    pub owner_id: i64,
    pub family: i64,
    pub key_value: String,
}

impl AddressParts {
    pub fn new(kind: &str, scope: DocumentScope, key: Option<&str>) -> Self {
        let cols = scope_columns(scope);
        Self {
            kind: kind.to_owned(),
            scope_kind: cols.scope_kind,
            owner_id: cols.owner_id,
            family: i64::from(key.is_some()),
            key_value: key.unwrap_or_default().to_owned(),
        }
    }

    pub fn from_create(record: &DocumentCreate) -> Self {
        Self::new(&record.kind, record.scope, record.key.as_deref())
    }

    pub fn from_address(address: &DocumentAddress) -> Self {
        Self::new(&address.kind, address.scope, address.key.as_deref())
    }

    pub fn from_record(record: &DocumentRecord) -> Self {
        Self::from_create(&record.identity)
    }
}

pub fn is_current_only(record: &DocumentRecord) -> bool {
    record.identity.is_current_only()
}

pub fn is_alive_at(record: &DocumentRecord, at: DocumentPoint) -> bool {
    record.is_alive_at(at)
}

pub fn write_claim(write: &StorageWrite) -> Option<(u64, RecordTable)> {
    match write {
        StorageWrite::Conversation { value } => Some((value.id.0, RecordTable::Conversation)),
        StorageWrite::Entry { value } => Some((value.id.0, RecordTable::Entry)),
        StorageWrite::Task { value } => Some((value.id.0, RecordTable::Task)),
        StorageWrite::Submission { value } => Some((value.id.0, RecordTable::Submission)),
        StorageWrite::DocumentCreate { record, .. } | StorageWrite::DocumentCopy { record, .. } => {
            Some((record.id.0, RecordTable::Document))
        }
        StorageWrite::DocumentChange { .. } | StorageWrite::DocumentRetire { .. } => None,
    }
}

pub fn to_i64(id: u64) -> Result<i64, StorageError> {
    i64::try_from(id).map_err(|_| StorageError::Failed(format!("ID {id} exceeds SQLite INTEGER range")))
}
