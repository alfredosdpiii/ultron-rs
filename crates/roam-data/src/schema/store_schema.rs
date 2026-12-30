//! Chord SQLite store schema v4 (`chord_meta`, `chord_tables`, `chord_documents`,
//! `chord_revisions`, `chord_outbox`) and contiguous schema migrations.

use super::ChordStoreError;
use crate::sqlite::pragma::ImmediateTx;
use roam_core::ports::CHORD_SQLITE_SCHEMA_VERSION;
use rusqlite::{Connection, OptionalExtension};

pub const CHORD_STORE_SCHEMA_TABLE: &str = "chord_store_schema";
pub const CHORD_STORE_SCHEMA_VERSION: u32 = CHORD_SQLITE_SCHEMA_VERSION;

pub const TABLE_META: &str = "chord_meta";
pub const TABLE_TABLES: &str = "chord_tables";
pub const TABLE_DOCUMENTS: &str = "chord_documents";
pub const TABLE_REVISIONS: &str = "chord_revisions";
pub const TABLE_OUTBOX: &str = "chord_outbox";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChordMetaRow {
    pub last_seq: i64,
    pub next_id: i64,
    pub outbox: bool,
    pub outbox_floor: i64,
}

const MIGRATION_1: &[&str] = &[
    "CREATE TABLE chord_meta (
        singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
        last_seq INTEGER NOT NULL,
        next_id INTEGER NOT NULL,
        outbox INTEGER NOT NULL CHECK (outbox IN (0, 1)),
        outbox_floor INTEGER NOT NULL
    ) STRICT",
    "INSERT INTO chord_meta (singleton, last_seq, next_id, outbox, outbox_floor) VALUES (1, 0, 2, 0, 0)",
    "CREATE TABLE chord_tables (name TEXT PRIMARY KEY, definition TEXT NOT NULL) STRICT, WITHOUT ROWID",
    "CREATE TABLE chord_documents (
        id INTEGER PRIMARY KEY,
        owner TEXT NOT NULL,
        namespace TEXT NOT NULL,
        kind TEXT NOT NULL,
        key TEXT NOT NULL,
        history TEXT NOT NULL CHECK (history IN ('none', 'latest', 'rewindable')),
        created_at INTEGER NOT NULL,
        retired_at INTEGER,
        meta TEXT,
        revision INTEGER NOT NULL,
        version INTEGER NOT NULL,
        fingerprint TEXT NOT NULL
    ) STRICT",
    "CREATE UNIQUE INDEX chord_documents_live ON chord_documents (owner, namespace, kind, key)
        WHERE retired_at IS NULL",
    "CREATE TABLE chord_revisions (
        document_id INTEGER NOT NULL,
        seq INTEGER NOT NULL,
        kind TEXT NOT NULL CHECK (kind IN ('base', 'delta')),
        version INTEGER NOT NULL,
        content TEXT NOT NULL,
        PRIMARY KEY (document_id, seq)
    ) STRICT, WITHOUT ROWID",
    "CREATE TABLE chord_outbox (
        seq INTEGER PRIMARY KEY,
        format INTEGER NOT NULL,
        next_id INTEGER NOT NULL,
        writes TEXT NOT NULL
    ) STRICT",
];

const MIGRATION_2: &[&str] = &[
    "CREATE INDEX chord_documents_address ON chord_documents (owner, namespace, kind, key, created_at)",
    "CREATE INDEX chord_documents_scope ON chord_documents (owner, namespace, id)",
    "CREATE INDEX chord_revisions_bases ON chord_revisions (document_id, seq) WHERE kind = 'base'",
];

const MIGRATION_3: &[&str] = &[
    "ALTER TABLE chord_documents ADD COLUMN host TEXT",
    "CREATE INDEX chord_documents_host ON chord_documents (host) WHERE host IS NOT NULL",
];

// Entry 4 marks a store converted to a clean definition history (upstream ERNDL-1192).
const MIGRATION_4: &[&str] = &[];

const MIGRATIONS: [(u32, &[&str]); 4] = [(1, MIGRATION_1), (2, MIGRATION_2), (3, MIGRATION_3), (4, MIGRATION_4)];

/// Verifies UTF-8 text encoding, applies contiguous Chord store schema migrations 1..=4
/// atomically, and strictly refuses downgrades (`stored_version > 4`) without mutating the DB.
pub fn apply_chord_store_schema(conn: &Connection) -> Result<ChordMetaRow, ChordStoreError> {
    if let Some(meta) = fast_path_current_meta(conn)? {
        return Ok(meta);
    }

    check_utf8_encoding(conn)?;

    // Refuse downgrade before opening a write transaction so newer DBs are never touched.
    if let Some(existing_version) = read_existing_schema_version(conn)?
        && existing_version > CHORD_STORE_SCHEMA_VERSION
    {
        return Err(ChordStoreError::DowngradeRefused {
            target: CHORD_STORE_SCHEMA_TABLE.to_owned(),
            stored_version: existing_version,
            code_version: CHORD_STORE_SCHEMA_VERSION,
        });
    }

    let tx = ImmediateTx::begin(conn)?;
    tx.conn()
        .execute_batch(
            "CREATE TABLE IF NOT EXISTS chord_store_schema (
                singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
                version INTEGER NOT NULL CHECK (version >= 0)
            ) STRICT;
            INSERT OR IGNORE INTO chord_store_schema (singleton, version) VALUES (1, 0);",
        )
        .map_err(ChordStoreError::from_rusqlite)?;

    let stored_i64: i64 = tx
        .conn()
        .query_row(
            "SELECT version FROM chord_store_schema WHERE singleton = 1",
            [],
            |row| row.get(0),
        )
        .map_err(ChordStoreError::from_rusqlite)?;
    let stored_version = u32::try_from(stored_i64)
        .map_err(|_| ChordStoreError::InvalidSchema(format!("invalid schema version {stored_i64}")))?;

    if stored_version > CHORD_STORE_SCHEMA_VERSION {
        return Err(ChordStoreError::DowngradeRefused {
            target: CHORD_STORE_SCHEMA_TABLE.to_owned(),
            stored_version,
            code_version: CHORD_STORE_SCHEMA_VERSION,
        });
    }

    for (version, statements) in MIGRATIONS {
        if version <= stored_version {
            continue;
        }
        for sql in statements {
            tx.conn().execute_batch(sql).map_err(ChordStoreError::from_rusqlite)?;
        }
        tx.conn()
            .execute(
                "UPDATE chord_store_schema SET version = ?1 WHERE singleton = 1",
                [i64::from(version)],
            )
            .map_err(ChordStoreError::from_rusqlite)?;
    }

    let meta = read_meta_row(tx.conn())?;
    tx.commit()?;
    Ok(meta)
}

fn read_existing_schema_version(conn: &Connection) -> Result<Option<u32>, ChordStoreError> {
    let exists: Option<i64> = conn
        .query_row(
            "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'chord_store_schema'",
            [],
            |row| row.get(0),
        )
        .optional()
        .map_err(ChordStoreError::from_rusqlite)?;
    if exists.is_none() {
        return Ok(None);
    }
    let version: Option<i64> = conn
        .query_row(
            "SELECT version FROM chord_store_schema WHERE singleton = 1",
            [],
            |row| row.get(0),
        )
        .optional()
        .map_err(ChordStoreError::from_rusqlite)?;
    version
        .map(|v| u32::try_from(v).map_err(|_| ChordStoreError::InvalidSchema(format!("invalid schema version {v}"))))
        .transpose()
}

fn fast_path_current_meta(conn: &Connection) -> Result<Option<ChordMetaRow>, ChordStoreError> {
    let Some(version) = read_existing_schema_version(conn)? else {
        return Ok(None);
    };
    if version > CHORD_STORE_SCHEMA_VERSION {
        return Err(ChordStoreError::DowngradeRefused {
            target: CHORD_STORE_SCHEMA_TABLE.to_owned(),
            stored_version: version,
            code_version: CHORD_STORE_SCHEMA_VERSION,
        });
    }
    if version != CHORD_STORE_SCHEMA_VERSION {
        return Ok(None);
    }
    check_utf8_encoding(conn)?;
    read_meta_row(conn).map(Some)
}

pub fn read_meta_row(conn: &Connection) -> Result<ChordMetaRow, ChordStoreError> {
    conn.query_row(
        "SELECT last_seq, next_id, outbox, outbox_floor FROM chord_meta WHERE singleton = 1",
        [],
        |row| {
            let outbox_int: i64 = row.get(2)?;
            Ok(ChordMetaRow {
                last_seq: row.get(0)?,
                next_id: row.get(1)?,
                outbox: outbox_int != 0,
                outbox_floor: row.get(3)?,
            })
        },
    )
    .map_err(ChordStoreError::from_rusqlite)
}

fn check_utf8_encoding(conn: &Connection) -> Result<(), ChordStoreError> {
    let encoding: String = conn
        .query_row("PRAGMA encoding", [], |row| row.get(0))
        .map_err(ChordStoreError::from_rusqlite)?;
    if encoding != "UTF-8" {
        return Err(ChordStoreError::Encoding(format!(
            "store requires UTF-8 text encoding, found {encoding:?}"
        )));
    }
    Ok(())
}
