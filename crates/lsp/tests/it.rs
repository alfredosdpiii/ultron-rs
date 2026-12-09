//! This crate's integration tests as one test binary: each `tests/*.rs` file is a module of it.
#![allow(clippy::disallowed_methods, reason = "tests may use the system temp directory")]

#[path = "diagnostics.rs"]
mod diagnostics;
