//! The usage crate's tests, one binary.
#![allow(clippy::disallowed_methods, reason = "tests may use the system temp directory")]

mod common;
#[path = "durable_records.rs"]
mod durable_records;
#[path = "memory_recall.rs"]
mod memory_recall;
