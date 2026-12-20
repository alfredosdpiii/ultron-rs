//! Raw libsqlite3 externs (x86-64 System V ABI).

#![allow(non_camel_case_types)]

use std::ffi::c_void;

pub type c_char = i8;
pub type c_int = i32;
pub type c_uint = u32;

pub const SQLITE_OK: c_int = 0;
pub const SQLITE_BUSY: c_int = 5;
pub const SQLITE_ROW: c_int = 100;
pub const SQLITE_DONE: c_int = 101;

pub const SQLITE_INTEGER: c_int = 1;
pub const SQLITE_FLOAT: c_int = 2;
pub const SQLITE_TEXT: c_int = 3;
pub const SQLITE_BLOB: c_int = 4;
pub const SQLITE_NULL: c_int = 5;

pub const SQLITE_OPEN_READONLY: c_int = 0x00000001;
pub const SQLITE_OPEN_READWRITE: c_int = 0x00000002;
pub const SQLITE_OPEN_CREATE: c_int = 0x00000004;
pub const SQLITE_OPEN_FULLMUTEX: c_int = 0x00010000;



#[cfg_attr(not(feature = "rattle"), link(name = "sqlite3"))]
unsafe extern "C" {
    pub fn sqlite3_libversion() -> *const c_char;

    pub fn sqlite3_open_v2(
        filename: *const c_char,
        db: *mut *mut c_void,
        flags: c_int,
        vfs: *const c_char,
    ) -> c_int;
    pub fn sqlite3_close_v2(db: *mut c_void) -> c_int;

    pub fn sqlite3_exec(
        db: *mut c_void,
        sql: *const c_char,
        callback: *const c_void,
        callback_arg: *mut c_void,
        errmsg: *mut *mut c_char,
    ) -> c_int;

    pub fn sqlite3_prepare_v2(
        db: *mut c_void,
        sql: *const c_char,
        nbyte: c_int,
        stmt: *mut *mut c_void,
        tail: *mut *const c_char,
    ) -> c_int;
    pub fn sqlite3_finalize(stmt: *mut c_void) -> c_int;

    pub fn sqlite3_bind_int64(
        stmt: *mut c_void,
        index: c_int,
        value: i64,
    ) -> c_int;
    pub fn sqlite3_bind_double(
        stmt: *mut c_void,
        index: c_int,
        value: f64,
    ) -> c_int;
    pub fn sqlite3_bind_text(
        stmt: *mut c_void,
        index: c_int,
        value: *const c_char,
        n: c_int,
        destructor: *mut c_void,
    ) -> c_int;
    pub fn sqlite3_bind_blob(
        stmt: *mut c_void,
        index: c_int,
        value: *const c_void,
        n: c_int,
        destructor: *mut c_void,
    ) -> c_int;
    pub fn sqlite3_bind_null(stmt: *mut c_void, index: c_int) -> c_int;
    pub fn sqlite3_bind_parameter_count(stmt: *mut c_void) -> c_int;

    pub fn sqlite3_step(stmt: *mut c_void) -> c_int;

    pub fn sqlite3_column_count(stmt: *mut c_void) -> c_int;
    pub fn sqlite3_column_name(
        stmt: *mut c_void,
        index: c_int,
    ) -> *const c_char;
    pub fn sqlite3_column_type(
        stmt: *mut c_void,
        index: c_int,
    ) -> c_int;
    pub fn sqlite3_column_int64(
        stmt: *mut c_void,
        index: c_int,
    ) -> i64;
    pub fn sqlite3_column_double(
        stmt: *mut c_void,
        index: c_int,
    ) -> f64;
    pub fn sqlite3_column_text(
        stmt: *mut c_void,
        index: c_int,
    ) -> *const u8;
    pub fn sqlite3_column_blob(
        stmt: *mut c_void,
        index: c_int,
    ) -> *const c_void;
    pub fn sqlite3_column_bytes(
        stmt: *mut c_void,
        index: c_int,
    ) -> c_int;

    pub fn sqlite3_errmsg(db: *mut c_void) -> *const c_char;
    pub fn sqlite3_extended_errcode(db: *mut c_void) -> c_int;

    pub fn sqlite3_last_insert_rowid(db: *mut c_void) -> i64;
    pub fn sqlite3_changes(db: *mut c_void) -> c_int;

    pub fn sqlite3_busy_timeout(db: *mut c_void, ms: c_int) -> c_int;

    pub fn sqlite3_free(ptr: *mut c_void);
}
