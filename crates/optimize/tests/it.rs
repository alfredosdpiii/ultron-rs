//! The optimize crate's tests: one binary, one module per file.
#![allow(clippy::disallowed_methods, reason = "tests may use the system temp directory")]

#[path = "autoreview.rs"]
mod autoreview;
#[path = "judge.rs"]
mod judge;
#[path = "memory.rs"]
mod memory;
#[path = "store.rs"]
mod store;
