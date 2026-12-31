#![forbid(unsafe_code)]

//! SQLite WAL persistence, Durable storage backend, and Chord SQLite store for Ultron Roam.

pub mod attachments;
pub mod chord_store;
pub mod document;
pub mod durable_store;
pub mod events;
pub mod files;
pub mod import_fixtures;
pub mod index;
pub mod link;
pub mod migration;
pub mod presence;
pub mod reactor;
pub mod rows;
pub mod schema;
pub mod snapshot_reader;
pub mod sqlite;
pub mod sync;
pub mod things;
pub mod view;

pub use chord_store::ChordSqliteStore;
pub use document::{
    DocumentAddress, DocumentHistory, DocumentRecord, DocumentRevision, DocumentSpec, LoadedDocument, RevisionKind,
};
pub use durable_store::{CURRENT_SCHEMA_VERSION, DurableStoreError, SqliteDurableStore};
pub use migration::{
    DataStep, MigrationHook, MigrationStart, NoopMigrationHook, RowPatchFn, TableEdit, TableEvolution, TableMigration,
    TablePlan, WhereCondition, history_of, plan_table,
};
pub use rows::{RowRecord, RowValue};
pub use schema::{
    CHORD_STORE_SCHEMA_TABLE, CHORD_STORE_SCHEMA_VERSION, ChordMetaRow, ChordStoreError, ColumnDefault, ColumnSpec,
    ColumnType, IndexSpec, RecordedColumn, RecordedIndex, RecordedTable, StoreTableSchema, TABLE_FORM_VERSION,
    TableState, apply_chord_store_schema, hash64, schema_fingerprint, table_fingerprint,
};
pub use sqlite::{SqliteDurability, SqliteError, SqliteOpenOptions};
