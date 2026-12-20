//! Audited SQLite leaf over the system libsqlite3.
//!
//! Exposes the small C-API subset the ultron stack uses behind safe
//! functions: open/prepare/bind/step/column plus metadata. All unsafe
//! lives in [`sys`] and in the buffer-copy calls inside [`api`].

pub mod api;
pub mod sys;

pub use api::{
    Database, Statement, Step, bind_blob, bind_double, bind_int64, bind_null, bind_parameter_count,
    bind_text, busy_timeout, changes, close, column_blob, column_count, column_double,
    column_int64, column_name, column_text, column_type, exec, finalize, last_insert_rowid,
    libversion, open, prepare, step, SqliteError, SqliteResult, ValueType,
};
