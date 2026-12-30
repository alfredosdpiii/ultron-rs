use crate::conformance::{base_content, create_root, doc_create, make_entry, make_pending_task, test_tempdir};
use base64::Engine as _;
use durable::{
    ConversationId, DocumentId, DocumentPoint, DocumentScope, EntryId, EntryRecord, Storage, StorageWrite,
    SubmissionId, SubmissionRecord, SubmissionStatus, SubmissionType, TaskId, TaskState,
};
use roam_core::id::{ConversationId as RoamConvId, SubmissionId as RoamSubId};
use roam_core::ports::storage::{CommitBatch, CommitResult, SubmissionType as RoamSubType};
use roam_data::durable_store::rows::validate_raw_json_plain_text;
use roam_data::sqlite::snapshot_path_read_only;
use roam_data::{CURRENT_SCHEMA_VERSION, DurableStoreError, SqliteDurableStore, SqliteOpenOptions};
use rusqlite::Connection;
use serde_json::json;

pub fn downgrade_refusal_never_resets_db() {
    let dir = test_tempdir();
    let db_path = dir.path().join("future.sqlite");
    {
        let mut store = SqliteDurableStore::open(&db_path, SqliteOpenOptions::full()).unwrap();
        let root = create_root(&mut store);
        let entry_id = EntryId(store.mint_id().unwrap());
        store
            .commit(vec![StorageWrite::Entry {
                value: make_entry(entry_id, root),
            }])
            .unwrap();
        store.close().unwrap();
    }
    {
        let conn = Connection::open(&db_path).unwrap();
        conn.execute("UPDATE durable_schema SET version = 4 WHERE singleton = 1", [])
            .unwrap();
    }

    let err = match SqliteDurableStore::open(&db_path, SqliteOpenOptions::normal()) {
        Ok(_) => panic!("expected downgrade refusal for schema v4"),
        Err(err) => err,
    };
    assert_eq!(
        err,
        DurableStoreError::UnsupportedSchemaVersion {
            found: 4,
            supported: CURRENT_SCHEMA_VERSION,
        }
    );

    let conn = Connection::open(&db_path).unwrap();
    let version: i64 = conn
        .query_row("SELECT version FROM durable_schema WHERE singleton = 1", [], |r| {
            r.get(0)
        })
        .unwrap();
    let entries: i64 = conn
        .query_row("SELECT count(*) FROM entries", [], |r| r.get(0))
        .unwrap();
    assert_eq!(version, 4);
    assert_eq!(entries, 1);
}

pub fn migrates_v2_json_indexed_strings_to_v3_and_rejects_lone_surrogate() {
    let dir = test_tempdir();
    let ok_path = dir.path().join("v2_ok.sqlite");
    {
        let conn = Connection::open(&ok_path).unwrap();
        conn.execute_batch(
            r#"
            CREATE TABLE durable_schema (singleton INTEGER PRIMARY KEY CHECK (singleton = 1), version INTEGER NOT NULL CHECK (version >= 0)) STRICT;
            INSERT INTO durable_schema VALUES (1, 2);
            CREATE TABLE durable_metadata (singleton INTEGER PRIMARY KEY CHECK (singleton = 1), next_id TEXT NOT NULL, next_seq INTEGER NOT NULL) STRICT;
            INSERT INTO durable_metadata VALUES (1, '5', 2);
            CREATE TABLE record_ids (id INTEGER PRIMARY KEY, record_type TEXT NOT NULL) STRICT;
            CREATE TABLE conversations (id INTEGER PRIMARY KEY, owner_conversation_id INTEGER, owner_task_id INTEGER, record TEXT NOT NULL) STRICT;
            CREATE TABLE entries (id INTEGER PRIMARY KEY, conversation_id INTEGER NOT NULL, head INTEGER, commit_seq INTEGER NOT NULL, record TEXT NOT NULL) STRICT;
            CREATE TABLE tasks (id INTEGER PRIMARY KEY, conversation_id INTEGER NOT NULL, kind TEXT NOT NULL, status TEXT NOT NULL, abort_requested INTEGER NOT NULL, background INTEGER NOT NULL, record TEXT NOT NULL) STRICT;
            CREATE TABLE submissions (id INTEGER PRIMARY KEY, conversation_id INTEGER NOT NULL, request_id TEXT, status TEXT NOT NULL, record TEXT NOT NULL) STRICT;
            CREATE TABLE documents (id INTEGER PRIMARY KEY, kind TEXT NOT NULL, family INTEGER NOT NULL, key_value TEXT NOT NULL, scope_kind TEXT NOT NULL, owner_id INTEGER NOT NULL, created_at INTEGER NOT NULL, retired_at INTEGER, record TEXT NOT NULL) STRICT;
            CREATE TABLE document_revisions (document_id INTEGER NOT NULL, seq INTEGER NOT NULL, kind TEXT NOT NULL, version INTEGER NOT NULL, content TEXT NOT NULL, PRIMARY KEY (document_id, seq)) STRICT;
            INSERT INTO record_ids VALUES (1, 'conversation'), (2, 'task');
            INSERT INTO conversations VALUES (1, NULL, NULL, '{"id":1}');
            INSERT INTO tasks VALUES (2, 1, '"legacy.task"', 'pending', 0, 0, '{"id":2,"conversationId":1,"kind":"legacy.task","version":1,"input":{},"background":false,"abortRequested":false,"state":{"status":"pending","checkpoint":{}}}');
            "#,
        )
        .unwrap();
    }
    let store = SqliteDurableStore::open(&ok_path, SqliteOpenOptions::normal()).unwrap();
    assert_eq!(store.schema_version_number().unwrap(), 3);
    let task = store.task(TaskId(2)).unwrap().unwrap();
    assert_eq!(task.kind, "legacy.task");
    let scanned = store
        .scan_tasks(
            &durable::TaskQuery {
                kind: Some("legacy.task".to_owned()),
                ..durable::TaskQuery::default()
            },
            10,
            None,
        )
        .unwrap();
    assert_eq!(scanned.items.len(), 1);

    let bad_path = dir.path().join("v2_bad.sqlite");
    {
        let conn = Connection::open(&bad_path).unwrap();
        conn.execute_batch(
            r#"
            CREATE TABLE durable_schema (singleton INTEGER PRIMARY KEY CHECK (singleton = 1), version INTEGER NOT NULL CHECK (version >= 0)) STRICT;
            INSERT INTO durable_schema VALUES (1, 2);
            CREATE TABLE durable_metadata (singleton INTEGER PRIMARY KEY CHECK (singleton = 1), next_id TEXT NOT NULL, next_seq INTEGER NOT NULL) STRICT;
            INSERT INTO durable_metadata VALUES (1, '3', 2);
            CREATE TABLE tasks (id INTEGER PRIMARY KEY, conversation_id INTEGER NOT NULL, kind TEXT NOT NULL, status TEXT NOT NULL, abort_requested INTEGER NOT NULL, background INTEGER NOT NULL, record TEXT NOT NULL) STRICT;
            CREATE TABLE submissions (id INTEGER PRIMARY KEY, conversation_id INTEGER NOT NULL, request_id TEXT, status TEXT NOT NULL, record TEXT NOT NULL) STRICT;
            CREATE TABLE documents (id INTEGER PRIMARY KEY, kind TEXT NOT NULL, family INTEGER NOT NULL, key_value TEXT NOT NULL, scope_kind TEXT NOT NULL, owner_id INTEGER NOT NULL, created_at INTEGER NOT NULL, retired_at INTEGER, record TEXT NOT NULL) STRICT;
            INSERT INTO tasks VALUES (2, 1, '"bad\ud800kind"', 'pending', 0, 0, '{}');
            "#,
        )
        .unwrap();
    }
    let err = SqliteDurableStore::open(&bad_path, SqliteOpenOptions::normal());
    assert!(err.is_err(), "v2->v3 migration must refuse lone surrogate");
}

pub fn plain_text_indexed_string_validation() {
    let dir = test_tempdir();
    let mut store = SqliteDurableStore::open(&dir.path().join("nul.sqlite"), SqliteOpenOptions::normal()).unwrap();
    let root = create_root(&mut store);

    let tid = TaskId(store.mint_id().unwrap());
    let mut bad_task = make_pending_task(tid, root, "p");
    bad_task.kind = "bad\0kind".to_owned();
    assert!(store.commit(vec![StorageWrite::Task { value: bad_task }]).is_err());

    let sub_id = SubmissionId(store.mint_id().unwrap());
    let bad_sub = SubmissionRecord {
        id: sub_id,
        conversation_id: root,
        request_id: Some("req\0bad".to_owned()),
        kind: SubmissionType::Input,
        status: SubmissionStatus::Queued,
        entry: None,
        answer: None,
        reason: None,
        detail: None,
    };
    assert!(store.commit(vec![StorageWrite::Submission { value: bad_sub }]).is_err());

    let doc_id = DocumentId(store.mint_id().unwrap());
    let bad_doc = doc_create(doc_id, "kind", DocumentScope::Session, Some("key\0bad"), None, None);
    assert!(
        store
            .commit(vec![StorageWrite::DocumentCreate {
                record: bad_doc,
                content: base_content(1, json!({ "a": 1 })),
            }])
            .is_err()
    );

    assert!(validate_raw_json_plain_text(r#"{"text":"ok\ud83d\ude00"}"#).is_ok());
    assert!(validate_raw_json_plain_text(r#"{"text":"bad\ud800"}"#).is_err());
    assert!(validate_raw_json_plain_text(r#"{"text":"bad\udc00"}"#).is_err());
    assert!(validate_raw_json_plain_text(r#"{"text":"bad\u0000"}"#).is_err());
}

pub fn consistent_backup_snapshot_and_binary_usage_roundtrip() {
    let dir = test_tempdir();
    let db_path = dir.path().join("live.sqlite");
    let snap1_path = dir.path().join("snap1.sqlite");
    let snap2_path = dir.path().join("snap2.sqlite");

    let mut store = SqliteDurableStore::open(&db_path, SqliteOpenOptions::full()).unwrap();
    let root = create_root(&mut store);

    let png_bytes: Vec<u8> = vec![0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0xff, 0x42];
    let encoded_img = base64::engine::general_purpose::STANDARD.encode(&png_bytes);
    let e1 = EntryId(store.mint_id().unwrap());
    let asset_entry = EntryRecord {
        id: e1,
        conversation_id: root,
        kind: "assistant.asset".to_owned(),
        model: Some(vec![json!({
            "role": "assistant",
            "content": [{ "type": "image", "mimeType": "image/png", "data": encoded_img }],
            "usage": { "inputTokens": 120, "outputTokens": 45, "cacheRead": 10, "costUsd": 0.0012 }
        })]),
        data: Some(json!({ "assetBytes": png_bytes.len() })),
        head: None,
        edits: None,
        by_task_id: None,
    };
    store
        .commit(vec![StorageWrite::Entry {
            value: asset_entry.clone(),
        }])
        .unwrap();

    store.snapshot_to(&snap1_path).unwrap();
    snapshot_path_read_only(&db_path, &snap2_path, 5_000).unwrap();

    let e2 = EntryId(store.mint_id().unwrap());
    store
        .commit(vec![StorageWrite::Entry {
            value: make_entry(e2, root),
        }])
        .unwrap();
    store.close().unwrap();

    for snap in [&snap1_path, &snap2_path] {
        let mut s = SqliteDurableStore::open(snap, SqliteOpenOptions::read_only()).unwrap();
        assert_eq!(s.integrity_check().unwrap(), vec!["ok".to_owned()]);
        let got = s.entry(e1).unwrap().unwrap().entry;
        assert_eq!(got, asset_entry);
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(got.model.unwrap()[0]["content"][0]["data"].as_str().unwrap())
            .unwrap();
        assert_eq!(decoded, png_bytes);
        assert!(s.entry(e2).unwrap().is_none());
        s.close().unwrap();
    }
}

pub fn durable_storage_port_matches_gate_b_vectors() {
    use roam_core::ports::storage::DurableStoragePort;
    let store = SqliteDurableStore::open_in_memory(SqliteOpenOptions::normal()).unwrap();
    assert_eq!(DurableStoragePort::schema_version(&store), 3);

    let mut receipts = Vec::new();
    let res = DurableStoragePort::commit(
        &store,
        &[
            CommitBatch {
                commands: vec![json!({ "type": "conversation", "value": { "id": 1 } })],
            },
            CommitBatch {
                commands: vec![json!({
                    "type": "task",
                    "value": {
                        "id": 2,
                        "conversationId": 1,
                        "kind": "acme.tally.gate",
                        "version": 1,
                        "background": false,
                        "abortRequested": false,
                        "input": { "tally": "t_001", "by": 150 },
                        "state": {
                            "status": "sleeping",
                            "checkpoint": { "phase": "gate" },
                            "until": 1798495000000_u64,
                            "signals": [{ "signal": "acme.tally.big-count", "key": "t_001:150" }]
                        },
                        "memos": {
                            "pi.signal.acme.tally.big-count/t_001:150": {
                                "version": 1,
                                "value": { "allow": true }
                            }
                        }
                    }
                })],
            },
            CommitBatch {
                commands: vec![json!({ "type": "conversation", "value": { "id": 1 } })],
            },
        ],
        &mut |r| receipts.push(r.seq.value()),
    )
    .unwrap();
    assert_eq!(receipts, vec![1, 2]);
    match res {
        CommitResult::Refused {
            stored,
            refused_message,
        } => {
            assert_eq!(stored, 2);
            assert!(refused_message.contains("ID 1 already belongs to conversation"));
        }
        other => panic!("expected Refused, got {other:?}"),
    }

    let sleeping = store
        .list_sleeping_tasks(Some(&RoamConvId::try_from("1").unwrap()))
        .unwrap();
    assert_eq!(sleeping.len(), 1);
    assert_eq!(sleeping[0].kind, "acme.tally.gate");

    let mut sub_receipts = Vec::new();
    let sub_res = DurableStoragePort::commit(
        &store,
        &[CommitBatch {
            commands: vec![json!({
                "type": "submission",
                "value": {
                    "id": 3,
                    "conversationId": 1,
                    "requestId": "continue-1",
                    "type": "continue",
                    "status": "placed"
                }
            })],
        }],
        &mut |r| sub_receipts.push(r.seq.value()),
    )
    .unwrap();
    assert_eq!(sub_res, CommitResult::Stored { stored: 1 });
    assert_eq!(sub_receipts, vec![3]);

    let sub = store
        .read_submission(&RoamSubId::try_from("3").unwrap())
        .unwrap()
        .unwrap();
    assert_eq!(sub.submission_type, RoamSubType::Continue);
    assert_eq!(sub.status, "placed");
    assert_eq!(sub.request_id, "continue-1");

    let mut dup_receipts = Vec::new();
    let dup_res = DurableStoragePort::commit(
        &store,
        &[CommitBatch {
            commands: vec![
                json!({
                    "type": "document.create",
                    "record": { "id": 5, "kind": "twice", "scope": { "kind": "session" } },
                    "content": { "kind": "base", "version": 1, "value": { "x": 1 } }
                }),
                json!({
                    "type": "document.change",
                    "id": 5,
                    "content": { "kind": "delta", "version": 1, "ops": [["s", ["x"], 2]] }
                }),
            ],
        }],
        &mut |r| dup_receipts.push(r.seq.value()),
    )
    .unwrap();
    assert!(dup_receipts.is_empty());
    match dup_res {
        CommitResult::Refused {
            stored,
            refused_message,
        } => {
            assert_eq!(stored, 0);
            assert!(refused_message.contains("Document 5 has more than one content command"));
        }
        other => panic!("expected Refused, got {other:?}"),
    }

    let _ = (
        ConversationId(1),
        TaskState::Pending { checkpoint: json!({}) },
        DocumentPoint::Current,
    );
}

pub fn table_prefix_isolation_and_invalid_prefix_rejection() {
    let dir = test_tempdir();
    let db_path = dir.path().join("prefixed.sqlite");
    assert!(SqliteDurableStore::open(&db_path, SqliteOpenOptions::normal().with_prefix("sqlite_bad")).is_err());
    assert!(SqliteDurableStore::open(&db_path, SqliteOpenOptions::normal().with_prefix("1bad")).is_err());

    let mut s1 = SqliteDurableStore::open(&db_path, SqliteOpenOptions::normal().with_prefix("a_")).unwrap();
    let mut s2 = SqliteDurableStore::open(&db_path, SqliteOpenOptions::normal().with_prefix("b_")).unwrap();
    let r1 = create_root(&mut s1);
    let r2 = create_root(&mut s2);
    let e1 = EntryId(s1.mint_id().unwrap());
    s1.commit(vec![StorageWrite::Entry {
        value: make_entry(e1, r1),
    }])
    .unwrap();
    assert!(s1.entry(e1).unwrap().is_some());
    assert!(s2.entry(e1).unwrap().is_none());
    let _ = (r2, s1.close(), s2.close());
}
