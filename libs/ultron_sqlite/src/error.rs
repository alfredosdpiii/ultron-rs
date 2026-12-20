//! The library error type.

use std::fmt;

use sqlite_shim::SqliteError;

/// Everything that can go wrong in this crate.
#[derive(Debug)]
pub enum Error {
    /// A sqlite call failed.
    Sqlite(SqliteError),
    /// A column was read with an index outside the result set.
    ColumnIndex { index: usize, column_count: usize },
    /// A column's stored type cannot produce the requested Rust type.
    FromSql {
        expected: &'static str,
        found: &'static str,
    },
}

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Sqlite(error) => write!(formatter, "{error}"),
            Error::ColumnIndex { index, column_count } => write!(
                formatter,
                "column index {index} outside a {column_count}-column result"
            ),
            Error::FromSql { expected, found } => {
                write!(formatter, "expected {expected}, found {found}")
            }
        }
    }
}

impl std::error::Error for Error {}

impl From<SqliteError> for Error {
    fn from(error: SqliteError) -> Error {
        Error::Sqlite(error)
    }
}

/// Every fallible operation in this crate reports through this alias.
pub type Result<T> = std::result::Result<T, Error>;
