//! This crate's integration tests as one test binary: each `tests/*.rs` file is a module of it, so the tests link
//! once rather than once per file. A file that re-runs or exits its own test binary (`current_exe`,
//! `process::exit`) stays a test binary of its own in Cargo.toml. `crates/workspace-checks` keeps both lists whole.
#![allow(clippy::disallowed_methods, reason = "tests may use the system temp directory")]

#[path = "fixture.rs"]
mod fixture;
#[path = "upstream.rs"]
mod upstream;

#[path = "pbt_session_file.rs"]
mod pbt_session_file;
