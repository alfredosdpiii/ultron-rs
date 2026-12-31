use crate::sqlite::{SqliteDurability, SqliteError, SqliteOpenOptions};
use rusqlite::Connection;

/// Validate an optional SQLite schema prefix matching upstream `@earendil-works/chord/sqlite`.
pub fn validate_schema_prefix(prefix: &str) -> Result<(), SqliteError> {
    if prefix.is_empty() {
        return Ok(());
    }
    let bytes = prefix.as_bytes();
    let first_ok = bytes[0].is_ascii_alphabetic() || bytes[0] == b'_';
    let rest_ok = bytes[1..].iter().all(|b| b.is_ascii_alphanumeric() || *b == b'_');
    if !first_ok || !rest_ok {
        return Err(SqliteError::InvalidPrefix(format!(
            "SQLite schema prefix must be a valid ASCII identifier: {prefix:?}"
        )));
    }
    if prefix.len() >= 7 && prefix[..7].eq_ignore_ascii_case("sqlite_") {
        return Err(SqliteError::InvalidPrefix(format!(
            "SQLite schema prefix must not start with sqlite_: {prefix:?}"
        )));
    }
    Ok(())
}

/// Apply standard Ultron Roam WAL, foreign-key, busy-timeout, and synchronous pragmas.
pub fn apply_pragmas(conn: &Connection, options: &SqliteOpenOptions, is_memory: bool) -> Result<(), SqliteError> {
    conn.execute_batch(&format!(
        "PRAGMA foreign_keys = ON; PRAGMA busy_timeout = {};",
        options.busy_timeout_ms
    ))
    .map_err(|err| SqliteError::Pragma(err.to_string()))?;

    if options.read_only {
        return Ok(());
    }

    let sync_mode = match options.durability {
        SqliteDurability::Normal => "NORMAL",
        SqliteDurability::Full => "FULL",
    };

    if !is_memory {
        let mode: String = conn
            .query_row("PRAGMA journal_mode = WAL", [], |row| row.get(0))
            .map_err(|err| SqliteError::Pragma(format!("failed to enable WAL: {err}")))?;
        if !mode.eq_ignore_ascii_case("wal") {
            return Err(SqliteError::Pragma(format!("expected WAL journal_mode, got {mode:?}")));
        }
        conn.execute_batch(&format!("PRAGMA wal_autocheckpoint = {};", options.wal_autocheckpoint))
            .map_err(|err| SqliteError::Pragma(err.to_string()))?;
    }

    conn.execute_batch(&format!("PRAGMA synchronous = {sync_mode};"))
        .map_err(|err| SqliteError::Pragma(err.to_string()))?;

    Ok(())
}

/// Write transaction acquired with `BEGIN IMMEDIATE`; rolls back on drop unless committed.
pub struct ImmediateTx<'a> {
    conn: &'a Connection,
    committed: bool,
}

impl<'a> ImmediateTx<'a> {
    pub fn begin(conn: &'a Connection) -> Result<Self, SqliteError> {
        conn.execute_batch("BEGIN IMMEDIATE")
            .map_err(|err| SqliteError::Sql(err.to_string()))?;
        Ok(Self { conn, committed: false })
    }

    pub fn conn(&self) -> &'a Connection {
        self.conn
    }

    pub fn commit(mut self) -> Result<(), SqliteError> {
        self.conn
            .execute_batch("COMMIT")
            .map_err(|err| SqliteError::Sql(err.to_string()))?;
        self.committed = true;
        Ok(())
    }
}

impl Drop for ImmediateTx<'_> {
    fn drop(&mut self) {
        if !self.committed {
            let _ = self.conn.execute_batch("ROLLBACK");
        }
    }
}

/// Consistent read transaction (`BEGIN DEFERRED`); rolls back on drop.
pub struct ReadTx<'a> {
    conn: &'a Connection,
}

impl<'a> ReadTx<'a> {
    pub fn begin(conn: &'a Connection) -> Result<Self, SqliteError> {
        conn.execute_batch("BEGIN DEFERRED")
            .map_err(|err| SqliteError::Sql(err.to_string()))?;
        Ok(Self { conn })
    }

    pub fn conn(&self) -> &'a Connection {
        self.conn
    }
}

impl Drop for ReadTx<'_> {
    fn drop(&mut self) {
        let _ = self.conn.execute_batch("ROLLBACK");
    }
}
