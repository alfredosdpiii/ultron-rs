//! This crate's integration tests as one test binary: each `tests/*.rs` file is a module of it, so the tests link
//! once rather than once per file.

mod support;

#[path = "radius_relay.rs"]
mod radius_relay;
