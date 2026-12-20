//! Safe wrappers over the raw libsqlite3 externs.

use std::ffi::CString;
use std::fmt;

use crate::sys;

/// The error surface shared by every wrapper: an extended result code
/// plus sqlite's message for it.
#[derive(Clone, Eq, PartialEq)]
pub struct SqliteError {
    pub code: i32,
    pub message: String,
}

impl fmt::Debug for SqliteError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_struct("SqliteError")
            .field("code", &self.code)
            .field("message", &self.message)
            .finish()
    }
}

impl fmt::Display for SqliteError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "sqlite error {}: {}", self.code, self.message)
    }
}

impl std::error::Error for SqliteError {}

pub type SqliteResult<T> = Result<T, SqliteError>;

/// A stored column value's type tag.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ValueType {
    Null,
    Integer,
    Real,
    Text,
    Blob,
}

/// Outcome of one `sqlite3_step`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Step {
    Row,
    Done,
}

/// An owned connection handle.
pub struct Database {
    handle: *mut std::ffi::c_void,
}

// Connections open with SQLITE_OPEN_FULLMUTEX serialize every sqlite3_*
// call inside sqlite itself, so sharing them across threads is safe.
unsafe impl Send for Database {}
unsafe impl Sync for Database {}

impl Database {
    pub(crate) fn raw(&self) -> *mut std::ffi::c_void {
        self.handle
    }

    fn error(&self) -> SqliteError {
        let message = unsafe {
            let text = sys::sqlite3_errmsg(self.handle);
            copy_string(text)
        };

        SqliteError {
            code: unsafe { sys::sqlite3_extended_errcode(self.handle) },
            message: message.unwrap_or_else(|| "unknown sqlite error".into()),
        }
    }
}

/// An owned statement handle.
pub struct Statement {
    handle: *mut std::ffi::c_void,
    owner: *mut std::ffi::c_void,
}

unsafe impl Send for Statement {}
unsafe impl Sync for Statement {}

impl Statement {
    pub(crate) fn raw(&self) -> *mut std::ffi::c_void {
        self.handle
    }
}

/// The linked libsqlite3 version string.
pub fn libversion() -> String {
    // SAFETY: the version pointer belongs to sqlite and is copied before
    // any further call.
    let version = unsafe { copy_string(sys::sqlite3_libversion()) };

    version.expect("version is valid UTF-8")
}

/// Reports the extended error code and message for `database`.
pub fn error_of(database: &Database) -> SqliteError {
    database.error()
}

/// Opens a database file; `":memory:"` opens a private in-memory one.
pub fn open(path: &str) -> SqliteResult<Database> {
    let filename = CString::new(path)
        .map_err(|_| SqliteError { code: 1, message: "path contains NUL".into() })?;
    let flags = sys::SQLITE_OPEN_READWRITE
        | sys::SQLITE_OPEN_CREATE
        | sys::SQLITE_OPEN_FULLMUTEX;

    let mut handle: *mut std::ffi::c_void = std::ptr::null_mut();
    // SAFETY: handle is an out-pointer for the new connection; filename
    // is a NUL-terminated CString alive for the call.
    let result = unsafe {
        sys::sqlite3_open_v2(filename.as_ptr(), &mut handle, flags, std::ptr::null())
    };
    if result != sys::SQLITE_OK {
        let database = Database { handle };
        let error = database.error();

        // SAFETY: the failed connection handle must still be closed; the
        // error variant above copied the message out first.
        unsafe {
            sys::sqlite3_close_v2(handle);
        }
        return Err(error);
    }

    Ok(Database { handle })
}

/// Closes a connection; finalization of leaked statements is deferred by
/// close_v2, so this call itself cannot fail observably. Idempotent.
pub fn close(database: &mut Database) {
    // SAFETY: the handle is owned by the Database value and is taken
    // exactly once; close_v2 on a null handle is a documented no-op.
    let handle = database.handle;
    database.handle = std::ptr::null_mut();
    if !handle.is_null() {
        unsafe {
            sys::sqlite3_close_v2(handle);
        }
    }
}

/// Runs SQL with no result rows; multiple statements are allowed.
pub fn exec(database: &Database, sql: &str) -> SqliteResult<()> {
    let script = CString::new(sql)
        .map_err(|_| SqliteError { code: 1, message: "SQL contains NUL".into() })?;

    let mut errmsg: *mut sys::c_char = std::ptr::null_mut();
    // SAFETY: sqlite3_exec copies the error into an allocation we free
    // below; the callback slots are null because no rows are returned.
    let result = unsafe {
        sys::sqlite3_exec(
            database.raw(),
            script.as_ptr(),
            std::ptr::null(),
            std::ptr::null_mut(),
            &mut errmsg,
        )
    };
    if result != sys::SQLITE_OK {
        // SAFETY: errmsg, when non-null, is an sqlite3_malloc allocation
        // whose ownership transfers to this free call; the message is
        // copied out first.
        let message = unsafe { copy_string(errmsg.cast()) }
            .unwrap_or_else(|| "sqlite exec failed".into());
        unsafe {
            sys::sqlite3_free(errmsg.cast());
        }

        return Err(SqliteError { code: result, message });
    }

    Ok(())
}

/// Prepares the first statement in `sql`; the byte offset of the rest of
/// the script is returned for batch execution.
pub fn prepare(database: &Database, sql: &str) -> SqliteResult<(Statement, usize)> {
    let script = CString::new(sql)
        .map_err(|_| SqliteError { code: 1, message: "SQL contains NUL".into() })?;

    let mut handle: *mut std::ffi::c_void = std::ptr::null_mut();
    let mut tail: *const sys::c_char = std::ptr::null();
    // SAFETY: handle and tail are out-pointers; script outlives the call.
    let result = unsafe {
        sys::sqlite3_prepare_v2(
            database.raw(),
            script.as_ptr(),
            script.as_bytes().len() as i32,
            &mut handle,
            &mut tail,
        )
    };
    if result != sys::SQLITE_OK {
        let error = database.error();
        return Err(SqliteError { code: result, ..error });
    }

    let consumed = tail as usize - script.as_ptr() as usize;

    Ok((Statement { handle, owner: database.raw() }, consumed))
}

/// Releases a prepared statement. Idempotent.
pub fn finalize(statement: &mut Statement) {
    // SAFETY: the handle is owned by the Statement value and is taken
    // exactly once; finalize on a null handle is a harmless no-op.
    let handle = statement.handle;
    statement.handle = std::ptr::null_mut();
    if !handle.is_null() {
        unsafe {
            sys::sqlite3_finalize(handle);
        }
    }
}

/// Number of bind parameters in a statement.
pub fn bind_parameter_count(statement: &Statement) -> usize {
    // SAFETY: a statement handle owned by this value.
    let count = unsafe { sys::sqlite3_bind_parameter_count(statement.raw()) };

    count.max(0) as usize
}

/// Binds an integer; indexes are 1-based like the C API.
pub fn bind_int64(statement: &Statement, index: usize, value: i64) -> SqliteResult<()> {
    // SAFETY: statement handle owned by this value.
    let result = unsafe { sys::sqlite3_bind_int64(statement.raw(), index as i32, value) };
    check(statement, result)
}

/// Binds a float; indexes are 1-based.
pub fn bind_double(statement: &Statement, index: usize, value: f64) -> SqliteResult<()> {
    // SAFETY: statement handle owned by this value.
    let result = unsafe { sys::sqlite3_bind_double(statement.raw(), index as i32, value) };
    check(statement, result)
}

/// Binds UTF-8 text, copied immediately; indexes are 1-based.
pub fn bind_text(statement: &Statement, index: usize, value: &str) -> SqliteResult<()> {
    // SAFETY: the text pointer and length describe the borrowed slice,
    // and SQLITE_TRANSIENT (-1) tells sqlite to copy before returning.
    let result = unsafe {
        sys::sqlite3_bind_text(
            statement.raw(),
            index as i32,
            value.as_ptr().cast(),
            value.len() as i32,
            usize::MAX as *mut std::ffi::c_void,
        )
    };
    check(statement, result)
}

/// Binds a byte blob, copied immediately; indexes are 1-based.
pub fn bind_blob(statement: &Statement, index: usize, value: &[u8]) -> SqliteResult<()> {
    // SAFETY: same transient-copy contract as bind_text; an empty blob is
    // represented by a null pointer with zero length.
    let data = if value.is_empty() {
        std::ptr::null()
    } else {
        value.as_ptr().cast()
    };
    let result = unsafe {
        sys::sqlite3_bind_blob(
            statement.raw(),
            index as i32,
            data,
            value.len() as i32,
            usize::MAX as *mut std::ffi::c_void,
        )
    };
    check(statement, result)
}

/// Binds SQL NULL; indexes are 1-based.
pub fn bind_null(statement: &Statement, index: usize) -> SqliteResult<()> {
    // SAFETY: statement handle owned by this value.
    let result = unsafe { sys::sqlite3_bind_null(statement.raw(), index as i32) };
    check(statement, result)
}

fn check(statement: &Statement, result: i32) -> SqliteResult<()> {
    if result == sys::SQLITE_OK {
        return Ok(());
    }

    let owner = Database {
        handle: statement.owner,
    };
    let error = owner.error();

    Err(SqliteError { code: result, ..error })
}

/// Advances a query; `Row` means a row is available to read.
pub fn step(statement: &Statement) -> SqliteResult<Step> {
    // SAFETY: statement handle owned by this value.
    let result = unsafe { sys::sqlite3_step(statement.raw()) };
    match result {
        sys::SQLITE_ROW => Ok(Step::Row),
        sys::SQLITE_DONE => Ok(Step::Done),
        code => {
            let owner = Database {
                handle: statement.owner,
            };
            let error = owner.error();

            Err(SqliteError { code, ..error })
        }
    }
}

/// Number of result columns.
pub fn column_count(statement: &Statement) -> usize {
    // SAFETY: statement handle owned by this value.
    let count = unsafe { sys::sqlite3_column_count(statement.raw()) };

    count.max(0) as usize
}

/// Name of a result column; missing names report empty strings.
pub fn column_name(statement: &Statement, index: usize) -> String {
    // SAFETY: the returned pointer belongs to the statement and is
    // copied before any further sqlite call.
    let name = unsafe { sys::sqlite3_column_name(statement.raw(), index as i32) };

    unsafe { copy_string(name) }.unwrap_or_default()
}

/// Type tag of the current row's column.
pub fn column_type(statement: &Statement, index: usize) -> ValueType {
    // SAFETY: statement handle owned by this value.
    let tag = unsafe { sys::sqlite3_column_type(statement.raw(), index as i32) };

    match tag {
        sys::SQLITE_INTEGER => ValueType::Integer,
        sys::SQLITE_FLOAT => ValueType::Real,
        sys::SQLITE_TEXT => ValueType::Text,
        sys::SQLITE_BLOB => ValueType::Blob,
        _ => ValueType::Null,
    }
}

/// Reads an integer column; NULL reads as zero like the C API.
pub fn column_int64(statement: &Statement, index: usize) -> i64 {
    // SAFETY: statement handle owned by this value.
    unsafe { sys::sqlite3_column_int64(statement.raw(), index as i32) }
}

/// Reads a float column; NULL reads as zero like the C API.
pub fn column_double(statement: &Statement, index: usize) -> f64 {
    // SAFETY: statement handle owned by this value.
    unsafe { sys::sqlite3_column_double(statement.raw(), index as i32) }
}

/// Copies the current row's text column; NULL reads as `None`.
pub fn column_text(statement: &Statement, index: usize) -> Option<String> {
    // SAFETY: text and its length are read atomically under the
    // statement's serialized mode and copied before any further call.
    let text = unsafe {
        let pointer = sys::sqlite3_column_text(statement.raw(), index as i32);
        let length = sys::sqlite3_column_bytes(statement.raw(), index as i32);
        if pointer.is_null() || length < 0 {
            None
        } else {
            let bytes = std::slice::from_raw_parts(pointer, length as usize);
            Some(String::from_utf8_lossy(bytes).into_owned())
        }
    };

    text
}

/// Copies the current row's blob column; NULL reads as `None`.
pub fn column_blob(statement: &Statement, index: usize) -> Option<Vec<u8>> {
    // SAFETY: blob and its length are read under serialized mode and
    // copied before any further call; a zero-length blob is Some(vec![]).
    let blob = unsafe {
        let pointer = sys::sqlite3_column_blob(statement.raw(), index as i32);
        let length = sys::sqlite3_column_bytes(statement.raw(), index as i32);
        if pointer.is_null() || length < 0 {
            None
        } else {
            let bytes = std::slice::from_raw_parts(pointer.cast(), length as usize);
            Some(bytes.to_vec())
        }
    };

    blob
}

/// The rowid of the most recent insert.
pub fn last_insert_rowid(database: &Database) -> i64 {
    // SAFETY: connection handle owned by this value.
    unsafe { sys::sqlite3_last_insert_rowid(database.raw()) }
}

/// Rows changed by the most recent statement.
pub fn changes(database: &Database) -> usize {
    // SAFETY: connection handle owned by this value.
    let count = unsafe { sys::sqlite3_changes(database.raw()) };

    count.max(0) as usize
}

/// Sets the busy handler timeout in milliseconds.
pub fn busy_timeout(database: &Database, milliseconds: usize) -> SqliteResult<()> {
    // SAFETY: connection handle owned by this value.
    let result = unsafe { sys::sqlite3_busy_timeout(database.raw(), milliseconds as i32) };
    if result != sys::SQLITE_OK {
        let error = database.error();

        return Err(SqliteError { code: result, ..error });
    }

    Ok(())
}

/// Copies a NUL-terminated C string from sqlite-owned memory.
///
/// # Safety
/// The pointer must come from sqlite and stay valid until this call
/// returns; only the copy escapes.
unsafe fn copy_string(pointer: *const sys::c_char) -> Option<String> {
    if pointer.is_null() {
        return None;
    }

    let mut length = 0;
    // SAFETY: caller guaranteed NUL termination within the allocation.
    while unsafe { *pointer.add(length) } != 0 {
        length += 1;
    }

    let bytes = unsafe { std::slice::from_raw_parts(pointer.cast(), length) };

    Some(String::from_utf8_lossy(bytes).into_owned())
}
