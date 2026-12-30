pub mod files_attachments;
pub mod fuzzer;
pub mod live_ws;
pub mod presence_events;

use roam_data::{ChordMetaRow, ChordSqliteStore, ColumnSpec, RowRecord, RowValue, SqliteOpenOptions, StoreTableSchema};
use std::path::Path;
use tempfile::TempDir;

pub fn test_temp_dir() -> TempDir {
    TempDir::new_in(env!("CARGO_TARGET_TMPDIR")).expect("tempdir in CARGO_TARGET_TMPDIR")
}

pub struct SqliteSentinel {
    store: ChordSqliteStore,
    schema: StoreTableSchema,
    baseline_rows: Vec<RowRecord>,
    baseline_meta: ChordMetaRow,
}

impl SqliteSentinel {
    pub fn open(path: &Path, table_name: &str) -> Self {
        let store = ChordSqliteStore::open(path, SqliteOpenOptions::default()).expect("open sqlite store");
        let schema = StoreTableSchema::define(
            "ephemeral_test",
            table_name,
            1,
            vec![ColumnSpec::str("id"), ColumnSpec::str("val")],
            vec!["id".to_owned()],
            vec![],
        )
        .expect("define sentinel schema");
        store
            .prepare_tables(std::slice::from_ref(&schema))
            .expect("prepare sentinel table");
        let mut row = RowRecord::new();
        row.insert("id".to_owned(), RowValue::str("seed"));
        row.insert("val".to_owned(), RowValue::str("initial"));
        store.upsert_row(&schema, &row).expect("seed sentinel row");
        let baseline_rows = store
            .scan_rows_key_ordered(&schema, None, None)
            .expect("scan baseline rows");
        let baseline_meta = store.meta().expect("baseline meta");
        Self {
            store,
            schema,
            baseline_rows,
            baseline_meta,
        }
    }

    pub fn assert_untouched(&self) {
        let rows_after = self
            .store
            .scan_rows_key_ordered(&self.schema, None, None)
            .expect("scan rows after");
        let meta_after = self.store.meta().expect("meta after");
        assert_eq!(
            rows_after, self.baseline_rows,
            "ephemeral traffic must never write SQLite rows"
        );
        assert_eq!(
            meta_after, self.baseline_meta,
            "ephemeral traffic must never mutate SQLite metadata"
        );
    }
}
