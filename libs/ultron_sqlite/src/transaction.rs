//! Transactions with drop-based rollback and savepoint nesting.

use std::sync::atomic::Ordering;

use crate::connection::Connection;
use crate::error::Result;

/// When a transaction takes its write locks.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TransactionBehavior {
    /// Locks on first write.
    Deferred,
    /// Locks immediately on BEGIN.
    Immediate,
    /// Locks the whole database immediately.
    Exclusive,
}

/// A transaction; dropping without [`Transaction::commit`] rolls back.
///
/// Nested transactions run as savepoints so a rollback only undoes the
/// innermost scope, matching rusqlite's nesting semantics.
pub struct Transaction<'connection> {
    connection: &'connection Connection,
    savepoint: Option<String>,
    finished: bool,
}

impl Transaction<'_> {
    pub(crate) fn begin(
        connection: &Connection,
        behavior: TransactionBehavior,
    ) -> Result<Transaction<'_>> {
        let depth = connection.transaction_depth.fetch_add(1, Ordering::SeqCst);
        let savepoint = if depth == 0 {
            None
        } else {
            Some(format!("ultron_sp_{depth}"))
        };

        let statement = match (&savepoint, behavior) {
            (None, behavior) => begin_sql(behavior),
            (Some(name), _) => format!("SAVEPOINT {name}"),
        };

        let started = connection.execute_batch(&statement);
        if let Err(error) = started {
            connection.transaction_depth.fetch_sub(1, Ordering::SeqCst);
            return Err(error);
        }

        Ok(Transaction {
            connection,
            savepoint,
            finished: false,
        })
    }

    /// Applies the transaction's writes.
    pub fn commit(mut self) -> Result<()> {
        self.complete(false)
    }

    /// Undoes the transaction's writes.
    pub fn rollback(mut self) -> Result<()> {
        self.complete(true)
    }

    /// Runs the matching COMMIT/ROLLBACK (or savepoint release) and
    /// yields this transaction's depth slot exactly once.
    fn complete(&mut self, rollback: bool) -> Result<()> {
        if self.finished {
            return Ok(());
        }
        self.finished = true;
        self.connection.transaction_depth.fetch_sub(1, Ordering::SeqCst);

        let statement = match (&self.savepoint, rollback) {
            (None, false) => "COMMIT".to_string(),
            (None, true) => "ROLLBACK".to_string(),
            (Some(name), false) => format!("RELEASE {name}"),
            (Some(name), true) => format!("ROLLBACK TO {name}; RELEASE {name}"),
        };

        self.connection.execute_batch(&statement)
    }
}

impl Drop for Transaction<'_> {
    fn drop(&mut self) {
        // A rollback failure during unwinding cannot be reported; the
        // writes stay uncommitted and the error is surfaced loudly here.
        if let Err(error) = self.complete(true) {
            eprintln!("ultron_sqlite: transaction rollback failed: {error}");
        }
    }
}

fn begin_sql(behavior: TransactionBehavior) -> String {
    let keyword = match behavior {
        TransactionBehavior::Deferred => "BEGIN DEFERRED",
        TransactionBehavior::Immediate => "BEGIN IMMEDIATE",
        TransactionBehavior::Exclusive => "BEGIN EXCLUSIVE",
    };

    format!("{keyword};")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::connection::Connection;
    use crate::error::Error;
    use sqlite_shim as ffi;

    fn seeded() -> Connection {
        let connection = Connection::open_in_memory().expect("memory db opens");
        connection
            .execute_batch("CREATE TABLE tx_probe (id INTEGER PRIMARY KEY)")
            .expect("table creates");

        connection
    }

    fn count(connection: &Connection) -> i64 {
        connection
            .query_row("SELECT COUNT(*) FROM tx_probe", &[], |row| row.get::<i64>(0))
            .expect("count reads")
            .expect("count always returns a row")
    }

    #[test]
    fn commit_keeps_writes() {
        let connection = seeded();

        {
            let transaction = connection.transaction().expect("begin works");
            connection
                .execute("INSERT INTO tx_probe (id) VALUES (1)", &[])
                .expect("insert works");
            transaction.commit().expect("commit works");
        }

        assert_eq!(count(&connection), 1);
    }

    #[test]
    fn drop_rolls_back_writes() {
        let connection = seeded();

        {
            let _transaction = connection.transaction().expect("begin works");
            connection
                .execute("INSERT INTO tx_probe (id) VALUES (2)", &[])
                .expect("insert works");
        }

        assert_eq!(count(&connection), 0);
    }

    #[test]
    fn rollback_method_rolls_back_writes() {
        let connection = seeded();

        {
            let transaction = connection.transaction().expect("begin works");
            connection
                .execute("INSERT INTO tx_probe (id) VALUES (3)", &[])
                .expect("insert works");
            transaction.rollback().expect("rollback works");
        }

        assert_eq!(count(&connection), 0);
    }

    #[test]
    fn nested_savepoints_scope() {
        let connection = seeded();

        {
            let outer = connection.transaction().expect("outer begins");
            connection
                .execute("INSERT INTO tx_probe (id) VALUES (10)", &[])
                .expect("outer insert works");

            {
                let inner = connection.transaction().expect("inner begins");
                connection
                    .execute("INSERT INTO tx_probe (id) VALUES (20)", &[])
                    .expect("inner insert works");
                inner.rollback().expect("inner rolls back");
            }

            outer.commit().expect("outer commits");
        }

        let ids: Vec<i64> = connection
            .prepare("SELECT id FROM tx_probe ORDER BY id")
            .expect("prepare works")
            .query(&[])
            .expect("query runs")
            .map(|row| row.expect("row reads").get::<i64>(0).expect("integer"))
            .collect();

        assert_eq!(ids, vec![10]);
    }

    #[test]
    fn immediate_transactions_conflict() {
        let path = std::env::temp_dir().join(format!("ultron-lock-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);

        let db_one = Connection::open(&path).expect("first opens");
        let db_two = Connection::open(&path).expect("second opens");
        for database in [&db_one, &db_two] {
            database
                .execute_batch("CREATE TABLE IF NOT EXISTS lock_probe (id INTEGER PRIMARY KEY)")
                .expect("table exists");
            database.busy_timeout(0).expect("no busy wait");
        }

        {
            let lock = db_one
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .expect("first lock takes");

            let conflict = db_two.transaction_with_behavior(TransactionBehavior::Immediate);
            match &conflict {
                Err(Error::Sqlite(error)) if error.code == ffi::sys::SQLITE_BUSY => {}
                _ => panic!(
                    "expected SQLITE_BUSY, got {:?}",
                    conflict.err().map(|error| error.to_string())
                ),
            }

            lock.commit().expect("lock releases");
        }

        let _ = std::fs::remove_file(&path);
    }
}
