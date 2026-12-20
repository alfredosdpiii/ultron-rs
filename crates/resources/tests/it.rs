//! Integration tests for `ultron-resources` as a single test binary.
#![allow(
    clippy::disallowed_methods,
    reason = "tests may use the system temp directory"
)]

mod common;

#[path = "keep_going.rs"]
mod keep_going;
#[path = "model_notes.rs"]
mod model_notes;
#[path = "pbt_resources.rs"]
mod pbt_resources;
#[path = "persona.rs"]
mod persona;
#[path = "runtime_guide_contracts.rs"]
mod runtime_guide_contracts;
#[path = "skill_ignores.rs"]
mod skill_ignores;
#[path = "typescript_parity.rs"]
mod typescript_parity;
