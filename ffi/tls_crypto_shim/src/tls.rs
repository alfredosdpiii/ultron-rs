//! Safe TLS contexts and streams.

use std::ffi::CString;
use std::io;
use std::os::fd::AsRawFd;

use crate::sys;

/// Which side of a handshake this context performs.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TlsMode {
    Client,
    Server,
}

/// Which protocol floor a context enforces; values are the OpenSSL
/// `TLS1_x_VERSION` constants re-exposed as plain integers.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MinVersion(pub i64);

/// Every failure carries OpenSSL's own description when available.
#[derive(Debug, Eq, PartialEq)]
pub struct TlsError {
    pub kind: ErrorKind,
    pub detail: String,
}

impl TlsError {
    fn new(kind: ErrorKind, detail: impl Into<String>) -> TlsError {
        TlsError {
            kind,
            detail: detail.into(),
        }
    }

    /// Maps a failure onto the closest IO error kind.
    pub fn into_io(self) -> io::Error {
        let kind = match self.kind {
            ErrorKind::WantRead | ErrorKind::WantWrite => io::ErrorKind::WouldBlock,
            ErrorKind::Closed => io::ErrorKind::UnexpectedEof,
            ErrorKind::System => io::ErrorKind::Other,
        };

        io::Error::new(kind, self.detail)
    }
}

/// Broad failure categories reported by the wrappers.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ErrorKind {
    WantRead,
    WantWrite,
    Closed,
    System,
}

pub type TlsResult<T> = Result<T, TlsError>;

/// An SSL context: protocol method, version floor, and optional server
/// certificate material.
pub struct TlsContext {
    handle: *mut std::ffi::c_void,
    verify: bool,
}

impl TlsContext {
    /// Creates a context for `mode` with a protocol version floor.
    pub fn new(mode: TlsMode, floor: MinVersion) -> TlsResult<TlsContext> {
        // SAFETY: the method pointers come from OpenSSL itself.
        let method = match mode {
            TlsMode::Client => unsafe { sys::TLS_client_method() },
            TlsMode::Server => unsafe { sys::TLS_server_method() },
        };

        let handle = unsafe { sys::SSL_CTX_new(method) };
        if handle.is_null() {
            return Err(TlsError::new(
                ErrorKind::System,
                "SSL_CTX_new returned null",
            ));
        }

        let context = TlsContext {
            handle,
            verify: false,
        };
        context.set_min_version(floor)?;

        Ok(context)
    }

    fn set_min_version(&self, floor: MinVersion) -> TlsResult<()> {
        // SAFETY: the context was created successfully above; the ctrl
        // command takes the version as a long with a null pointer arg.
        let result = unsafe {
            sys::SSL_CTX_ctrl(
                self.handle,
                sys::SSL_CTRL_SET_MIN_PROTO_VERSION,
                floor.0,
                std::ptr::null_mut(),
            )
        };
        if result != 1 {
            return Err(TlsError::new(
                ErrorKind::System,
                "setting the minimum protocol version failed",
            ));
        }

        Ok(())
    }

    /// Requires a verified server certificate chain on the client side.
    ///
    /// Trust anchors come from the system default locations, and a
    /// failed verification aborts the handshake.
    pub fn verify_server_certificates(&mut self) -> TlsResult<()> {
        // SAFETY: the context is owned by this value.
        let loaded = unsafe { sys::SSL_CTX_set_default_verify_paths(self.handle) };
        if loaded != 1 {
            return Err(TlsError::new(
                ErrorKind::System,
                "loading system trust anchors failed",
            ));
        }

        // SAFETY: the context is owned by this value and outlives the
        // call; a null callback keeps OpenSSL's default verifier.
        unsafe {
            sys::SSL_CTX_set_verify(self.handle, sys::SSL_VERIFY_PEER, std::ptr::null());
        }
        self.verify = true;

        Ok(())
    }

    /// Loads a PEM certificate chain for a server context.
    pub fn load_certificate_chain(&self, path: &str) -> TlsResult<()> {
        let file = path_to_cstring(path)?;

        // SAFETY: the context is valid and the path is NUL-terminated.
        let result = unsafe {
            sys::SSL_CTX_use_certificate_chain_file(self.handle, file.as_ptr())
        };
        self.check(result, "loading the certificate chain")
    }

    /// Loads a PEM private key for a server context.
    pub fn load_private_key(&self, path: &str) -> TlsResult<()> {
        let file = path_to_cstring(path)?;

        // SAFETY: the context is valid, the path is NUL-terminated, and
        // PEM is the only key format accepted here.
        let result = unsafe {
            sys::SSL_CTX_use_PrivateKey_file(
                self.handle,
                file.as_ptr(),
                sys::SSL_FILETYPE_PEM,
            )
        };
        self.check(result, "loading the private key")
    }

    fn check(&self, result: i32, action: &str) -> TlsResult<()> {
        if result == 1 {
            return Ok(());
        }

        Err(TlsError::new(ErrorKind::System, format!("{action} failed: {}", last_error_text())))
    }
}

impl Drop for TlsContext {
    fn drop(&mut self) {
        // SAFETY: the handle is owned exclusively by this value and is
        // freed exactly once here.
        unsafe {
            sys::SSL_CTX_free(self.handle);
        }
    }
}

// SAFETY: OpenSSL contexts are thread-safe once fully configured; every
// mutating call happens before the value is shared across threads.
unsafe impl Send for TlsContext {}

fn path_to_cstring(path: &str) -> TlsResult<CString> {
    CString::new(path)
        .map_err(|_| TlsError::new(ErrorKind::System, "path contains NUL"))
}

fn last_error_text() -> String {
    let mut text = vec![0i8; sys::ERR_TEXT_SIZE];

    // SAFETY: the buffer is ERR_TEXT_SIZE bytes and outlives the call;
    // error_string_n NUL-terminates within that bound.
    unsafe {
        let mut combined = String::new();
        loop {
            let code = sys::ERR_get_error();
            if code == 0 {
                break;
            }

            sys::ERR_error_string_n(code, text.as_mut_ptr(), text.len());
            let length = text
                .iter()
                .position(|byte| *byte == 0)
                .unwrap_or(text.len());
            let slice: &[u8] = std::slice::from_raw_parts(text.as_ptr().cast(), length);

            if !combined.is_empty() {
                combined.push_str("; ");
            }
            combined.push_str(&String::from_utf8_lossy(slice));
        }
        sys::ERR_clear_error();

        combined
    }
}

/// A TLS session owning the socket it runs over.
///
/// `SSL_set_fd` attaches the descriptor with `BIO_NOCLOSE`, so the
/// session's Drop frees the SSL object and `S`'s own Drop closes the
/// descriptor exactly once.
pub struct TlsStream<S: AsRawFd> {
    handle: *mut std::ffi::c_void,
    /// Held only to keep the descriptor open for the session's
    /// lifetime; nothing reads it.
    #[allow(dead_code)]
    socket: S,
}

impl<S: AsRawFd> TlsStream<S> {
    /// Performs the client handshake over `socket`, taking it over.
    pub fn client_connect(context: &TlsContext, socket: S) -> TlsResult<TlsStream<S>> {
        let ssl = make_ssl(context)?;

        // SAFETY: the descriptor is owned by this stream from here
        // on, outliving the SSL handle that reads it.
        let bound = unsafe { sys::SSL_set_fd(ssl, socket.as_raw_fd()) };
        if bound != 1 {
            free_ssl(ssl);
            return Err(TlsError::new(ErrorKind::System, "SSL_set_fd failed"));
        }

        // SAFETY: the ssl handle is valid and the socket is connected.
        let result = unsafe { sys::SSL_connect(ssl) };
        if result != 1 {
            let error = classify(ssl, result, "TLS handshake");
            free_ssl(ssl);
            return Err(error);
        }

        // With verification requested, a completed handshake still has
        // to be checked: OpenSSL can finish connecting while the chain
        // check failed only at the end.
        if context.verify {
            // SAFETY: the handle is a live session that finished
            // connecting.
            let verdict = unsafe { sys::SSL_get_verify_result(ssl) };
            if verdict != sys::X509_V_OK {
                let error = TlsError::new(
                    ErrorKind::System,
                    format!("certificate verification failed with code {verdict}"),
                );
                free_ssl(ssl);
                return Err(error);
            }
        }

        Ok(TlsStream { handle: ssl, socket })
    }

    /// Performs the server handshake over `socket`, taking it over.
    pub fn server_accept(context: &TlsContext, socket: S) -> TlsResult<TlsStream<S>> {
        let ssl = make_ssl(context)?;

        // SAFETY: the descriptor is owned by this stream from here
        // on, outliving the SSL handle that reads it.
        let bound = unsafe { sys::SSL_set_fd(ssl, socket.as_raw_fd()) };
        if bound != 1 {
            free_ssl(ssl);
            return Err(TlsError::new(ErrorKind::System, "SSL_set_fd failed"));
        }

        // SAFETY: the ssl handle is valid and the socket is connected.
        let result = unsafe { sys::SSL_accept(ssl) };
        if result != 1 {
            let error = classify(ssl, result, "TLS handshake");
            free_ssl(ssl);
            return Err(error);
        }

        Ok(TlsStream { handle: ssl, socket })
    }

    /// Sends the close_notify and awaits the peer's.
    pub fn shutdown(&mut self) -> TlsResult<()> {
        // SAFETY: the handle is owned by this stream.
        let result = unsafe { sys::SSL_shutdown(self.handle) };
        match result {
            1 => Ok(()),
            0 => Ok(()),
            _ => Err(classify(self.handle, result, "TLS shutdown")),
        }
    }

    /// Bytes already decrypted and buffered inside the session.
    pub fn pending(&self) -> usize {
        // SAFETY: the handle is owned by this stream.
        let count = unsafe { sys::SSL_pending(self.handle) };

        count.max(0) as usize
    }

    /// The protocol version actually negotiated, e.g. `0x0304` for
    /// TLS 1.3.
    pub fn version(&self) -> i32 {
        // SAFETY: the handle is owned by this stream.
        let version = unsafe { sys::SSL_version(self.handle) };

        version
    }
}

impl<S: AsRawFd> io::Read for TlsStream<S> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if buffer.is_empty() {
            return Ok(0);
        }

        // SAFETY: the handle is owned by this stream and the slice
        // describes writable memory of the given length.
        let result = unsafe {
            sys::SSL_read(self.handle, buffer.as_mut_ptr().cast(), buffer.len() as i32)
        };
        if result > 0 {
            return Ok(result as usize);
        }

        Err(map_io(self.handle, result, "TLS read"))
    }
}

impl<S: AsRawFd> io::Write for TlsStream<S> {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        if buffer.is_empty() {
            return Ok(0);
        }

        // SAFETY: the handle is owned by this stream and the slice is
        // readable for the given length.
        let result = unsafe {
            sys::SSL_write(self.handle, buffer.as_ptr().cast(), buffer.len() as i32)
        };
        if result > 0 {
            return Ok(result as usize);
        }

        Err(map_io(self.handle, result, "TLS write"))
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl<S: AsRawFd> Drop for TlsStream<S> {
    fn drop(&mut self) {
        // SAFETY: the handle is owned exclusively by this value; the
        // socket field drops after this and closes the descriptor.
        unsafe {
            sys::SSL_free(self.handle);
        }
    }
}

fn make_ssl(context: &TlsContext) -> TlsResult<*mut std::ffi::c_void> {
    // SAFETY: SSL_new only reads the context, which new() validated.
    let ssl = unsafe { sys::SSL_new(context.handle) };
    if ssl.is_null() {
        return Err(TlsError::new(ErrorKind::System, "SSL_new returned null"));
    }

    Ok(ssl)
}

/// Frees a partially set-up session; safe on any SSL_new result that no
/// `TlsStream` owns yet.
fn free_ssl(ssl: *mut std::ffi::c_void) {
    // SAFETY: callers pass single-ownership handles straight from
    // SSL_new that no TlsStream has taken over.
    unsafe {
        sys::SSL_free(ssl);
    }
}

fn classify(ssl: *mut std::ffi::c_void, result: i32, action: &str) -> TlsError {
    // SAFETY: the handle is valid for error inspection.
    let code = unsafe { sys::SSL_get_error(ssl, result) };

    match code {
        sys::SSL_ERROR_WANT_READ => TlsError::new(ErrorKind::WantRead, action),
        sys::SSL_ERROR_WANT_WRITE => TlsError::new(ErrorKind::WantWrite, action),
        sys::SSL_ERROR_ZERO_RETURN => TlsError::new(ErrorKind::Closed, action),
        _ => TlsError::new(
            ErrorKind::System,
            format!("{action} failed: {}", last_error_text()),
        ),
    }
}

fn map_io(ssl: *mut std::ffi::c_void, result: i32, action: &str) -> io::Error {
    classify(ssl, result, action).into_io()
}

/// The highest protocol version this shim is configured to require.
pub const fn min_version() -> MinVersion {
    MinVersion(sys::TLS1_2_VERSION as i64)
}

#[cfg(all(test, not(feature = "rattle")))]
mod tests {
    use super::*;
    use std::io::Read;
    use std::io::Write;
    use std::net::TcpListener;
    use std::net::TcpStream;
    use std::process::Command;

    /// Generates a self-signed pair for the loopback tests; returns None
    /// when the local openssl CLI is unavailable.
    fn generate_pair(dir: &std::path::Path) -> Option<(String, String)> {
        let key = dir.join("key.pem");
        let cert = dir.join("cert.pem");
        let status = Command::new("openssl")
            .args([
                "req",
                "-x509",
                "-newkey",
                "rsa:2048",
                "-nodes",
                "-keyout",
                key.to_str()?,
                "-out",
                cert.to_str()?,
                "-days",
                "1",
                "-subj",
                "/CN=localhost",
            ])
            .output()
            .ok()?;

        if !status.status.success() {
            return None;
        }

        Some((cert.to_string_lossy().into_owned(), key.to_string_lossy().into_owned()))
    }

    fn temp_dir(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("ultron-tls-{name}"));
        std::fs::create_dir_all(&dir).expect("test dir creates");

        dir
    }

    #[test]
    fn contexts_create_with_version_floors() {
        let client = TlsContext::new(TlsMode::Client, MinVersion(sys::TLS1_3_VERSION as i64));
        assert!(client.is_ok());

        let server = TlsContext::new(TlsMode::Server, min_version());
        assert!(server.is_ok());
    }

    #[test]
    fn invalid_version_floor_fails() {
        // Version 0x0001 is not a TLS version; OpenSSL must reject it.
        let outcome = TlsContext::new(TlsMode::Client, MinVersion(0x0001));

        assert!(outcome.is_err());
    }

    #[test]
    fn missing_certificate_files_fail() {
        let context = TlsContext::new(TlsMode::Server, min_version())
            .expect("server context creates");

        let outcome = context.load_certificate_chain("/nonexistent/ultron-cert.pem");
        assert!(outcome.is_err());

        let outcome = context.load_private_key("/nonexistent/ultron-key.pem");
        assert!(outcome.is_err());
    }

    #[test]
    fn handshakes_round_trip_traffic() {
        let dir = temp_dir("loop");
        let Some((cert, key)) = generate_pair(&dir) else {
            eprintln!("skipping: openssl CLI unavailable");
            return;
        };

        let server_ctx = TlsContext::new(TlsMode::Server, min_version())
            .expect("server context creates");
        server_ctx
            .load_certificate_chain(&cert)
            .expect("chain loads");
        server_ctx.load_private_key(&key).expect("key loads");

        let listener = TcpListener::bind("127.0.0.1:0").expect("listener binds");
        let address = listener.local_addr().expect("address reads");

        let server = std::thread::spawn(move || {
            let (socket, _) = listener.accept().expect("client arrives");
            let mut stream = TlsStream::server_accept(&server_ctx, socket)
                .expect("server handshake completes");
            assert_eq!(stream.version(), 0x0304);

            let mut buffer = [0u8; 4];
            stream.read_exact(&mut buffer).expect("request reads");
            assert_eq!(&buffer, b"ping");

            stream.write_all(b"pong").expect("response writes");
            stream.shutdown().expect("shutdown completes");
        });

        let socket = TcpStream::connect(address).expect("server reachable");
        let mut client = TlsStream::client_connect(
            &TlsContext::new(TlsMode::Client, min_version()).expect("client context"),
            socket,
        )
        .expect("client handshake completes");
        assert_eq!(client.version(), 0x0304);

        client.write_all(b"ping").expect("request writes");
        let mut buffer = [0u8; 4];
        client.read_exact(&mut buffer).expect("response reads");
        assert_eq!(&buffer, b"pong");

        client.shutdown().expect("client shutdown");
        server.join().expect("server thread exits");
    }

    #[test]
    fn verification_rejects_self_signed() {
        let dir = temp_dir("verify");
        let Some((cert, key)) = generate_pair(&dir) else {
            eprintln!("skipping: openssl CLI unavailable");
            return;
        };

        let server_ctx = TlsContext::new(TlsMode::Server, min_version())
            .expect("server context creates");
        server_ctx.load_certificate_chain(&cert).expect("chain loads");
        server_ctx.load_private_key(&key).expect("key loads");

        let listener = TcpListener::bind("127.0.0.1:0").expect("listener binds");
        let address = listener.local_addr().expect("address reads");

        let server = std::thread::spawn(move || {
            let (socket, _) = listener.accept().expect("client arrives");
            // A failed client handshake surfaces here as an error; the
            // result is dropped because the client drives the failure.
            let _ = TlsStream::server_accept(&server_ctx, socket);
        });

        let mut client_ctx = TlsContext::new(TlsMode::Client, min_version())
            .expect("client context creates");
        client_ctx.verify_server_certificates().expect("verification sets");

        let socket = TcpStream::connect(address).expect("server reachable");
        let error = match TlsStream::client_connect(&client_ctx, socket) {
            Ok(_) => panic!("self-signed must fail"),
            Err(error) => error,
        };
        assert_eq!(error.kind, ErrorKind::System);
        assert!(
            error.detail.contains("verify") || error.detail.contains("verification"),
            "unexpected detail: {}",
            error.detail
        );

        server.join().expect("server thread exits");
    }
}
