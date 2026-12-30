//! World change pulses (`pulses.ts`), overtaken-read coalescing (`pulse-reads.ts`), and SQLite pulse watermarks.

pub mod hub;
pub mod store;

pub use hub::{
    MovePulseSource, PulseChanges, PulseEvent, PulseHub, PulseObserver, PulseSubscriptionId, PulsedOutcome,
    PulsedReader, WorkspaceLineChange,
};
pub use store::{PulseError, PulseRecord, PulseStore, PulseWatermark, init_pulses_schema};
