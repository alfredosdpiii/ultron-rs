#![allow(clippy::disallowed_methods, reason = "tests may use the system temp directory")]
#[path = "support/fake.rs"]
mod fake;

#[path = "backend.rs"]
mod backend;
#[path = "dream.rs"]
mod dream;
#[path = "resolve.rs"]
mod resolve;
