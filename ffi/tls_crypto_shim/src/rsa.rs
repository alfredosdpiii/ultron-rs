//! Safe RSASSA-PKCS1-v1_5 SHA-256 signing over OpenSSL `EVP_DigestSign*`.

use std::ffi::{c_int, c_void};
use std::ptr;

use crate::sys;
use crate::tls::{ErrorKind, TlsError, TlsResult};

struct BioGuard(*mut c_void);

impl Drop for BioGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: pointer came from BIO_new_mem_buf and is owned uniquely here.
            unsafe {
                sys::BIO_free(self.0);
            }
        }
    }
}

struct EvpPkeyGuard(*mut c_void);

impl Drop for EvpPkeyGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: pointer came from PEM_read_bio_PrivateKey and is owned uniquely here.
            unsafe {
                sys::EVP_PKEY_free(self.0);
            }
        }
    }
}

struct EvpMdCtxGuard(*mut c_void);

impl Drop for EvpMdCtxGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: pointer came from EVP_MD_CTX_new and is owned uniquely here.
            unsafe {
                sys::EVP_MD_CTX_free(self.0);
            }
        }
    }
}

fn crypto_error(fallback: &str) -> TlsError {
    // SAFETY: OpenSSL thread-local error queue is safe to query on any thread.
    let code = unsafe { sys::ERR_get_error() };
    if code == 0 {
        return TlsError {
            kind: ErrorKind::System,
            detail: fallback.to_string(),
        };
    }

    let mut buffer = [0u8; sys::ERR_TEXT_SIZE];
    // SAFETY: buffer is writable for ERR_TEXT_SIZE bytes and OpenSSL NUL-terminates it.
    unsafe {
        sys::ERR_error_string_n(code, buffer.as_mut_ptr().cast(), buffer.len());
    }
    let nul_pos = buffer.iter().position(|&byte| byte == 0).unwrap_or(buffer.len());
    let detail = String::from_utf8_lossy(&buffer[..nul_pos]).into_owned();
    TlsError {
        kind: ErrorKind::System,
        detail,
    }
}

/// Signs `message` using RSASSA-PKCS1-v1_5 with SHA-256 and a PEM-encoded PKCS#1 or PKCS#8
/// private key.
pub fn sign_rs256_pem(pem: &str, message: &[u8]) -> TlsResult<Vec<u8>> {
    let pem_len = c_int::try_from(pem.len()).map_err(|_| TlsError {
        kind: ErrorKind::System,
        detail: "PEM key exceeds maximum BIO length".to_string(),
    })?;

    // SAFETY: clears thread-local OpenSSL errors before this operation.
    unsafe { sys::ERR_clear_error() };

    // SAFETY: `pem` remains alive until `bio` is dropped at the end of this function.
    let bio_ptr = unsafe { sys::BIO_new_mem_buf(pem.as_ptr().cast(), pem_len) };
    if bio_ptr.is_null() {
        return Err(crypto_error("BIO_new_mem_buf returned null"));
    }
    let bio = BioGuard(bio_ptr);

    // SAFETY: `bio` is a valid read-only memory BIO; null callback/userdata disable prompts.
    let pkey_ptr = unsafe {
        sys::PEM_read_bio_PrivateKey(bio.0, ptr::null_mut(), ptr::null(), ptr::null_mut())
    };
    if pkey_ptr.is_null() {
        return Err(crypto_error("PEM_read_bio_PrivateKey failed"));
    }
    let pkey = EvpPkeyGuard(pkey_ptr);

    // SAFETY: allocates a fresh EVP_MD_CTX.
    let ctx_ptr = unsafe { sys::EVP_MD_CTX_new() };
    if ctx_ptr.is_null() {
        return Err(crypto_error("EVP_MD_CTX_new returned null"));
    }
    let ctx = EvpMdCtxGuard(ctx_ptr);

    // SAFETY: `ctx` and `pkey` are valid; `EVP_sha256()` returns a static OpenSSL descriptor.
    let init_ok = unsafe {
        sys::EVP_DigestSignInit(
            ctx.0,
            ptr::null_mut(),
            sys::EVP_sha256(),
            ptr::null_mut(),
            pkey.0,
        )
    };
    if init_ok != 1 {
        return Err(crypto_error("EVP_DigestSignInit failed"));
    }

    // SAFETY: `message` is readable for `message.len()` bytes.
    let update_ok =
        unsafe { sys::EVP_DigestSignUpdate(ctx.0, message.as_ptr().cast(), message.len()) };
    if update_ok != 1 {
        return Err(crypto_error("EVP_DigestSignUpdate failed"));
    }

    let mut sig_len: usize = 0;
    // SAFETY: passing null `sigret` queries the required signature buffer size.
    let size_ok = unsafe { sys::EVP_DigestSignFinal(ctx.0, ptr::null_mut(), &mut sig_len) };
    if size_ok != 1 || sig_len == 0 {
        return Err(crypto_error("EVP_DigestSignFinal size query failed"));
    }

    let mut signature = vec![0u8; sig_len];
    // SAFETY: `signature` has capacity and length `sig_len` bytes.
    let final_ok =
        unsafe { sys::EVP_DigestSignFinal(ctx.0, signature.as_mut_ptr(), &mut sig_len) };
    if final_ok != 1 {
        return Err(crypto_error("EVP_DigestSignFinal failed"));
    }

    signature.truncate(sig_len);
    Ok(signature)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_invalid_pem() {
        let error = sign_rs256_pem("not a pem key", b"hello").unwrap_err();
        assert_eq!(error.kind, ErrorKind::System);
        assert!(!error.detail.is_empty());
    }
}
