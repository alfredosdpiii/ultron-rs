//! Connections: open, pragmas, batches, and typed single-row reads.

use std::path::Path;
use std::sync::atomic::AtomicUsize;

use sqlite_shim as ffi;

use crate::error::Result;
use crate::statement::Statement;
use crate::transaction::{Transaction, TransactionBehavior};
use crate::value::Value;

/// An open SQLite database, safe to share across threads (sqlite's
/// FULLMUTEX mode serializes every call internally).
pub struct Connection {
    pub(crate) handle: ffi::Database,
    pub(crate) transaction_depth: AtomicUsize,
}

impl Connection {
    /// Opens a file-backed database, creating it when missing.
    pub fn open(path: impl AsRef<Path>) -> Result<Connection> {
        let filename = path
            .as_ref()
            .to_str()
            .ok_or_else(|| ffi::SqliteError {
                code: 1,
                message: "database path must be valid UTF-8".into(),
            })?;

        let handle = ffi::open(filename)?;

        Ok(Connection {
            handle,
            transaction_depth: AtomicUsize::new(0),
        })
    }

    /// Opens a private in-memory database.
    pub fn open_in_memory() -> Result<Connection> {
        let handle = ffi::open(":memory:")?;

        Ok(Connection {
            handle,
            transaction_depth: AtomicUsize::new(0),
        })
    }

    /// Runs one or more statements that produce no rows.
    pub fn execute_batch(&self, sql: &str) -> Result<()> {
        let mut remaining = sql;
        while !remaining.trim().is_empty() {
            let (statement, consumed) = ffi::prepare(&self.handle, remaining)?;
            let prepared = Statement {
                inner: statement,
                connection: std::marker::PhantomData,
            };

            // Statements in a batch can still touch rows (INSERT), so
            // they are stepped to completion like execute does.
            prepared.run_to_completion()?;

            remaining = &remaining[consumed..];
        }

        Ok(())
    }

    /// Runs one statement with bound parameters, returning the number of
    /// rows it changed.
    pub fn execute(&self, sql: &str, params: &[Value]) -> Result<usize> {
        let statement = self.prepare(sql)?;
        statement.bind(params)?;
        statement.run_to_completion()?;

        Ok(self.changes())
    }

    /// Prepares a single statement for parameterized queries.
    pub fn prepare(&self, sql: &str) -> Result<Statement<'_>> {
        let (statement, _consumed) = ffi::prepare(&self.handle, sql)?;

        Ok(Statement {
            inner: statement,
            connection: std::marker::PhantomData,
        })
    }

    /// Reads the first row of a query through `map`, or `None` when the
    /// query has no rows; mirrors rusqlite's `query_row(...).optional()`.
    pub fn query_row<T>(
        &self,
        sql: &str,
        params: &[Value],
        map: impl FnOnce(&crate::statement::Row<'_>) -> Result<T>,
    ) -> Result<Option<T>> {
        let statement = self.prepare(sql)?;
        statement.query_row(params, map)
    }

    /// The rowid of the most recent successful insert.
    pub fn last_insert_rowid(&self) -> i64 {
        ffi::last_insert_rowid(&self.handle)
    }

    /// The number of rows changed by the most recent statement.
    pub fn changes(&self) -> usize {
        ffi::changes(&self.handle)
    }

    /// Sets how long sqlite waits on locked tables before failing.
    pub fn busy_timeout(&self, milliseconds: usize) -> Result<()> {
        ffi::busy_timeout(&self.handle, milliseconds).map_err(crate::error::Error::from)
    }

    /// Reads a pragma's value as text.
    pub fn pragma(&self, name: &str) -> Result<Option<String>> {
        let sql = format!("PRAGMA {name}");

        self.query_row(&sql, &[], |row| row.get::<String>(0))
    }

    /// Begins a transaction; dropping it without `commit` rolls back.
    pub fn transaction_with_behavior(
        &self,
        behavior: TransactionBehavior,
    ) -> Result<Transaction<'_>> {
        Transaction::begin(self, behavior)
    }

    /// Begins a DEFERRED transaction.
    pub fn transaction(&self) -> Result<Transaction<'_>> {
        self.transaction_with_behavior(TransactionBehavior::Deferred)
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        ffi::close(&mut self.handle);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::params;

    #[test]
    fn inserts_and_reads_back_every_type() {
        let connection = Connection::open_in_memory().expect("memory db opens");

        connection
            .execute_batch(
                "CREATE TABLE probe (
                    id INTEGER PRIMARY KEY,
                    label TEXT,
                    ratio REAL,
                    payload BLOB,
                    note TEXT
                )",
            )
            .expect("table creates");

        let inserted = connection
            .execute(
                "INSERT INTO probe (label, ratio, payload, note) VALUES (?, ?, ?, ?)",
                &params!["ultron", 0.5, vec![1u8, 2, 3], Option::<String>::None],
            )
            .expect("row inserts");
        assert_eq!(inserted, 1);
        assert_eq!(connection.last_insert_rowid(), 1);

        let row = connection
            .query_row(
                "SELECT id, label, ratio, payload, note FROM probe WHERE id = 1",
                &[],
                read_probe,
            )
            .expect("row reads")
            .expect("exactly one row");

        let (id, label, ratio, payload, note) = row;
        assert_eq!((id, label), (1, "ultron".to_string()));
        assert_eq!(ratio, 0.5);
        assert_eq!(payload, vec![1u8, 2, 3]);
        assert_eq!(note, None);
    }

    fn read_probe(
        row: &crate::statement::Row<'_>,
    ) -> Result<(i64, String, f64, Vec<u8>, Option<String>)> {
        let id = row.get::<i64>(0)?;
        let label = row.get::<String>(1)?;
        let ratio = row.get::<f64>(2)?;
        let payload = row.get::<Vec<u8>>(3)?;
        let note = row.get::<Option<String>>(4)?;

        Ok((id, label, ratio, payload, note))
    }

    #[test]
    fn query_row_missing_returns_none() {
        let connection = Connection::open_in_memory().expect("memory db opens");
        connection
            .execute_batch("CREATE TABLE lone (id INTEGER PRIMARY KEY)")
            .expect("table creates");

        let found = connection
            .query_row("SELECT id FROM lone WHERE id = 9", &[], |row| {
                row.get::<i64>(0)
            })
            .expect("query runs");

        assert_eq!(found, None);
    }

    #[test]
    fn batch_runs_multiple_statements() {
        let connection = Connection::open_in_memory().expect("memory db opens");

        let script = "CREATE TABLE steps (id INTEGER PRIMARY KEY);
INSERT INTO steps (id) VALUES (1);
INSERT INTO steps (id) VALUES (2);";

        connection.execute_batch(script).expect("batch runs");

        let count = connection
            .query_row("SELECT COUNT(*) FROM steps", &[], |row| {
                row.get::<i64>(0)
            })
            .expect("count reads");

        assert_eq!(count, Some(2));
    }

    #[test]
    fn pragma_round_trips() {
        let connection = Connection::open_in_memory().expect("memory db opens");

        connection
            .execute_batch("PRAGMA journal_mode = MEMORY")
            .expect("pragma sets");

        let mode = connection.pragma("journal_mode").expect("pragma reads");
        assert_eq!(mode.as_deref(), Some("memory"));
    }

    #[test]
    fn file_database_reopens() {
        let directory = std::env::temp_dir();
        let path = directory.join(format!("ultron-sqlite-{}.db", std::process::id()));

        {
            let connection = Connection::open(&path).expect("file db opens");
            let script = "CREATE TABLE kept (id INTEGER PRIMARY KEY);
INSERT INTO kept (id) VALUES (7)";
            connection.execute_batch(script).expect("seed writes");
        }

        let reopened = Connection::open(&path).expect("file db reopens");
        let found = reopened
            .query_row("SELECT id FROM kept", &[], |row| row.get::<i64>(0))
            .expect("read succeeds");

        assert_eq!(found, Some(7));
        let _ = std::fs::remove_file(&path);
    }
}
