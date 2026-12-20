//! Settings, credentials, project trust and agent paths for the Rust product.
//!
//! Every file this crate reads or writes (`settings.json`, `auth.json`,
//! `models-store.json`, `trust.json`) keeps the byte format the TypeScript
//! product writes (`JSON.stringify(value, null, 2)`) and takes the same
//! `proper-lockfile` directory locks, so both implementations can share one
//! agent directory.

#![forbid(unsafe_code)]

pub mod auth;
pub mod browser;
pub mod env;
pub mod git;
pub mod json;

pub mod keys;
pub mod lock;
pub mod models_store;
pub mod paths;
/// Profile snapshot and restore with manifest verification.
pub mod profile_backup;

pub mod providers;
pub mod radius;
pub mod settings;
pub mod trust;

/// The product version: the workspace's Cargo version.
pub fn version() -> &'static str {
    option_env!("CARGO_PKG_VERSION").unwrap_or("1.0.2")
}
