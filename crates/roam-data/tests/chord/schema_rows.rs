use super::{chord_tempdir, make_item_row, sample_v1};
use roam_core::ports::{CHORD_SQLITE_SCHEMA_VERSION, CHORD_SYSTEM_TABLES};
use roam_data::{
    CHORD_STORE_SCHEMA_VERSION, ChordSqliteStore, ChordStoreError, ColumnSpec, IndexSpec, RowRecord, RowValue,
    SqliteOpenOptions, StoreTableSchema, hash64,
};
use rusqlite::Connection;
use serde_json::json;

pub fn store_schema_v4_tables_indexes_and_downgrade_refusal() {
    let dir = chord_tempdir();
    let db_path = dir.path().join("chord.sqlite");
    {
        let mut store = ChordSqliteStore::open(&db_path, SqliteOpenOptions::normal()).expect("open v4");
        assert_eq!(CHORD_STORE_SCHEMA_VERSION, CHORD_SQLITE_SCHEMA_VERSION);
        let meta = store.meta().expect("meta");
        assert_eq!(meta.last_seq, 0);
        assert_eq!(meta.next_id, 2);
        assert!(!meta.outbox);
        assert_eq!(store.integrity_check().expect("integrity"), vec!["ok".to_owned()]);
        store.close().expect("close");
        assert!(matches!(store.meta(), Err(ChordStoreError::Closed)));
    }

    let raw = Connection::open(&db_path).expect("raw open");
    for tbl in CHORD_SYSTEM_TABLES {
        let count: i64 = raw
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
                [tbl],
                |r| r.get(0),
            )
            .expect("query system table");
        assert_eq!(count, 1, "missing system table {tbl}");
    }
    for idx in [
        "chord_documents_live",
        "chord_documents_address",
        "chord_documents_scope",
        "chord_revisions_bases",
        "chord_documents_host",
    ] {
        let count: i64 = raw
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' AND name = ?1",
                [idx],
                |r| r.get(0),
            )
            .expect("query system index");
        assert_eq!(count, 1, "missing system index {idx}");
    }

    raw.execute("UPDATE chord_store_schema SET version = 5 WHERE singleton = 1", [])
        .expect("bump to v5");
    drop(raw);

    let err = ChordSqliteStore::open(&db_path, SqliteOpenOptions::normal())
        .err()
        .expect("must refuse v5 downgrade");
    assert!(
        matches!(
            err,
            ChordStoreError::DowngradeRefused {
                stored_version: 5,
                code_version: 4,
                ..
            }
        ),
        "unexpected error: {err:?}"
    );
    let raw2 = Connection::open(&db_path).expect("reopen raw");
    let still_v5: i64 = raw2
        .query_row("SELECT version FROM chord_store_schema WHERE singleton = 1", [], |r| {
            r.get(0)
        })
        .expect("read version");
    assert_eq!(still_v5, 5, "downgrade refusal must not mutate version");
}

pub fn fingerprints_identifiers_and_host_index_rules() {
    assert_eq!(hash64(""), "cbf29ce4811c9dc5");

    let a = StoreTableSchema::define(
        "plug",
        "docs",
        1,
        vec![
            ColumnSpec::str("id"),
            ColumnSpec::str("host_id").with_host_kind("workspace"),
            ColumnSpec::int("rank"),
        ],
        vec!["id".to_owned()],
        vec![IndexSpec::new("by_rank", vec!["rank".to_owned()])],
    )
    .expect("schema a");
    let b = StoreTableSchema::define(
        "plug",
        "docs",
        1,
        vec![
            ColumnSpec::int("rank"),
            ColumnSpec::str("id"),
            ColumnSpec::str("host_id").with_host_kind("workspace"),
        ],
        vec!["id".to_owned()],
        vec![
            IndexSpec::new("host", vec!["host_id".to_owned()]),
            IndexSpec::new("by_rank", vec!["rank".to_owned()]),
        ],
    )
    .expect("schema b");
    assert_eq!(a.fingerprint, b.fingerprint);
    assert!(a.index("host").is_some(), "host column auto-adds host index");

    let c = StoreTableSchema::define(
        "plug",
        "docs",
        1,
        vec![ColumnSpec::str("id"), ColumnSpec::int("rank")],
        vec!["id".to_owned()],
        vec![IndexSpec::unique("by_rank", vec!["rank".to_owned()])],
    )
    .expect("schema c");
    assert_ne!(a.fingerprint, c.fingerprint);

    assert!(matches!(
        StoreTableSchema::define(
            "plug",
            "chord_bad",
            1,
            vec![ColumnSpec::str("id")],
            vec!["id".to_owned()],
            vec![]
        ),
        Err(ChordStoreError::InvalidSchema(_))
    ));
    assert!(matches!(
        StoreTableSchema::define(
            "plug",
            "t",
            1,
            vec![ColumnSpec::str("$v")],
            vec!["$v".to_owned()],
            vec![]
        ),
        Err(ChordStoreError::InvalidSchema(_))
    ));
    assert!(matches!(
        StoreTableSchema::define(
            "plug",
            "BadCase",
            1,
            vec![ColumnSpec::str("id")],
            vec!["id".to_owned()],
            vec![]
        ),
        Err(ChordStoreError::InvalidSchema(_))
    ));
}

pub fn typed_rows_crud_nul_rejection_indexes_and_backup() {
    let dir = chord_tempdir();
    let db_path = dir.path().join("rows.sqlite");
    let backup_path = dir.path().join("backup.sqlite");
    let store = ChordSqliteStore::open(&db_path, SqliteOpenOptions::normal()).expect("open");

    let schema = StoreTableSchema::define(
        "app",
        "records",
        1,
        vec![
            ColumnSpec::str("k"),
            ColumnSpec::str("idx_str"),
            ColumnSpec::str("free_text").optional(),
            ColumnSpec::int("n"),
            ColumnSpec::bool("flag"),
            ColumnSpec::json("payload", 1).optional(),
        ],
        vec!["k".to_owned()],
        vec![
            IndexSpec::unique("uniq_idx_str", vec!["idx_str".to_owned()]),
            IndexSpec::new("by_flag_n", vec!["flag".to_owned(), "n".to_owned()]),
        ],
    )
    .expect("schema");
    store.prepare_tables(std::slice::from_ref(&schema)).expect("prepare");

    let mut bad_pk = RowRecord::new();
    bad_pk.insert("k".to_owned(), RowValue::str("a\0b"));
    bad_pk.insert("idx_str".to_owned(), RowValue::str("ok"));
    bad_pk.insert("n".to_owned(), RowValue::int(1));
    bad_pk.insert("flag".to_owned(), RowValue::bool(true));
    assert!(matches!(
        store.insert_row(&schema, &bad_pk),
        Err(ChordStoreError::InvalidRow(_))
    ));

    let mut bad_idx = bad_pk.clone();
    bad_idx.insert("k".to_owned(), RowValue::str("k1"));
    bad_idx.insert("idx_str".to_owned(), RowValue::str("x\0y"));
    assert!(matches!(
        store.insert_row(&schema, &bad_idx),
        Err(ChordStoreError::InvalidRow(_))
    ));

    let mut good = RowRecord::new();
    good.insert("k".to_owned(), RowValue::str("k1"));
    good.insert("idx_str".to_owned(), RowValue::str("u1"));
    good.insert("free_text".to_owned(), RowValue::str("has\0nul"));
    good.insert("n".to_owned(), RowValue::int(10));
    good.insert("flag".to_owned(), RowValue::bool(true));
    good.insert("payload".to_owned(), RowValue::json(json!({ "nested": [1, 2] })));
    store.insert_row(&schema, &good).expect("insert k1");

    let mut dup_pk = good.clone();
    dup_pk.insert("idx_str".to_owned(), RowValue::str("u_other"));
    assert!(matches!(
        store.insert_row(&schema, &dup_pk),
        Err(ChordStoreError::PrimaryKeyViolation(_))
    ));

    let mut dup_u = good.clone();
    dup_u.insert("k".to_owned(), RowValue::str("k2"));
    assert!(matches!(
        store.insert_row(&schema, &dup_u),
        Err(ChordStoreError::UniqueViolation(_))
    ));
    assert!(matches!(
        store.upsert_row(&schema, &dup_u),
        Err(ChordStoreError::UniqueViolation(_))
    ));

    for (k, u, n, flag) in [("k2", "u2", 5, true), ("k3", "u3", 20, false)] {
        let mut r = RowRecord::new();
        r.insert("k".to_owned(), RowValue::str(k));
        r.insert("idx_str".to_owned(), RowValue::str(u));
        r.insert("n".to_owned(), RowValue::int(n));
        r.insert("flag".to_owned(), RowValue::bool(flag));
        store.insert_row(&schema, &r).expect("insert");
    }

    let true_rows = store
        .query_by_index(&schema, "by_flag_n", &[RowValue::bool(true)], None)
        .expect("query index");
    let keys: Vec<_> = true_rows.iter().filter_map(|r| r.get("k")).cloned().collect();
    assert_eq!(keys, vec![RowValue::str("k2"), RowValue::str("k1")]);

    let page1 = store.scan_rows_key_ordered(&schema, None, Some(2)).expect("page1");
    assert_eq!(page1.len(), 2);
    let page2 = store
        .scan_rows_key_ordered(&schema, Some(&[RowValue::str("k2")]), Some(2))
        .expect("page2");
    assert_eq!(page2.len(), 1);
    assert_eq!(page2[0].get("k"), Some(&RowValue::str("k3")));

    let mut patch = RowRecord::new();
    patch.insert("n".to_owned(), RowValue::int(99));
    assert!(
        store
            .update_row(&schema, &[RowValue::str("k1")], &patch)
            .expect("update")
    );
    let loaded = store
        .get_row_by_key(&schema, &[RowValue::str("k1")])
        .expect("get")
        .expect("present");
    assert_eq!(loaded.get("n"), Some(&RowValue::int(99)));
    assert_eq!(loaded.get("free_text"), Some(&RowValue::str("has\0nul")));

    store.backup_to(&backup_path).expect("backup");
    let backup_store = ChordSqliteStore::open(&backup_path, SqliteOpenOptions::read_only()).expect("open backup");
    let snap_row = backup_store
        .get_row_by_key(&schema, &[RowValue::str("k1")])
        .expect("read backup")
        .expect("present in backup");
    assert_eq!(snap_row.get("n"), Some(&RowValue::int(99)));

    assert!(store.delete_row(&schema, &[RowValue::str("k3")]).expect("delete"));
    assert!(
        store
            .get_row_by_key(&schema, &[RowValue::str("k3")])
            .expect("get deleted")
            .is_none()
    );

    let v1 = sample_v1();
    store.prepare_tables(std::slice::from_ref(&v1)).expect("prep v1");
    let mut partial = RowRecord::new();
    partial.insert("id".to_owned(), RowValue::int(1));
    partial.insert("label".to_owned(), RowValue::str("lbl"));
    partial.insert("score".to_owned(), RowValue::int(7));
    store.insert_row(&v1, &partial).expect("insert with default");
    let fetched = store
        .get_row_by_key(&v1, &[RowValue::int(1)])
        .expect("fetch")
        .expect("exists");
    assert_eq!(fetched.get("active"), Some(&RowValue::bool(true)));
    let _ = make_item_row(2, "b", 1, false);
}
