//! High-level `ChordSqliteStore` facade combining schema v4, declared tables, eager migrations,
//! versioned documents, WAL checkpointing, and consistent backups.

use crate::document::{
    DocumentAddress, DocumentRecord, DocumentSpec, LoadedDocument, change_document, create_document, find_document,
    find_document_at_seq, list_document_incarnations, list_documents_by_host, list_documents_by_scope, load_document,
    load_document_at_seq, retire_document,
};
use crate::migration::{MigrationHook, NoopMigrationHook, load_recorded_table, load_recorded_tables, prepare_tables};
use crate::rows::{
    RowRecord, RowValue, delete_row, get_row_by_key, insert_row, insert_rows_batch, query_by_index,
    scan_rows_key_ordered, update_row, upsert_row,
};
use crate::schema::store_schema::read_meta_row;
use crate::schema::{ChordMetaRow, ChordStoreError, RecordedTable, StoreTableSchema, apply_chord_store_schema};
use crate::sqlite::{
    SqliteOpenOptions, checkpoint_truncate, integrity_check, open_connection, open_memory_connection,
    snapshot_connection,
};
use chord_delta::Op;
use roam_core::ports::ChordStoreConfig;
use rusqlite::Connection;
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::Path;

pub struct ChordSqliteStore {
    conn: Connection,
    config: ChordStoreConfig,
    is_memory: bool,
    closed: bool,
}

impl ChordSqliteStore {
    pub fn open(path: &Path, options: SqliteOpenOptions) -> Result<Self, ChordStoreError> {
        Self::open_with_config(path, options, ChordStoreConfig::default())
    }

    pub fn open_with_config(
        path: &Path,
        options: SqliteOpenOptions,
        config: ChordStoreConfig,
    ) -> Result<Self, ChordStoreError> {
        let conn = open_connection(path, &options)?;
        apply_chord_store_schema(&conn)?;
        Ok(Self {
            conn,
            config,
            is_memory: false,
            closed: false,
        })
    }

    pub fn open_in_memory() -> Result<Self, ChordStoreError> {
        let conn = open_memory_connection(&SqliteOpenOptions::normal())?;
        apply_chord_store_schema(&conn)?;
        Ok(Self {
            conn,
            config: ChordStoreConfig::default(),
            is_memory: true,
            closed: false,
        })
    }

    fn active_conn(&self) -> Result<&Connection, ChordStoreError> {
        if self.closed {
            return Err(ChordStoreError::Closed);
        }
        Ok(&self.conn)
    }

    pub fn config(&self) -> &ChordStoreConfig {
        &self.config
    }

    pub fn set_migration_chunk_size(&mut self, chunk_size: usize) {
        self.config.migration_chunk_size = chunk_size;
    }

    pub fn set_max_page_count(&self, max_pages: u32) -> Result<u32, ChordStoreError> {
        let conn = self.active_conn()?;
        let effective: i64 = conn
            .query_row(&format!("PRAGMA max_page_count = {max_pages}"), [], |r| r.get(0))
            .map_err(ChordStoreError::from_rusqlite)?;
        u32::try_from(effective).map_err(|_| ChordStoreError::InvalidSchema(format!("invalid page count {effective}")))
    }

    pub fn meta(&self) -> Result<ChordMetaRow, ChordStoreError> {
        read_meta_row(self.active_conn()?)
    }

    pub fn integrity_check(&self) -> Result<Vec<String>, ChordStoreError> {
        Ok(integrity_check(self.active_conn()?)?)
    }

    pub fn backup_to(&self, dest: &Path) -> Result<(), ChordStoreError> {
        Ok(snapshot_connection(self.active_conn()?, dest)?)
    }

    pub fn close(&mut self) -> Result<(), ChordStoreError> {
        if self.closed {
            return Ok(());
        }
        if !self.is_memory && self.config.checkpoint_truncate_on_close {
            checkpoint_truncate(&self.conn)?;
        }
        self.closed = true;
        Ok(())
    }

    pub fn recorded_tables(&self) -> Result<BTreeMap<String, RecordedTable>, ChordStoreError> {
        load_recorded_tables(self.active_conn()?)
    }

    pub fn recorded_table(&self, sql_name: &str) -> Result<Option<RecordedTable>, ChordStoreError> {
        load_recorded_table(self.active_conn()?, sql_name)
    }

    pub fn prepare_tables(&self, schemas: &[StoreTableSchema]) -> Result<(), ChordStoreError> {
        prepare_tables(
            self.active_conn()?,
            schemas,
            self.config.migration_chunk_size,
            &NoopMigrationHook,
        )
    }

    pub fn prepare_tables_with_hook(
        &self,
        schemas: &[StoreTableSchema],
        hook: &dyn MigrationHook,
    ) -> Result<(), ChordStoreError> {
        prepare_tables(self.active_conn()?, schemas, self.config.migration_chunk_size, hook)
    }

    pub fn insert_row(&self, schema: &StoreTableSchema, row: &RowRecord) -> Result<(), ChordStoreError> {
        insert_row(self.active_conn()?, schema, row)
    }

    pub fn insert_rows_batch(&self, schema: &StoreTableSchema, rows: &[RowRecord]) -> Result<(), ChordStoreError> {
        insert_rows_batch(self.active_conn()?, schema, rows)
    }

    pub fn upsert_row(&self, schema: &StoreTableSchema, row: &RowRecord) -> Result<(), ChordStoreError> {
        upsert_row(self.active_conn()?, schema, row)
    }

    pub fn get_row_by_key(
        &self,
        schema: &StoreTableSchema,
        key: &[RowValue],
    ) -> Result<Option<RowRecord>, ChordStoreError> {
        get_row_by_key(self.active_conn()?, schema, key)
    }

    pub fn update_row(
        &self,
        schema: &StoreTableSchema,
        key: &[RowValue],
        patch: &RowRecord,
    ) -> Result<bool, ChordStoreError> {
        update_row(self.active_conn()?, schema, key, patch)
    }

    pub fn delete_row(&self, schema: &StoreTableSchema, key: &[RowValue]) -> Result<bool, ChordStoreError> {
        delete_row(self.active_conn()?, schema, key)
    }

    pub fn scan_rows_key_ordered(
        &self,
        schema: &StoreTableSchema,
        after_key: Option<&[RowValue]>,
        limit: Option<usize>,
    ) -> Result<Vec<RowRecord>, ChordStoreError> {
        scan_rows_key_ordered(self.active_conn()?, schema, after_key, limit)
    }

    pub fn query_by_index(
        &self,
        schema: &StoreTableSchema,
        index_name: &str,
        prefix_values: &[RowValue],
        limit: Option<usize>,
    ) -> Result<Vec<RowRecord>, ChordStoreError> {
        query_by_index(self.active_conn()?, schema, index_name, prefix_values, limit)
    }

    pub fn create_document(
        &self,
        address: &DocumentAddress,
        spec: &DocumentSpec,
        initial_value: &Value,
        meta: Option<&str>,
    ) -> Result<DocumentRecord, ChordStoreError> {
        create_document(self.active_conn()?, address, spec, initial_value, meta)
    }

    pub fn find_document(&self, address: &DocumentAddress) -> Result<Option<DocumentRecord>, ChordStoreError> {
        find_document(self.active_conn()?, address)
    }

    pub fn find_document_at_seq(
        &self,
        address: &DocumentAddress,
        seq: i64,
    ) -> Result<Option<DocumentRecord>, ChordStoreError> {
        find_document_at_seq(self.active_conn()?, address, seq)
    }

    pub fn load_document(
        &self,
        address: &DocumentAddress,
        spec: &DocumentSpec,
    ) -> Result<Option<LoadedDocument>, ChordStoreError> {
        load_document(self.active_conn()?, address, spec)
    }

    pub fn load_document_at_seq(
        &self,
        address: &DocumentAddress,
        spec: &DocumentSpec,
        seq: i64,
    ) -> Result<Option<LoadedDocument>, ChordStoreError> {
        load_document_at_seq(self.active_conn()?, address, spec, seq)
    }

    pub fn change_document(
        &self,
        document_id: i64,
        expected_revision: i64,
        spec: &DocumentSpec,
        ops: &[Op],
        new_value: &Value,
        force_base: bool,
    ) -> Result<(i64, DocumentRecord), ChordStoreError> {
        change_document(
            self.active_conn()?,
            document_id,
            expected_revision,
            spec,
            ops,
            new_value,
            force_base,
        )
    }

    pub fn retire_document(&self, document_id: i64, expected_revision: i64) -> Result<i64, ChordStoreError> {
        retire_document(self.active_conn()?, document_id, expected_revision)
    }

    pub fn list_documents_by_scope(
        &self,
        owner: &str,
        namespace: &str,
        kind: Option<&str>,
        after_id: i64,
        limit: usize,
    ) -> Result<Vec<DocumentRecord>, ChordStoreError> {
        list_documents_by_scope(self.active_conn()?, owner, namespace, kind, after_id, limit)
    }

    pub fn list_documents_by_host(
        &self,
        host: &str,
        after_id: i64,
        limit: usize,
    ) -> Result<Vec<DocumentRecord>, ChordStoreError> {
        list_documents_by_host(self.active_conn()?, host, after_id, limit)
    }

    pub fn list_document_incarnations(
        &self,
        address: &DocumentAddress,
    ) -> Result<Vec<DocumentRecord>, ChordStoreError> {
        list_document_incarnations(self.active_conn()?, address)
    }
}
