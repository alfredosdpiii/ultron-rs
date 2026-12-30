//! Purely in-memory ephemeral event channels with FIFO ordering, `bound_at` gating, and bounded backpressure.

pub mod bus;

pub use bus::{
    BackpressurePolicy, EventBus, EventBusLimits, EventDeliveryStats, EventError, EventFrame, EventSubscriptionHandle,
    SubscriberQueueStats,
};
