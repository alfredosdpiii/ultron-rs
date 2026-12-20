//! Raw OpenSSL externs (x86-64 System V ABI).

#![allow(non_camel_case_types)]

use std::ffi::c_char;
use std::ffi::c_int;
use std::ffi::c_long;
use std::ffi::c_ulong;
use std::ffi::c_void;

pub const SSL_ERROR_NONE: c_int = 0;
pub const SSL_ERROR_SSL: c_int = 1;
pub const SSL_ERROR_WANT_READ: c_int = 2;
pub const SSL_ERROR_WANT_WRITE: c_int = 3;
pub const SSL_ERROR_SYSCALL: c_int = 5;
pub const SSL_ERROR_ZERO_RETURN: c_int = 6;

pub const SSL_FILETYPE_PEM: c_int = 1;

/// Passed to SSL_CTX_set_verify to request peer certificate checks.
pub const SSL_VERIFY_PEER: c_int = 0x01;

/// X509_V_OK: SSL_get_verify_result on a verified chain.
pub const X509_V_OK: c_long = 0;

/// SSL_CTX_ctrl command behind SSL_CTX_set_min_proto_version.
pub const SSL_CTRL_SET_MIN_PROTO_VERSION: c_int = 123;

pub const TLS1_2_VERSION: c_long = 0x0303;
pub const TLS1_3_VERSION: c_long = 0x0304;

pub const ERR_TEXT_SIZE: usize = 256;

#[cfg_attr(not(feature = "rattle"), link(name = "ssl"))]
unsafe extern "C" {
    pub fn TLS_client_method() -> *const c_void;
    pub fn TLS_server_method() -> *const c_void;

    pub fn SSL_CTX_new(method: *const c_void) -> *mut c_void;
    pub fn SSL_CTX_free(context: *mut c_void);
    pub fn SSL_CTX_ctrl(
        context: *mut c_void,
        command: c_int,
        larg: c_long,
        parg: *mut c_void,
    ) -> c_long;

    pub fn SSL_CTX_use_certificate_chain_file(
        context: *mut c_void,
        file: *const c_char,
    ) -> c_int;
    pub fn SSL_CTX_use_PrivateKey_file(
        context: *mut c_void,
        file: *const c_char,
        file_type: c_int,
    ) -> c_int;

    pub fn SSL_new(context: *mut c_void) -> *mut c_void;
    pub fn SSL_free(ssl: *mut c_void);
    pub fn SSL_set_fd(ssl: *mut c_void, fd: c_int) -> c_int;
    pub fn SSL_connect(ssl: *mut c_void) -> c_int;
    pub fn SSL_accept(ssl: *mut c_void) -> c_int;
    pub fn SSL_read(ssl: *mut c_void, buffer: *mut c_void, length: c_int) -> c_int;
    pub fn SSL_write(ssl: *mut c_void, buffer: *const c_void, length: c_int) -> c_int;
    pub fn SSL_shutdown(ssl: *mut c_void) -> c_int;
    pub fn SSL_get_error(ssl: *const c_void, result: c_int) -> c_int;
    pub fn SSL_version(ssl: *const c_void) -> c_int;
    pub fn SSL_get_verify_result(ssl: *const c_void) -> c_long;

    pub fn SSL_CTX_set_default_verify_paths(context: *mut c_void) -> c_int;
    pub fn SSL_CTX_set_verify(
        context: *mut c_void,
        mode: c_int,
        callback: *const c_void,
    );

    pub fn SSL_pending(ssl: *const c_void) -> c_int;
}

#[cfg_attr(not(feature = "rattle"), link(name = "crypto"))]
unsafe extern "C" {
    pub fn ERR_get_error() -> c_ulong;
    pub fn ERR_clear_error();
    pub fn ERR_error_string_n(error: c_ulong, buffer: *mut c_char, length: usize);

    pub fn BIO_new_mem_buf(buf: *const c_void, len: c_int) -> *mut c_void;
    pub fn BIO_free(bio: *mut c_void) -> c_int;

    pub fn PEM_read_bio_PrivateKey(
        bio: *mut c_void,
        out_key: *mut *mut c_void,
        callback: *const c_void,
        userdata: *mut c_void,
    ) -> *mut c_void;
    pub fn EVP_PKEY_free(pkey: *mut c_void);

    pub fn EVP_MD_CTX_new() -> *mut c_void;
    pub fn EVP_MD_CTX_free(ctx: *mut c_void);
    pub fn EVP_sha256() -> *const c_void;

    pub fn EVP_DigestSignInit(
        ctx: *mut c_void,
        pctx: *mut *mut c_void,
        md: *const c_void,
        engine: *mut c_void,
        pkey: *mut c_void,
    ) -> c_int;
    pub fn EVP_DigestSignUpdate(
        ctx: *mut c_void,
        data: *const c_void,
        count: usize,
    ) -> c_int;
    pub fn EVP_DigestSignFinal(
        ctx: *mut c_void,
        sigret: *mut u8,
        siglen: *mut usize,
    ) -> c_int;
}
