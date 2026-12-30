//! Session worker lifecycle state machine, per-session lease fencing, and deterministic policy engine.

pub mod machine;
pub mod state;

pub use machine::{SessionWorkerMachine, WorkerEffect, WorkerEvent};
pub use state::{FenceError, FenceStamp, SessionAccess, WorkerLease, WorkerLifecycleState, WorkerPolicy};
