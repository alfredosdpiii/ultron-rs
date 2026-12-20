//! Core foundation types, message model, options, transcript normalization, overflow/retry
//! classifiers, SSE decoding, proxy environment routing, and HTTP transport seam for the split
//! `ultron-ai` crate family.

#![forbid(unsafe_code)]

pub mod env;
pub mod http;
pub mod json;
pub mod jsutil;
pub mod net;
pub mod options;
pub mod overflow;
pub mod retry;
pub mod sse;
pub mod transcript;
pub mod types;

pub use http::{AbortSignal, Body, HttpRequest, HttpResponse, ReqwestTransport, Transport};
pub use options::{SimpleStreamOptions, StreamOptions, ThinkingBudgets};
pub use types::*;
