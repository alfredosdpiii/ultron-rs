//! Integration tests for `ultron-host` as one test binary.
#![allow(clippy::disallowed_methods, reason = "tests may use the system temp directory")]

#[path = "../../sandbox/tests/backends_support/mod.rs"]
mod backends_support;
mod common;

mod after_cell;
mod base_env;
mod bash_notes;
mod cell;
mod fixture;

mod guard_stats;
mod journal;
mod js_parity;
mod loki;
mod loki_features;

mod loki_project_python;
mod loki_timeout;
mod pbt_image_signatures;
mod protected_paths;
mod sandbox_launch_env;

mod sandbox_no_base_env;
mod sandbox_refusal;
mod sandboxed;
mod sandboxed_backends;
mod secrets;

mod shared_jobs;
mod shell;
mod view_image;
