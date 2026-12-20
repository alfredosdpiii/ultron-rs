//! Safe SQLite access for the ultron stack.
//!
//! Mirrors the rusqlite surface the repo actually uses: connections with
//! pragmas and batches, prepared statements with positional parameters,
//! typed column reads, `query_row` with an optional-extension shape, and
//! transactions with DEFERRED/IMMEDIATE/EXCLUSIVE behavior (nested ones
//! through savepoints). Every unsafe detail stays behind [`sqlite_shim`].

pub mod connection;
pub mod error;
pub mod statement;
pub mod transaction;
pub mod value;

pub use connection::Connection;
pub use error::Error;
pub use statement::{Rows, Statement};
pub use transaction::{Transaction, TransactionBehavior};
pub use value::{FromSql, Value};

/// Builds a parameter list for [`Statement::query`] and friends.
///
/// `let names = stmt.query_row(&params![id, "ultron"], |row| row.get(0));`
#[macro_export]
macro_rules! params {
    () => {
        Vec::<$crate::Value>::new()
    };
    ($($value:expr),+ $(,)?) => {
        vec![$($crate::Value::from($value)),+]
    };
}
