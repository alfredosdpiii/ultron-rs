pub mod cases_batches;
pub mod cases_core;
pub mod cases_documents;
pub mod cases_tasks_subs;
pub mod fuzzer;
pub mod sqlite_extras;

use durable::{
    ConversationId, ConversationRecord, DocumentContent, DocumentCreate, DocumentFork, DocumentHistory, DocumentId,
    DocumentScope, EntryId, EntryRecord, JsonObject, MemoryStorage, ROOT_CONVERSATION_ID, Storage, StorageWrite,
    TaskId, TaskRecord, TaskState,
};
use roam_data::{SqliteDurableStore, SqliteOpenOptions};
use serde_json::{Value, json};
use tempfile::TempDir;

pub fn json_obj(val: Value) -> JsonObject {
    match val {
        Value::Object(map) => map,
        other => panic!("expected JSON object, got {other}"),
    }
}

pub fn create_root(storage: &mut impl Storage) -> ConversationId {
    storage
        .commit(vec![StorageWrite::Conversation {
            value: ConversationRecord {
                id: ROOT_CONVERSATION_ID,
                parent: None,
                owner: None,
            },
        }])
        .expect("create root");
    ROOT_CONVERSATION_ID
}

pub fn make_entry(id: EntryId, conversation_id: ConversationId) -> EntryRecord {
    EntryRecord {
        id,
        conversation_id,
        kind: "test.entry".to_owned(),
        model: None,
        data: Some(json!({ "id": id.0 })),
        head: None,
        edits: None,
        by_task_id: None,
    }
}

pub fn make_pending_task(id: TaskId, conversation_id: ConversationId, phase: &str) -> TaskRecord {
    TaskRecord {
        id,
        conversation_id,
        kind: "test.task".to_owned(),
        version: 1,
        input: json!({ "seed": id.0 }),
        owner: None,
        background: false,
        abort_requested: false,
        abort_reason: None,
        abandon_on_restart: false,
        started_at: None,
        ended_at: None,
        state: TaskState::Pending {
            checkpoint: json!({ "phase": phase }),
        },
        memos: None,
    }
}

pub fn doc_create(
    id: DocumentId,
    kind: &str,
    scope: DocumentScope,
    key: Option<&str>,
    history: Option<DocumentHistory>,
    fork: Option<DocumentFork>,
) -> DocumentCreate {
    DocumentCreate {
        id,
        kind: kind.to_owned(),
        key: key.map(str::to_owned),
        scope,
        history,
        fork,
    }
}

pub fn base_content(version: u64, value: Value) -> DocumentContent {
    DocumentContent::Base {
        version,
        value: json_obj(value),
    }
}

pub fn delta_content(version: u64, raw_ops: Value) -> DocumentContent {
    let ops = raw_ops
        .as_array()
        .expect("ops array")
        .iter()
        .map(|op| chord_delta::Op::from_json(op).expect("valid op"))
        .collect();
    DocumentContent::Delta { version, ops }
}

pub fn test_tempdir() -> TempDir {
    TempDir::new_in(env!("CARGO_TARGET_TMPDIR")).expect("tempdir")
}

pub fn run_on_both<F>(mut case: F)
where
    F: FnMut(&mut dyn Storage),
{
    let mut mem = MemoryStorage::new();
    case(&mut mem);

    let dir = test_tempdir();
    let db_path = dir.path().join("durable.sqlite");
    let mut sqlite = SqliteDurableStore::open(&db_path, SqliteOpenOptions::normal()).expect("open sqlite");
    case(&mut sqlite);
    let _ = sqlite.close();
}

mod search_index;
