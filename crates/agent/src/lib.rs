//! Rust port of Ultron's `packages/agent` loop (`agent-loop.ts`) and `Agent` (`agent.ts`):
//! turns over a streaming function, tool execution, the steering queue, abort, and the emitted
//! [`AgentEvent`] stream.
//!
//! Evidence: `fixtures/generate.mjs` drives the TypeScript `Agent` with the TypeScript faux
//! provider and records every provider call and agent event; `tests/loop.rs` replays the provider
//! events here and compares the agent events.

#![forbid(unsafe_code)]

mod agent;
mod agent_loop;
mod types;

pub use agent::{Agent, AgentControl, AgentOptions, QueueMode};
pub use agent_loop::agent_loop;
pub use types::*;
