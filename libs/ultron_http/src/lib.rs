//! HTTP/1.1 without external crates: types, codec, SSE, and a
//! blocking client with TLS and proxy support.
//!
//! HTTP/2 and RSA certificate generation move with the Bazel milestone;
//! this crate carries the HTTP/1.1, SSE, proxy, and TLS 1.3 surface
//! the interim Cargo build needs.

pub mod client;
pub mod codec;
pub mod error;
pub mod headers;
pub mod sse;
pub mod types;
pub mod url;

pub use client::{Client, ProxyConfig, SseStream};
pub use error::{ErrorKind, HttpError, HttpResult};
pub use headers::HeaderMap;
pub use sse::{SseEncoder, SseEvent, SseParser};
pub use types::{Method, Request, Response, Status, Version};
pub use url::Url;
