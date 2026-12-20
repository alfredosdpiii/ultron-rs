//! Durable task runtime: Ultron's native task journal (`task_store`), the durable scheduler
//! (`scheduler`), and its conversation runtime (`chat`: submissions, inbox, generation, durable
//! REPL cells, compaction, delegated children, swarm state).

#![forbid(unsafe_code)]

#[macro_use]
mod json_macro;

pub mod chat;
pub mod scheduler;
pub mod task_store;
