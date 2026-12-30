//! Purely in-memory ephemeral presence registry with monotonic TTL expiry, per-link teardown cleanup, and fanout.

pub mod registry;

pub use registry::{
    PresenceChange, PresenceClearReason, PresenceEntry, PresenceError, PresenceFrame, PresenceKey, PresenceLimits,
    PresenceRegistry, PresenceStats, PresenceUpdate,
};
