//! Chord SQLite store schema v4, declared table definitions, and canonical fingerprints.

pub mod fingerprint;
pub mod store_schema;
pub mod table_def;

use crate::sqlite::SqliteError;
use std::fmt;

pub use fingerprint::{TABLE_FORM_VERSION, hash64, schema_fingerprint, table_fingerprint};
pub use store_schema::{CHORD_STORE_SCHEMA_TABLE, CHORD_STORE_SCHEMA_VERSION, ChordMetaRow, apply_chord_store_schema};
pub use table_def::{
    ColumnDefault, ColumnSpec, ColumnType, IndexSpec, RecordedColumn, RecordedIndex, RecordedTable, StoreTableSchema,
    TableState, column_sql, create_index_sql, create_table_sql, drop_index_sql, quote_ident, table_sql_name,
    validate_identifier, validate_owner_name, version_column,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChordStoreError {
    Sqlite(SqliteError),
    FullDisk(String),
    Encoding(String),
    InvalidSchema(String),
    DowngradeRefused {
        target: String,
        stored_version: u32,
        code_version: u32,
    },
    VersionOlderThanHistory {
        table: String,
        stored_version: u32,
        base_version: u32,
    },
    FingerprintMismatch {
        target: String,
        version: u32,
        stored: String,
        expected: String,
    },
    MigratingWithoutDataStep {
        table: String,
        version: u32,
    },
    InvalidRow(String),
    PrimaryKeyViolation(String),
    UniqueViolation(String),
    NotFound(String),
    RevisionConflict {
        document_id: i64,
        expected_revision: i64,
    },
    HostMismatch(String),
    Delta(String),
    MigrationAborted(String),
    Closed,
}

impl ChordStoreError {
    pub fn from_rusqlite(err: rusqlite::Error) -> Self {
        if let rusqlite::Error::SqliteFailure(code, ref msg) = err {
            match code.code {
                rusqlite::ErrorCode::DiskFull => {
                    return Self::FullDisk(msg.clone().unwrap_or_else(|| err.to_string()));
                }
                rusqlite::ErrorCode::ConstraintViolation => {
                    let detail = msg.clone().unwrap_or_else(|| err.to_string());
                    // SQLite reports both PK and secondary UNIQUE conflicts with "UNIQUE constraint failed"
                    // in message text; distinguish them via the exact extended error code.
                    match code.extended_code {
                        rusqlite::ffi::SQLITE_CONSTRAINT_PRIMARYKEY => {
                            return Self::PrimaryKeyViolation(detail);
                        }
                        rusqlite::ffi::SQLITE_CONSTRAINT_UNIQUE => {
                            return Self::UniqueViolation(detail);
                        }
                        _ => {
                            if detail.contains("PRIMARY KEY") {
                                return Self::PrimaryKeyViolation(detail);
                            }
                            if detail.contains("UNIQUE") {
                                return Self::UniqueViolation(detail);
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        Self::Sqlite(SqliteError::Sql(err.to_string()))
    }
}

impl From<SqliteError> for ChordStoreError {
    fn from(err: SqliteError) -> Self {
        Self::Sqlite(err)
    }
}

impl fmt::Display for ChordStoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Sqlite(err) => write!(f, "{err}"),
            Self::FullDisk(msg) => write!(f, "sqlite database or disk full: {msg}"),
            Self::Encoding(msg) => write!(f, "invalid sqlite text encoding: {msg}"),
            Self::InvalidSchema(msg) => write!(f, "invalid schema: {msg}"),
            Self::DowngradeRefused {
                target,
                stored_version,
                code_version,
            } => write!(
                f,
                "{target}: store has version {stored_version}, newer than supported version {code_version}"
            ),
            Self::VersionOlderThanHistory {
                table,
                stored_version,
                base_version,
            } => write!(
                f,
                "{table}: store has version {stored_version}, older than history base {base_version}"
            ),
            Self::FingerprintMismatch {
                target,
                version,
                stored,
                expected,
            } => write!(
                f,
                "{target}: version {version} recorded with fingerprint {stored}, expected {expected}"
            ),
            Self::MigratingWithoutDataStep { table, version } => write!(
                f,
                "{table}: version {version} is recorded migrating without a resumable data step"
            ),
            Self::InvalidRow(msg) => write!(f, "invalid row: {msg}"),
            Self::PrimaryKeyViolation(msg) => write!(f, "primary key violation: {msg}"),
            Self::UniqueViolation(msg) => write!(f, "unique constraint violation: {msg}"),
            Self::NotFound(msg) => write!(f, "not found: {msg}"),
            Self::RevisionConflict {
                document_id,
                expected_revision,
            } => write!(
                f,
                "document {document_id}: not live at expected revision {expected_revision}"
            ),
            Self::HostMismatch(msg) => write!(f, "document host mismatch: {msg}"),
            Self::Delta(msg) => write!(f, "chord delta error: {msg}"),
            Self::MigrationAborted(msg) => write!(f, "migration aborted: {msg}"),
            Self::Closed => f.write_str("chord sqlite store is closed"),
        }
    }
}

impl std::error::Error for ChordStoreError {}
