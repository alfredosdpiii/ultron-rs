//! `roam_core::ports::storage::DurableStoragePort` adapter over `SqliteDurableStore`.

use crate::durable_store::SqliteDurableStore;
use crate::durable_store::rows::{submission_status_str, validate_raw_json_plain_text};
use crate::durable_store::schema::CURRENT_SCHEMA_VERSION;
use durable::{
    BatchCommitResult, ConversationId, Storage, StorageError, StorageWrite, SubmissionId, SubmissionRecord, TaskQuery,
    TaskRecord, TaskState, TaskStatus,
};
use roam_core::id::{
    ConversationId as RoamConversationId, Sequence as RoamSequence, SubmissionId as RoamSubmissionId,
    TaskId as RoamTaskId,
};
use roam_core::ports::storage::{
    BatchReceipt, CommitBatch, CommitResult, DurableStoragePort, DurableSubmissionRecord, DurableTaskRecord,
    SubmissionType as RoamSubmissionType, TaskSignalWait, TaskState as RoamTaskState,
};
use roam_core::wire::codec_error::{ChordError, ChordErrorCode, ChordErrorReason};
use std::fmt::Display;

fn internal_err(message: impl Into<String>) -> ChordError {
    ChordError {
        code: ChordErrorCode::Unavailable,
        reason: None,
        message: message.into(),
        details: None,
    }
}

fn invalid_arg_err(message: impl Into<String>) -> ChordError {
    ChordError {
        code: ChordErrorCode::Invalid,
        reason: Some(ChordErrorReason::Args),
        message: message.into(),
        details: None,
    }
}

fn storage_to_chord_err(err: StorageError) -> ChordError {
    match err {
        StorageError::Request(msg) => invalid_arg_err(msg),
        StorageError::Failed(msg) | StorageError::Corrupt(msg) => internal_err(msg),
    }
}

fn parse_u64_id(raw: &str, label: &str) -> Result<u64, ChordError> {
    raw.parse::<u64>()
        .map_err(|_| invalid_arg_err(format!("invalid numeric {label} id: {raw:?}")))
}

fn to_roam_id<T>(value: u64) -> Result<T, ChordError>
where
    T: TryFrom<String>,
    T::Error: Display,
{
    T::try_from(value.to_string()).map_err(|err| internal_err(err.to_string()))
}

fn parse_port_batch(batch: &CommitBatch) -> Result<Vec<StorageWrite>, String> {
    let mut writes = Vec::with_capacity(batch.commands.len());
    for cmd in &batch.commands {
        let serialized = serde_json::to_string(cmd).map_err(|err| err.to_string())?;
        validate_raw_json_plain_text(&serialized).map_err(|err| err.to_string())?;
        let write: StorageWrite = serde_json::from_value(cmd.clone()).map_err(|err| err.to_string())?;
        writes.push(write);
    }
    Ok(writes)
}

fn convert_sleeping_task(record: TaskRecord) -> Result<DurableTaskRecord, ChordError> {
    let state = match record.state {
        TaskState::Sleeping {
            checkpoint,
            until,
            signals,
        } => RoamTaskState::Sleeping {
            checkpoint,
            until: until.map(|u| u as i64),
            signals: signals
                .unwrap_or_default()
                .into_iter()
                .map(|s| TaskSignalWait {
                    signal: s.signal,
                    key: s.key,
                })
                .collect(),
        },
        _ => RoamTaskState::Pending,
    };
    Ok(DurableTaskRecord {
        id: to_roam_id::<RoamTaskId>(record.id.0)?,
        conversation_id: to_roam_id::<RoamConversationId>(record.conversation_id.0)?,
        kind: record.kind,
        version: u32::try_from(record.version).unwrap_or(u32::MAX),
        background: record.background,
        abort_requested: record.abort_requested,
        input: record.input,
        state,
        memos: record.memos.unwrap_or_default(),
    })
}

fn convert_submission_record(record: SubmissionRecord) -> Result<DurableSubmissionRecord, ChordError> {
    let submission_type = match record.kind {
        durable::SubmissionType::Input => RoamSubmissionType::User,
        durable::SubmissionType::Write => RoamSubmissionType::Steer,
        durable::SubmissionType::Continue => RoamSubmissionType::Continue,
    };
    Ok(DurableSubmissionRecord {
        id: to_roam_id::<RoamSubmissionId>(record.id.0)?,
        conversation_id: to_roam_id::<RoamConversationId>(record.conversation_id.0)?,
        request_id: record.request_id.unwrap_or_default(),
        submission_type,
        status: submission_status_str(record.status).to_owned(),
    })
}

impl DurableStoragePort for SqliteDurableStore {
    fn schema_version(&self) -> u32 {
        self.schema_version_number().unwrap_or(CURRENT_SCHEMA_VERSION)
    }

    fn commit(
        &self,
        batches: &[CommitBatch],
        on_receipt: &mut dyn FnMut(BatchReceipt),
    ) -> Result<CommitResult, ChordError> {
        let mut parsed = Vec::with_capacity(batches.len());
        let mut decode_refusal: Option<String> = None;
        for batch in batches {
            match parse_port_batch(batch) {
                Ok(writes) => parsed.push(writes),
                Err(msg) => {
                    decode_refusal = Some(msg);
                    break;
                }
            }
        }
        let mut receipts = Vec::new();
        let outcome = self
            .commit_batches_shared(&parsed, &mut |_, seq| receipts.push(seq))
            .map_err(storage_to_chord_err)?;
        for seq in receipts {
            let sequence = RoamSequence::new(seq.0).map_err(|e| internal_err(e.to_string()))?;
            on_receipt(BatchReceipt { seq: sequence });
        }
        match outcome {
            BatchCommitResult::Refused { stored, error } => Ok(CommitResult::Refused {
                stored,
                refused_message: error.to_string(),
            }),
            BatchCommitResult::Stored { stored } => match decode_refusal {
                Some(refused_message) => Ok(CommitResult::Refused {
                    stored,
                    refused_message,
                }),
                None => Ok(CommitResult::Stored { stored }),
            },
        }
    }

    fn list_sleeping_tasks(
        &self,
        conversation: Option<&RoamConversationId>,
    ) -> Result<Vec<DurableTaskRecord>, ChordError> {
        let conversation_id = conversation
            .map(|c| parse_u64_id(c.as_str(), "conversation").map(ConversationId))
            .transpose()?;
        let query = TaskQuery {
            conversation_id,
            status: Some(TaskStatus::Sleeping),
            ..TaskQuery::default()
        };
        let mut cursor = None;
        let mut out = Vec::new();
        loop {
            let page = self
                .scan_tasks(&query, 256, cursor.as_ref())
                .map_err(storage_to_chord_err)?;
            for item in page.items {
                out.push(convert_sleeping_task(item)?);
            }
            match page.next {
                Some(next) => cursor = Some(next),
                None => break,
            }
        }
        Ok(out)
    }

    fn read_submission(&self, id: &RoamSubmissionId) -> Result<Option<DurableSubmissionRecord>, ChordError> {
        let sub_id = SubmissionId(parse_u64_id(id.as_str(), "submission")?);
        let found = self.submission(sub_id).map_err(storage_to_chord_err)?;
        found.map(convert_submission_record).transpose()
    }
}
