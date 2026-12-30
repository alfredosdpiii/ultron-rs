//! Low-level SQLite WAL connection opening, pragmas, consistent snapshots, and checkpointing.

pub mod pragma;

use pragma::{apply_pragmas, validate_schema_prefix};
use rusqlite::{Connection, OpenFlags, backup::Backup};
use std::fmt;
use std::path::Path;
use std::time::Duration;

pub const DEFAULT_BUSY_TIMEOUT_MS: u64 = 5_000;
pub const DEFAULT_WAL_AUTOCHECKPOINT: u32 = 1_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SqliteDurability {
    /// `PRAGMA synchronous = NORMAL` (WAL default; fsync on checkpoint).
    Normal,
    /// `PRAGMA synchronous = FULL` (fsync on every WAL commit).
    Full,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SqliteOpenOptions {
    pub durability: SqliteDurability,
    pub busy_timeout_ms: u64,
    pub wal_autocheckpoint: u32,
    pub read_only: bool,
    pub prefix: Option<String>,
}

impl Default for SqliteOpenOptions {
    fn default() -> Self {
        Self {
            durability: SqliteDurability::Normal,
            busy_timeout_ms: DEFAULT_BUSY_TIMEOUT_MS,
            wal_autocheckpoint: DEFAULT_WAL_AUTOCHECKPOINT,
            read_only: false,
            prefix: None,
        }
    }
}

impl SqliteOpenOptions {
    pub fn normal() -> Self {
        Self::default()
    }

    pub fn full() -> Self {
        Self {
            durability: SqliteDurability::Full,
            ..Self::default()
        }
    }

    pub fn read_only() -> Self {
        Self {
            read_only: true,
            ..Self::default()
        }
    }

    pub fn with_durability(mut self, durability: SqliteDurability) -> Self {
        self.durability = durability;
        self
    }

    pub fn with_busy_timeout_ms(mut self, busy_timeout_ms: u64) -> Self {
        self.busy_timeout_ms = busy_timeout_ms;
        self
    }

    pub fn with_wal_autocheckpoint(mut self, pages: u32) -> Self {
        self.wal_autocheckpoint = pages;
        self
    }

    pub fn with_read_only(mut self, read_only: bool) -> Self {
        self.read_only = read_only;
        self
    }

    pub fn with_prefix(mut self, prefix: impl Into<String>) -> Self {
        self.prefix = Some(prefix.into());
        self
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SqliteError {
    Open(String),
    Pragma(String),
    Backup(String),
    Sql(String),
    InvalidPrefix(String),
}

impl fmt::Display for SqliteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SqliteError::Open(msg) => write!(f, "sqlite open error: {msg}"),
            SqliteError::Pragma(msg) => write!(f, "sqlite pragma error: {msg}"),
            SqliteError::Backup(msg) => write!(f, "sqlite backup error: {msg}"),
            SqliteError::Sql(msg) => write!(f, "sqlite error: {msg}"),
            SqliteError::InvalidPrefix(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for SqliteError {}

fn open_configured(path: Option<&Path>, options: &SqliteOpenOptions) -> Result<Connection, SqliteError> {
    if let Some(prefix) = &options.prefix {
        validate_schema_prefix(prefix)?;
    }
    let conn = match path {
        Some(path) => {
            let flags = if options.read_only {
                OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX
            } else {
                OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE | OpenFlags::SQLITE_OPEN_NO_MUTEX
            };
            Connection::open_with_flags(path, flags)
                .map_err(|err| SqliteError::Open(format!("{}: {err}", path.display())))?
        }
        None => Connection::open_in_memory().map_err(|err| SqliteError::Open(err.to_string()))?,
    };
    apply_pragmas(&conn, options, path.is_none())?;
    Ok(conn)
}

/// Open a file-backed SQLite connection with WAL pragmas configured.
pub fn open_connection(path: &Path, options: &SqliteOpenOptions) -> Result<Connection, SqliteError> {
    open_configured(Some(path), options)
}

/// Open an in-memory SQLite connection with matching pragmas configured.
pub fn open_memory_connection(options: &SqliteOpenOptions) -> Result<Connection, SqliteError> {
    open_configured(None, options)
}

/// Run `PRAGMA wal_checkpoint(TRUNCATE)` for clean WAL truncation on graceful close.
pub fn checkpoint_truncate(conn: &Connection) -> Result<(), SqliteError> {
    conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_row| Ok(()))
        .map_err(|err| SqliteError::Pragma(format!("wal_checkpoint(TRUNCATE) failed: {err}")))
}

/// Run `PRAGMA integrity_check` and return all reported lines (`["ok"]` when healthy).
pub fn integrity_check(conn: &Connection) -> Result<Vec<String>, SqliteError> {
    let mut stmt = conn
        .prepare("PRAGMA integrity_check")
        .map_err(|err| SqliteError::Sql(err.to_string()))?;
    let rows = stmt
        .query_map([], |row| row.get::<_, String>(0))
        .map_err(|err| SqliteError::Sql(err.to_string()))?;
    let mut results = Vec::new();
    for row in rows {
        results.push(row.map_err(|err| SqliteError::Sql(err.to_string()))?);
    }
    Ok(results)
}

/// Produce a consistent point-in-time SQLite backup snapshot of `src` at `dest_path`.
pub fn snapshot_connection(src: &Connection, dest_path: &Path) -> Result<(), SqliteError> {
    if let Some(parent) = dest_path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)
            .map_err(|err| SqliteError::Backup(format!("failed to create snapshot dir: {err}")))?;
    }
    let mut dst = Connection::open_with_flags(
        dest_path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|err| SqliteError::Backup(format!("{}: {err}", dest_path.display())))?;
    let backup = Backup::new(src, &mut dst).map_err(|err| SqliteError::Backup(format!("backup init failed: {err}")))?;
    backup
        .run_to_completion(128, Duration::from_millis(5), None)
        .map_err(|err| SqliteError::Backup(format!("backup step failed: {err}")))?;
    drop(backup);
    Ok(())
}

/// Open `src_path` in read-only mode and produce a consistent backup snapshot at `dest_path`.
pub fn snapshot_path_read_only(src_path: &Path, dest_path: &Path, busy_timeout_ms: u64) -> Result<(), SqliteError> {
    let opts = SqliteOpenOptions::read_only().with_busy_timeout_ms(busy_timeout_ms);
    let src = open_connection(src_path, &opts)?;
    snapshot_connection(&src, dest_path)
}
