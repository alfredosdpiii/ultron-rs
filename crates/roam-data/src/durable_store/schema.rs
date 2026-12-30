//! Durable SQLite schema v3 identifiers, atomic v1->v2->v3 migrations, and strict downgrade refusal.

use crate::sqlite::SqliteError;
use crate::sqlite::pragma::{ImmediateTx, validate_schema_prefix};
use roam_core::ports::storage::DURABLE_SQLITE_SCHEMA_VERSION;
use rusqlite::{Connection, OptionalExtension};
use std::fmt;

pub const CURRENT_SCHEMA_VERSION: u32 = DURABLE_SQLITE_SCHEMA_VERSION;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DurableStoreError {
    UnsupportedSchemaVersion { found: u32, supported: u32 },
    ReadOnlyNeedsMigration { found: u32, required: u32 },
    Sqlite(SqliteError),
    Storage(durable::StorageError),
    InvalidIndexedString(String),
    Corrupt(String),
}

impl fmt::Display for DurableStoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DurableStoreError::UnsupportedSchemaVersion { found, supported } => write!(
                f,
                "unsupported durable SQLite schema version {found}; this binary supports up to version {supported}"
            ),
            DurableStoreError::ReadOnlyNeedsMigration { found, required } => write!(
                f,
                "read-only database at schema version {found} requires migration to version {required}"
            ),
            DurableStoreError::Sqlite(err) => err.fmt(f),
            DurableStoreError::Storage(err) => err.fmt(f),
            DurableStoreError::InvalidIndexedString(msg) => write!(f, "invalid indexed string: {msg}"),
            DurableStoreError::Corrupt(msg) => write!(f, "corrupt durable store: {msg}"),
        }
    }
}

impl std::error::Error for DurableStoreError {}

impl From<SqliteError> for DurableStoreError {
    fn from(value: SqliteError) -> Self {
        DurableStoreError::Sqlite(value)
    }
}

impl From<durable::StorageError> for DurableStoreError {
    fn from(value: durable::StorageError) -> Self {
        DurableStoreError::Storage(value)
    }
}

#[derive(Clone, Debug)]
pub struct TableNames {
    pub durable_schema: String,
    pub durable_metadata: String,
    pub record_ids: String,
    pub conversations: String,
    pub entries: String,
    pub tasks: String,
    pub submissions: String,
    pub documents: String,
    pub document_revisions: String,
}

#[derive(Clone, Debug)]
pub struct IndexNames {
    pub conversations_by_owner_conversation: String,
    pub conversations_by_owner_task: String,
    pub entries_by_conversation: String,
    pub entry_heads_by_conversation: String,
    pub tasks_by_status: String,
    pub tasks_by_conversation: String,
    pub tasks_by_kind: String,
    pub tasks_by_abort_requested: String,
    pub tasks_by_background: String,
    pub submissions_by_request: String,
    pub submissions_by_conversation: String,
    pub submissions_by_status: String,
    pub documents_by_address: String,
    pub documents_by_scope: String,
    pub documents_by_scope_kind: String,
    pub document_revisions_by_kind: String,
}

#[derive(Clone, Debug)]
pub struct SqliteSchema {
    pub tables: TableNames,
    pub indexes: IndexNames,
}

impl SqliteSchema {
    pub fn new(prefix: Option<&str>) -> Result<Self, DurableStoreError> {
        let p = prefix.unwrap_or("");
        validate_schema_prefix(p)?;
        let n = |base: &str| format!("{p}{base}");
        Ok(Self {
            tables: TableNames {
                durable_schema: n("durable_schema"),
                durable_metadata: n("durable_metadata"),
                record_ids: n("record_ids"),
                conversations: n("conversations"),
                entries: n("entries"),
                tasks: n("tasks"),
                submissions: n("submissions"),
                documents: n("documents"),
                document_revisions: n("document_revisions"),
            },
            indexes: IndexNames {
                conversations_by_owner_conversation: n("conversations_by_owner_conversation"),
                conversations_by_owner_task: n("conversations_by_owner_task"),
                entries_by_conversation: n("entries_by_conversation"),
                entry_heads_by_conversation: n("entry_heads_by_conversation"),
                tasks_by_status: n("tasks_by_status"),
                tasks_by_conversation: n("tasks_by_conversation"),
                tasks_by_kind: n("tasks_by_kind"),
                tasks_by_abort_requested: n("tasks_by_abort_requested"),
                tasks_by_background: n("tasks_by_background"),
                submissions_by_request: n("submissions_by_request"),
                submissions_by_conversation: n("submissions_by_conversation"),
                submissions_by_status: n("submissions_by_status"),
                documents_by_address: n("documents_by_address"),
                documents_by_scope: n("documents_by_scope"),
                documents_by_scope_kind: n("documents_by_scope_kind"),
                document_revisions_by_kind: n("document_revisions_by_kind"),
            },
        })
    }

    pub fn select_schema_version_sql(&self) -> String {
        format!("SELECT version FROM {} WHERE singleton = 1", self.tables.durable_schema)
    }

    pub fn create_schema_table_sql(&self) -> String {
        format!(
            "CREATE TABLE IF NOT EXISTS {} (
                singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
                version INTEGER NOT NULL CHECK (version >= 0)
            ) STRICT",
            self.tables.durable_schema
        )
    }

    pub fn upsert_schema_version_sql(&self) -> String {
        format!(
            "INSERT INTO {} (singleton, version) VALUES (1, ?1)
             ON CONFLICT(singleton) DO UPDATE SET version = excluded.version",
            self.tables.durable_schema
        )
    }
}

fn read_schema_version(conn: &Connection, schema: &SqliteSchema) -> Result<Option<u32>, DurableStoreError> {
    let exists: Option<i64> = conn
        .query_row(
            "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1",
            [&schema.tables.durable_schema],
            |row| row.get(0),
        )
        .optional()
        .map_err(|err| SqliteError::Sql(err.to_string()))?;
    if exists.is_none() {
        return Ok(None);
    }
    let sql = schema.select_schema_version_sql();
    let raw: Option<i64> = conn
        .query_row(&sql, [], |row| row.get(0))
        .optional()
        .map_err(|err| SqliteError::Sql(err.to_string()))?;
    match raw {
        None => Ok(Some(0)),
        Some(v) if v < 0 => Err(DurableStoreError::Corrupt(format!(
            "negative durable_schema version: {v}"
        ))),
        Some(v) => u32::try_from(v)
            .map(Some)
            .map_err(|_| DurableStoreError::Corrupt(format!("schema version out of range: {v}"))),
    }
}

fn run_batch(conn: &Connection, statements: &[String]) -> Result<(), DurableStoreError> {
    for sql in statements {
        conn.execute_batch(sql)
            .map_err(|err| SqliteError::Sql(format!("{err} (sql: {sql})")))?;
    }
    Ok(())
}

fn migration_v1_statements(schema: &SqliteSchema) -> Vec<String> {
    let t = &schema.tables;
    let i = &schema.indexes;
    vec![
        format!(
            "CREATE TABLE {} (
                singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
                next_id TEXT NOT NULL,
                next_seq INTEGER NOT NULL
            ) STRICT",
            t.durable_metadata
        ),
        format!(
            "INSERT INTO {} (singleton, next_id, next_seq) VALUES (1, '2', 1)",
            t.durable_metadata
        ),
        format!(
            "CREATE TABLE {} (
                id INTEGER PRIMARY KEY,
                record_type TEXT NOT NULL CHECK (record_type IN ('conversation', 'entry', 'task', 'submission', 'document'))
            ) STRICT",
            t.record_ids
        ),
        format!(
            "CREATE TABLE {} (
                id INTEGER PRIMARY KEY,
                owner_conversation_id INTEGER,
                owner_task_id INTEGER,
                record TEXT NOT NULL CHECK (json_valid(record))
            ) STRICT",
            t.conversations
        ),
        format!(
            "CREATE INDEX {} ON {} (owner_conversation_id, id)",
            i.conversations_by_owner_conversation, t.conversations
        ),
        format!(
            "CREATE INDEX {} ON {} (owner_task_id, id)",
            i.conversations_by_owner_task, t.conversations
        ),
        format!(
            "CREATE TABLE {} (
                id INTEGER PRIMARY KEY,
                conversation_id INTEGER NOT NULL,
                head INTEGER,
                commit_seq INTEGER NOT NULL,
                record TEXT NOT NULL CHECK (json_valid(record))
            ) STRICT",
            t.entries
        ),
        format!(
            "CREATE INDEX {} ON {} (conversation_id, id DESC)",
            i.entries_by_conversation, t.entries
        ),
        format!(
            "CREATE INDEX {} ON {} (conversation_id, id DESC) WHERE head IS NOT NULL",
            i.entry_heads_by_conversation, t.entries
        ),
        format!(
            "CREATE TABLE {} (
                id INTEGER PRIMARY KEY,
                conversation_id INTEGER NOT NULL,
                kind TEXT NOT NULL,
                status TEXT NOT NULL CHECK (status IN ('pending', 'running', 'waiting', 'completing', 'terminal')),
                abort_requested INTEGER NOT NULL CHECK (abort_requested IN (0, 1)),
                background INTEGER NOT NULL CHECK (background IN (0, 1)),
                record TEXT NOT NULL CHECK (json_valid(record))
            ) STRICT",
            t.tasks
        ),
        format!("CREATE INDEX {} ON {} (status, id)", i.tasks_by_status, t.tasks),
        format!(
            "CREATE INDEX {} ON {} (conversation_id, id)",
            i.tasks_by_conversation, t.tasks
        ),
        format!("CREATE INDEX {} ON {} (kind, id)", i.tasks_by_kind, t.tasks),
        format!(
            "CREATE INDEX {} ON {} (abort_requested, id)",
            i.tasks_by_abort_requested, t.tasks
        ),
        format!(
            "CREATE INDEX {} ON {} (background, id)",
            i.tasks_by_background, t.tasks
        ),
        format!(
            "CREATE TABLE {} (
                id INTEGER PRIMARY KEY,
                conversation_id INTEGER NOT NULL,
                request_id TEXT,
                status TEXT NOT NULL CHECK (status IN ('queued', 'placed', 'done', 'unanswered')),
                record TEXT NOT NULL CHECK (json_valid(record))
            ) STRICT",
            t.submissions
        ),
        format!(
            "CREATE INDEX {} ON {} (conversation_id, request_id)",
            i.submissions_by_request, t.submissions
        ),
        format!(
            "CREATE INDEX {} ON {} (conversation_id, id)",
            i.submissions_by_conversation, t.submissions
        ),
        format!(
            "CREATE INDEX {} ON {} (status, id)",
            i.submissions_by_status, t.submissions
        ),
        format!(
            "CREATE TABLE {} (
                id INTEGER PRIMARY KEY,
                kind TEXT NOT NULL,
                family INTEGER NOT NULL CHECK (family IN (0, 1)),
                key_value TEXT NOT NULL,
                scope_kind TEXT NOT NULL CHECK (scope_kind IN ('session', 'conversation', 'task')),
                owner_id INTEGER NOT NULL,
                created_at INTEGER NOT NULL,
                retired_at INTEGER,
                record TEXT NOT NULL CHECK (json_valid(record))
            ) STRICT",
            t.documents
        ),
        format!(
            "CREATE INDEX {} ON {} (kind, scope_kind, owner_id, family, key_value, created_at DESC, retired_at)",
            i.documents_by_address, t.documents
        ),
        format!(
            "CREATE INDEX {} ON {} (scope_kind, owner_id, id)",
            i.documents_by_scope, t.documents
        ),
        format!(
            "CREATE INDEX {} ON {} (scope_kind, owner_id, kind, id)",
            i.documents_by_scope_kind, t.documents
        ),
        format!(
            "CREATE TABLE {} (
                document_id INTEGER NOT NULL,
                seq INTEGER NOT NULL,
                kind TEXT NOT NULL CHECK (kind IN ('base', 'delta')),
                version INTEGER NOT NULL,
                content TEXT NOT NULL CHECK (json_valid(content)),
                PRIMARY KEY (document_id, seq)
            ) STRICT",
            t.document_revisions
        ),
        format!(
            "CREATE INDEX {} ON {} (document_id, kind, seq DESC)",
            i.document_revisions_by_kind, t.document_revisions
        ),
    ]
}

fn migration_v2_statements(schema: &SqliteSchema) -> Vec<String> {
    let t = &schema.tables;
    let i = &schema.indexes;
    let rebuilt = format!("{}_v2", t.tasks);
    vec![
        format!(
            "CREATE TABLE {rebuilt} (
                id INTEGER PRIMARY KEY,
                conversation_id INTEGER NOT NULL,
                kind TEXT NOT NULL,
                status TEXT NOT NULL CHECK (status IN ('pending', 'running', 'waiting', 'sleeping', 'completing', 'terminal')),
                abort_requested INTEGER NOT NULL CHECK (abort_requested IN (0, 1)),
                background INTEGER NOT NULL CHECK (background IN (0, 1)),
                record TEXT NOT NULL CHECK (json_valid(record))
            ) STRICT"
        ),
        format!(
            "INSERT INTO {rebuilt} (id, conversation_id, kind, status, abort_requested, background, record)
             SELECT id, conversation_id, kind, status, abort_requested, background, record FROM {}",
            t.tasks
        ),
        format!("DROP TABLE {}", t.tasks),
        format!("ALTER TABLE {rebuilt} RENAME TO {}", t.tasks),
        format!("CREATE INDEX {} ON {} (status, id)", i.tasks_by_status, t.tasks),
        format!(
            "CREATE INDEX {} ON {} (conversation_id, id)",
            i.tasks_by_conversation, t.tasks
        ),
        format!("CREATE INDEX {} ON {} (kind, id)", i.tasks_by_kind, t.tasks),
        format!(
            "CREATE INDEX {} ON {} (abort_requested, id)",
            i.tasks_by_abort_requested, t.tasks
        ),
        format!(
            "CREATE INDEX {} ON {} (background, id)",
            i.tasks_by_background, t.tasks
        ),
    ]
}
fn migration_v3_statements(schema: &SqliteSchema) -> Vec<String> {
    let t = &schema.tables;
    let escapes = |column: &str| {
        let unescaped = format!("replace({column}, '\\\\', '')");
        format!("({unescaped} GLOB '*\\ud[89a-f]*' OR {unescaped} GLOB '*\\u0000*')")
    };
    let check = format!("{}_v3_check", t.durable_schema);
    vec![
        format!(
            r#"CREATE TABLE {check} (refused INTEGER
                CONSTRAINT "an indexed string holds a lone surrogate or NUL, which plain text cannot keep" CHECK (refused = 0))"#
        ),
        format!(
            "INSERT INTO {check} SELECT
                (SELECT count(*) FROM {} WHERE {})
                + (SELECT count(*) FROM {} WHERE request_id IS NOT NULL AND {})
                + (SELECT count(*) FROM {} WHERE {} OR {})",
            t.tasks,
            escapes("kind"),
            t.submissions,
            escapes("request_id"),
            t.documents,
            escapes("kind"),
            escapes("key_value")
        ),
        format!("DROP TABLE {check}"),
        format!("UPDATE {} SET kind = json_extract(kind, '$')", t.tasks),
        format!(
            "UPDATE {} SET request_id = json_extract(request_id, '$') WHERE request_id IS NOT NULL",
            t.submissions
        ),
        format!(
            "UPDATE {} SET kind = json_extract(kind, '$'), key_value = json_extract(key_value, '$')",
            t.documents
        ),
    ]
}

fn check_version_guard(found: u32) -> Result<(), DurableStoreError> {
    if found > CURRENT_SCHEMA_VERSION {
        return Err(DurableStoreError::UnsupportedSchemaVersion {
            found,
            supported: CURRENT_SCHEMA_VERSION,
        });
    }
    Ok(())
}

fn apply_pending_migrations(
    tx_conn: &Connection,
    schema: &SqliteSchema,
    current: u32,
) -> Result<(), DurableStoreError> {
    if current < 1 {
        run_batch(tx_conn, &migration_v1_statements(schema))?;
    }
    if current < 2 {
        run_batch(tx_conn, &migration_v2_statements(schema))?;
    }
    if current < 3 {
        run_batch(tx_conn, &migration_v3_statements(schema))?;
    }
    let upsert = schema.upsert_schema_version_sql();
    tx_conn
        .execute(&upsert, [i64::from(CURRENT_SCHEMA_VERSION)])
        .map_err(|err| SqliteError::Sql(err.to_string()))?;
    Ok(())
}

/// Inspect schema version, refuse downgrade when `found > CURRENT_SCHEMA_VERSION`, and apply pending
/// v1->v2->v3 migrations atomically inside `BEGIN IMMEDIATE`.
pub fn ensure_schema(conn: &Connection, schema: &SqliteSchema, read_only: bool) -> Result<u32, DurableStoreError> {
    if let Some(found) = read_schema_version(conn, schema)? {
        check_version_guard(found)?;
        if found == CURRENT_SCHEMA_VERSION {
            return Ok(found);
        }
        if read_only {
            return Err(DurableStoreError::ReadOnlyNeedsMigration {
                found,
                required: CURRENT_SCHEMA_VERSION,
            });
        }
    } else if read_only {
        return Err(DurableStoreError::ReadOnlyNeedsMigration {
            found: 0,
            required: CURRENT_SCHEMA_VERSION,
        });
    }

    let tx = ImmediateTx::begin(conn)?;
    let tx_conn = tx.conn();

    // Re-check inside BEGIN IMMEDIATE to avoid downgrade or duplicate migration under concurrent open.
    if let Some(found) = read_schema_version(tx_conn, schema)? {
        check_version_guard(found)?;
        if found == CURRENT_SCHEMA_VERSION {
            tx.commit()?;
            return Ok(found);
        }
    }

    let create_table = schema.create_schema_table_sql();
    tx_conn
        .execute_batch(&create_table)
        .map_err(|err| SqliteError::Sql(err.to_string()))?;

    let current = read_schema_version(tx_conn, schema)?.unwrap_or(0);
    check_version_guard(current)?;
    apply_pending_migrations(tx_conn, schema, current)?;

    tx.commit()?;
    Ok(CURRENT_SCHEMA_VERSION)
}
