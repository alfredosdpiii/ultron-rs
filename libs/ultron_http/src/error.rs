//! Error type shared across the HTTP modules.

use std::io;

/// Broad failure categories.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ErrorKind {
    /// Socket or TLS transport trouble.
    Io,
    /// The peer spoke something that is not HTTP/1.1.
    Protocol,
    /// A response exceeded the configured size ceiling.
    TooLarge,
}

/// Every failure carries a human-readable detail.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HttpError {
    pub kind: ErrorKind,
    pub detail: String,
}

impl HttpError {
    pub fn io(source: impl Into<String>) -> HttpError {
        HttpError {
            kind: ErrorKind::Io,
            detail: source.into(),
        }
    }

    pub fn protocol(detail: impl Into<String>) -> HttpError {
        HttpError {
            kind: ErrorKind::Protocol,
            detail: detail.into(),
        }
    }

    pub fn too_large(limit: usize) -> HttpError {
        HttpError {
            kind: ErrorKind::TooLarge,
            detail: format!("response exceeded the {limit} byte ceiling"),
        }
    }
}

impl From<io::Error> for HttpError {
    fn from(source: io::Error) -> HttpError {
        HttpError::io(source.to_string())
    }
}

impl std::fmt::Display for HttpError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
        let name = match self.kind {
            ErrorKind::Io => "io",
            ErrorKind::Protocol => "protocol",
            ErrorKind::TooLarge => "too large",
        };

        write!(formatter, "http {name}: {}", self.detail)
    }
}

pub type HttpResult<T> = Result<T, HttpError>;
