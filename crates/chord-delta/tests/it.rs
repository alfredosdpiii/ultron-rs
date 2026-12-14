//! This crate's integration tests as one test binary: each `tests/*.rs` file is a module of it, so the tests link
//! once rather than once per file. A file that re-runs or exits its own test binary (`current_exe`,
//! `process::exit`) stays a test binary of its own in Cargo.toml. `crates/workspace-checks` keeps both lists whole.

#[path = "fixtures.rs"]
mod fixtures;
#[path = "tracker.rs"]
mod tracker;

#[path = "pbt_chord_delta.rs"]
mod pbt_chord_delta;
