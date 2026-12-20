//! Integration tests for `ultron-session-file` linked into a single test binary.
#![allow(
    clippy::disallowed_methods,
    reason = "tests may use the system temp directory"
)]

mod common;

#[path = "fixture.rs"]
mod fixture;
#[path = "pbt_session_file.rs"]
mod pbt_session_file;
#[path = "upstream.rs"]
mod upstream;
