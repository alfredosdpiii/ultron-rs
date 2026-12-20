//! This crate's integration tests as one test binary.

mod common;

#[path = "atomic_files.rs"]
mod atomic_files;
#[path = "command_values.rs"]
mod command_values;
#[path = "durable_model.rs"]
mod durable_model;
#[path = "env.rs"]
mod env;

#[path = "fixture.rs"]
mod fixture;
#[path = "js_values.rs"]
mod js_values;
#[path = "lock.rs"]
mod lock;
#[path = "pbt_config.rs"]
mod pbt_config;

#[path = "ported.rs"]
mod ported;
#[path = "service_keys.rs"]
mod service_keys;
#[path = "settings_keys.rs"]
mod settings_keys;
#[path = "worker_settings.rs"]
mod worker_settings;
