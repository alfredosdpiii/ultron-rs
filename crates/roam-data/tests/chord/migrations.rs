use super::{AbortAtChunkHook, chord_tempdir, make_item_row, sample_v1, sample_v2, sample_v3};
use roam_data::{
    ChordSqliteStore, ChordStoreError, ColumnDefault, ColumnSpec, DataStep, IndexSpec, RowRecord, RowValue,
    SqliteOpenOptions, StoreTableSchema, TableEdit, TableEvolution, TableMigration, TableState, WhereCondition,
};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

pub fn interrupted_migration_resume_matches_uninterrupted_row_for_row() {
    let dir = chord_tempdir();
    let clean_path = dir.path().join("clean.sqlite");
    let crash_path = dir.path().join("crash.sqlite");

    let v1 = sample_v1();
    let v3_clean = sample_v3();

    let seed_rows: Vec<RowRecord> = (0..320)
        .map(|i| make_item_row(i, &format!("item-{i:04}"), (i * 7) % 100, i % 3 != 0))
        .collect();

    let clean_rows = {
        let mut s = ChordSqliteStore::open(&clean_path, SqliteOpenOptions::normal()).expect("open clean");
        s.set_migration_chunk_size(37);
        s.prepare_tables(std::slice::from_ref(&v1)).expect("prep v1");
        s.insert_rows_batch(&v1, &seed_rows).expect("seed clean");
        s.prepare_tables(std::slice::from_ref(&v3_clean))
            .expect("migrate clean");
        let rec = s.recorded_table(&v3_clean.sql_name).expect("rec").expect("present");
        assert_eq!(rec.version, 3);
        assert_eq!(rec.state, TableState::Ready);
        assert_eq!(rec.fingerprint, v3_clean.fingerprint);
        let rows = s.scan_rows_key_ordered(&v3_clean, None, None).expect("scan clean");
        s.close().expect("close clean");
        rows
    };

    let patch_calls_v2 = Arc::new(AtomicUsize::new(0));
    let patch_calls_v3 = Arc::new(AtomicUsize::new(0));
    let build_counted_v3 = || -> StoreTableSchema {
        let v1_local = sample_v1();
        let tier = ColumnSpec::str("tier").with_default(ColumnDefault::Str(String::new()));
        let inter_v2 = StoreTableSchema::define(
            "app",
            "items",
            2,
            vec![
                ColumnSpec::int("id"),
                ColumnSpec::str("label"),
                ColumnSpec::int("score"),
                ColumnSpec::bool("active").with_default(ColumnDefault::Bool(true)),
                tier.clone(),
            ],
            vec!["id".to_owned()],
            vec![
                IndexSpec::unique("uniq_label", vec!["label".to_owned()]),
                IndexSpec::new("by_active_score", vec!["active".to_owned(), "score".to_owned()]),
            ],
        )
        .expect("inter v2");
        let c2 = Arc::clone(&patch_calls_v2);
        let v2 = StoreTableSchema::with_evolution(
            "app",
            "items",
            2,
            inter_v2.columns.clone(),
            vec!["id".to_owned()],
            vec![
                IndexSpec::unique("uniq_label", vec!["label".to_owned()]),
                IndexSpec::new("by_active_score", vec!["active".to_owned(), "score".to_owned()]),
                IndexSpec::new("by_tier", vec!["tier".to_owned()]),
            ],
            TableEvolution {
                previous: v1_local,
                migration: TableMigration {
                    before: vec![TableEdit::AddColumn {
                        spec: tier,
                        default: Some(ColumnDefault::Str(String::new())),
                    }],
                    step: Some(DataStep::Rows {
                        intermediate_schema: inter_v2,
                        patch: Arc::new(move |row| {
                            c2.fetch_add(1, Ordering::Relaxed);
                            let score = match row.get("score") {
                                Some(RowValue::Int(n)) => *n,
                                _ => 0,
                            };
                            let mut out = RowRecord::new();
                            out.insert(
                                "tier".to_owned(),
                                RowValue::str(if score >= 50 { "gold" } else { "silver" }),
                            );
                            Ok(out)
                        }),
                    }),
                    after: vec![TableEdit::CreateIndex(IndexSpec::new(
                        "by_tier",
                        vec!["tier".to_owned()],
                    ))],
                },
            },
        )
        .expect("counted v2");

        let tag = ColumnSpec::str("tag").with_default(ColumnDefault::Str(String::new()));
        let mut inter_cols = v2.columns.clone();
        inter_cols.push(tag.clone());
        let inter_v3 = StoreTableSchema::define(
            "app",
            "items",
            3,
            inter_cols.clone(),
            vec!["id".to_owned()],
            v2.indexes.clone(),
        )
        .expect("inter v3");
        let c3 = Arc::clone(&patch_calls_v3);
        StoreTableSchema::with_evolution(
            "app",
            "items",
            3,
            inter_cols,
            vec!["id".to_owned()],
            vec![
                IndexSpec::unique("uniq_label", vec!["label".to_owned()]),
                IndexSpec::new("by_active_score", vec!["active".to_owned(), "score".to_owned()]),
                IndexSpec::new("by_tier", vec!["tier".to_owned()]),
                IndexSpec::new("by_tag", vec!["tag".to_owned()]),
            ],
            TableEvolution {
                previous: v2,
                migration: TableMigration {
                    before: vec![TableEdit::AddColumn {
                        spec: tag,
                        default: Some(ColumnDefault::Str(String::new())),
                    }],
                    step: Some(DataStep::Rows {
                        intermediate_schema: inter_v3,
                        patch: Arc::new(move |row| {
                            c3.fetch_add(1, Ordering::Relaxed);
                            let t = match row.get("tier") {
                                Some(RowValue::Str(s)) => s.as_str(),
                                _ => "",
                            };
                            let l = match row.get("label") {
                                Some(RowValue::Str(s)) => s.as_str(),
                                _ => "",
                            };
                            let mut out = RowRecord::new();
                            out.insert("tag".to_owned(), RowValue::str(format!("{t}:{l}")));
                            Ok(out)
                        }),
                    }),
                    after: vec![TableEdit::CreateIndex(IndexSpec::new("by_tag", vec!["tag".to_owned()]))],
                },
            },
        )
        .expect("counted v3")
    };

    {
        let mut s = ChordSqliteStore::open(&crash_path, SqliteOpenOptions::full()).expect("open crash");
        s.set_migration_chunk_size(37);
        s.prepare_tables(std::slice::from_ref(&v1)).expect("prep v1");
        s.insert_rows_batch(&v1, &seed_rows).expect("seed crash");
        let target = build_counted_v3();
        let err = s
            .prepare_tables_with_hook(
                std::slice::from_ref(&target),
                &AbortAtChunkHook {
                    target_version: Some(2),
                    abort_chunk: 2,
                },
            )
            .expect_err("must abort in v2");
        assert!(matches!(err, ChordStoreError::MigrationAborted(_)));
        let mid = s.recorded_table(&target.sql_name).expect("rec").expect("present");
        assert_eq!(mid.version, 2);
        assert_eq!(mid.state, TableState::Migrating);
        s.close().expect("close after v2 abort");
    }

    {
        let mut s = ChordSqliteStore::open(&crash_path, SqliteOpenOptions::full()).expect("reopen 1");
        s.set_migration_chunk_size(37);
        let target = build_counted_v3();
        let err = s
            .prepare_tables_with_hook(
                std::slice::from_ref(&target),
                &AbortAtChunkHook {
                    target_version: Some(3),
                    abort_chunk: 1,
                },
            )
            .expect_err("must abort in v3");
        assert!(matches!(err, ChordStoreError::MigrationAborted(_)));
        let mid = s.recorded_table(&target.sql_name).expect("rec").expect("present");
        assert_eq!(mid.version, 3);
        assert_eq!(mid.state, TableState::Migrating);
        s.close().expect("close after v3 abort");
    }

    let resumed_rows = {
        let mut s = ChordSqliteStore::open(&crash_path, SqliteOpenOptions::full()).expect("reopen 2");
        s.set_migration_chunk_size(37);
        let target = build_counted_v3();
        s.prepare_tables(std::slice::from_ref(&target)).expect("resume to v3");
        let done = s.recorded_table(&target.sql_name).expect("rec").expect("present");
        assert_eq!(done.version, 3);
        assert_eq!(done.state, TableState::Ready);
        assert_eq!(done.fingerprint, v3_clean.fingerprint);
        let rows = s.scan_rows_key_ordered(&target, None, None).expect("scan resumed");
        let gold_rows = s
            .query_by_index(&target, "by_tier", &[RowValue::str("gold")], None)
            .expect("query by_tier");
        assert!(!gold_rows.is_empty());
        s.close().expect("close final");
        rows
    };

    assert_eq!(
        resumed_rows, clean_rows,
        "resumed rows must match uninterrupted migration exactly"
    );
    assert_eq!(
        patch_calls_v2.load(Ordering::Relaxed),
        seed_rows.len(),
        "every row must be patched exactly once across v2 interrupt+resume"
    );
    assert_eq!(
        patch_calls_v3.load(Ordering::Relaxed),
        seed_rows.len(),
        "every row must be patched exactly once across v3 interrupt+resume"
    );
}

pub fn fingerprint_drift_downgrade_and_preflight_refusals() {
    let dir = chord_tempdir();
    let db_path = dir.path().join("refusal.sqlite");
    let store = ChordSqliteStore::open(&db_path, SqliteOpenOptions::normal()).expect("open");
    let v1 = sample_v1();
    let v2 = sample_v2(v1.clone());
    store
        .prepare_tables(std::slice::from_ref(&v2))
        .expect("create directly at v2");
    store
        .insert_row(&v2, &{
            let mut r = make_item_row(1, "keep", 80, true);
            r.insert("tier".to_owned(), RowValue::str("gold"));
            r
        })
        .expect("insert v2 row");

    let err = store
        .prepare_tables(std::slice::from_ref(&v1))
        .expect_err("refuse downgrade");
    assert!(matches!(
        err,
        ChordStoreError::DowngradeRefused {
            stored_version: 2,
            code_version: 1,
            ..
        }
    ));

    let drifted_v2 = StoreTableSchema::define(
        "app",
        "items",
        2,
        vec![
            ColumnSpec::int("id"),
            ColumnSpec::str("label"),
            ColumnSpec::int("score"),
            ColumnSpec::bool("active").with_default(ColumnDefault::Bool(false)),
            ColumnSpec::str("tier").with_default(ColumnDefault::Str(String::new())),
        ],
        vec!["id".to_owned()],
        vec![IndexSpec::unique("uniq_label", vec!["label".to_owned()])],
    )
    .expect("drifted v2");
    let sibling = StoreTableSchema::define(
        "app",
        "sibling",
        1,
        vec![ColumnSpec::int("id")],
        vec!["id".to_owned()],
        vec![],
    )
    .expect("sibling");

    let drift_err = store
        .prepare_tables(&[sibling.clone(), drifted_v2])
        .expect_err("refuse fingerprint drift");
    assert!(matches!(
        drift_err,
        ChordStoreError::FingerprintMismatch { version: 2, .. }
    ));
    assert!(
        store
            .recorded_table(&sibling.sql_name)
            .expect("check sibling")
            .is_none(),
        "preflight validation must abort before creating sibling table"
    );

    let fresh_v3_only = StoreTableSchema::define(
        "app",
        "items",
        3,
        vec![ColumnSpec::int("id")],
        vec!["id".to_owned()],
        vec![],
    )
    .expect("v3 base only");
    let old_err = store
        .prepare_tables(std::slice::from_ref(&fresh_v3_only))
        .expect_err("refuse older than base");
    assert!(matches!(
        old_err,
        ChordStoreError::VersionOlderThanHistory {
            stored_version: 2,
            base_version: 3,
            ..
        }
    ));

    assert!(store.get_row_by_key(&v2, &[RowValue::int(1)]).expect("get").is_some());
}

pub fn update_step_ddl_edits_and_full_disk_rollback() {
    let dir = chord_tempdir();
    let db_path = dir.path().join("ddl_and_full.sqlite");
    let store = ChordSqliteStore::open(&db_path, SqliteOpenOptions::normal()).expect("open");

    let v1 = StoreTableSchema::define(
        "ops",
        "jobs",
        1,
        vec![
            ColumnSpec::int("id"),
            ColumnSpec::str("old_name"),
            ColumnSpec::str("status"),
            ColumnSpec::str("legacy").optional(),
            ColumnSpec::json("meta", 1).optional(),
        ],
        vec!["id".to_owned()],
        vec![IndexSpec::new("by_status", vec!["status".to_owned()])],
    )
    .expect("v1");
    store.prepare_tables(std::slice::from_ref(&v1)).expect("prep v1");
    for i in 0..10 {
        let mut r = RowRecord::new();
        r.insert("id".to_owned(), RowValue::int(i));
        r.insert("old_name".to_owned(), RowValue::str(format!("job-{i}")));
        r.insert(
            "status".to_owned(),
            RowValue::str(if i % 2 == 0 { "queued" } else { "done" }),
        );
        r.insert("legacy".to_owned(), RowValue::str("drop-me"));
        r.insert("meta".to_owned(), RowValue::json(serde_json::json!({ "v": 1 })));
        store.insert_row(&v1, &r).expect("insert");
    }

    let inter = StoreTableSchema::define(
        "ops",
        "jobs",
        2,
        vec![
            ColumnSpec::int("id"),
            ColumnSpec::str("name"),
            ColumnSpec::str("status"),
            ColumnSpec::json("meta", 2).optional(),
        ],
        vec!["id".to_owned()],
        vec![IndexSpec::new("by_status", vec!["status".to_owned()])],
    )
    .expect("inter");
    let mut set_vals = RowRecord::new();
    set_vals.insert("status".to_owned(), RowValue::str("running"));
    let v2 = StoreTableSchema::with_evolution(
        "ops",
        "jobs",
        2,
        inter.columns.clone(),
        vec!["id".to_owned()],
        vec![IndexSpec::new("by_name", vec!["name".to_owned()])],
        TableEvolution {
            previous: v1,
            migration: TableMigration {
                before: vec![
                    TableEdit::RenameColumn {
                        from: "old_name".to_owned(),
                        to: "name".to_owned(),
                    },
                    TableEdit::DropColumn {
                        name: "legacy".to_owned(),
                    },
                    TableEdit::ChangeJson {
                        name: "meta".to_owned(),
                        new_version: 2,
                    },
                ],
                step: Some(DataStep::Update {
                    intermediate_schema: inter,
                    filter: Some(WhereCondition::Eq {
                        column: "status".to_owned(),
                        value: RowValue::str("queued"),
                    }),
                    set_values: set_vals,
                }),
                after: vec![
                    TableEdit::DropIndex {
                        name: "by_status".to_owned(),
                    },
                    TableEdit::CreateIndex(IndexSpec::new("by_name", vec!["name".to_owned()])),
                ],
            },
        },
    )
    .expect("v2");
    store.prepare_tables(std::slice::from_ref(&v2)).expect("migrate v1->v2");

    let r0 = store
        .get_row_by_key(&v2, &[RowValue::int(0)])
        .expect("r0")
        .expect("present");
    assert_eq!(r0.get("name"), Some(&RowValue::str("job-0")));
    assert_eq!(r0.get("status"), Some(&RowValue::str("running")));
    let r1 = store
        .get_row_by_key(&v2, &[RowValue::int(1)])
        .expect("r1")
        .expect("present");
    assert_eq!(r1.get("status"), Some(&RowValue::str("done")));
    let by_name = store
        .query_by_index(&v2, "by_name", &[RowValue::str("job-4")], None)
        .expect("query by_name");
    assert_eq!(by_name.len(), 1);

    let current_limit = store.set_max_page_count(16).expect("set max_page_count");
    assert!(current_limit <= 32);
    let big = "Z".repeat(32_768);
    let mut hit_full = false;
    for extra in 100..200 {
        let mut r = RowRecord::new();
        r.insert("id".to_owned(), RowValue::int(extra));
        r.insert("name".to_owned(), RowValue::str(format!("big-{extra}")));
        r.insert("status".to_owned(), RowValue::str(big.clone()));
        match store.insert_row(&v2, &r) {
            Ok(()) => {}
            Err(ChordStoreError::FullDisk(_)) => {
                hit_full = true;
                break;
            }
            Err(other) => panic!("unexpected error under max_page_count: {other:?}"),
        }
    }
    assert!(hit_full, "expected SQLITE_FULL / FullDisk under max_page_count");

    store.set_max_page_count(100_000).expect("restore max_page_count");
    assert_eq!(store.integrity_check().expect("integrity"), vec!["ok".to_owned()]);
    for i in 0..10 {
        assert!(
            store.get_row_by_key(&v2, &[RowValue::int(i)]).expect("read").is_some(),
            "row {i} lost after SQLITE_FULL"
        );
    }
}
