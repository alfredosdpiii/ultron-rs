//! Audited TLS leaf over the system OpenSSL.
//!
//! Exposes client and server contexts, handshakes over a connected
//! socket, and non-blocking-aware reads and writes. All unsafe lives in
//! [`sys`] and [`tls`].

pub mod rsa;
pub mod sys;
pub mod tls;

pub use rsa::sign_rs256_pem;
pub use tls::{
    ErrorKind, TlsContext, TlsError, TlsMode, TlsResult, TlsStream, min_version,
};
