//! This crate's integration tests as one test binary: each `tests/*.rs` file is a module of it, so the tests link
//! once rather than once per file. A file that re-runs or exits its own test binary (`current_exe`,
//! `process::exit`) stays a test binary of its own in Cargo.toml. `crates/workspace-checks` keeps both lists whole.

#[path = "fixture.rs"]
mod fixture;
#[path = "handshake.rs"]
mod handshake;
#[path = "json.rs"]
mod json;
#[path = "ported.rs"]
mod ported;
#[path = "reducer_fixture.rs"]
mod reducer_fixture;

#[path = "pbt_protocol.rs"]
mod pbt_protocol;

#[path = "roam_local.rs"]
mod roam_local;
