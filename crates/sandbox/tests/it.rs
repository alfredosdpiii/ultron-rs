//! Integration tests for `ultron-sandbox` linked as one test binary.

#![allow(
    clippy::disallowed_methods,
    reason = "tests may use the system temp directory"
)]

mod backends_support;
mod common;

#[path = "escape.rs"]
mod escape;
#[path = "fixtures.rs"]
mod fixtures;
#[path = "launch_env.rs"]
mod launch_env;
#[path = "pbt_sandbox.rs"]
mod pbt_sandbox;
#[path = "refusal.rs"]
mod refusal;
#[path = "settings.rs"]
mod settings;
