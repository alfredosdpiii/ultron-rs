//! In-memory ephemeral pub/sub event bus matching Chord `packages/chord/src/host/events.ts` semantics.
//!
//! Emitted events take the host's next monotonic counter value `n`. Subscriptions record `bound_at`
//! at bind time and receive only events with `n > bound_at`. Nothing is persisted after flush or drain.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::fmt;

/// One transient event frame published on an ephemeral channel.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EventFrame {
    pub channel: String,
    pub seq: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin_link: Option<u64>,
    pub payload: Value,
    pub emitted_at_ms: u64,
}

/// Queue overflow policy applied when a subscriber falls behind.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BackpressurePolicy {
    DropNewest,
    DropOldest,
}

/// Bounds enforced by [`EventBus`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EventBusLimits {
    pub max_queue_per_subscriber: usize,
    pub max_payload_bytes: usize,
    pub max_subscribers_per_channel: usize,
    pub backpressure: BackpressurePolicy,
}

impl Default for EventBusLimits {
    fn default() -> Self {
        Self {
            max_queue_per_subscriber: 256,
            max_payload_bytes: 64 * 1024,
            max_subscribers_per_channel: 1024,
            backpressure: BackpressurePolicy::DropNewest,
        }
    }
}

/// Errors returned by [`EventBus`] operations.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EventError {
    InvalidChannel(String),
    PayloadTooLarge { bytes: usize, max_bytes: usize },
    SubscriberLimitExceeded { channel: String, max_subscribers: usize },
}

impl fmt::Display for EventError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidChannel(msg) => write!(f, "invalid event channel: {msg}"),
            Self::PayloadTooLarge { bytes, max_bytes } => {
                write!(f, "event payload {bytes} bytes exceeds limit {max_bytes}")
            }
            Self::SubscriberLimitExceeded {
                channel,
                max_subscribers,
            } => write!(
                f,
                "event channel '{channel}' reached subscriber limit of {max_subscribers}"
            ),
        }
    }
}

impl std::error::Error for EventError {}

/// Handle identifying one active event subscription and its `bound_at` counter gate.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EventSubscriptionHandle {
    pub subscriber_id: u64,
    pub link_id: u64,
    pub channel: String,
    pub bound_at: u64,
}

/// Per-subscriber queue accounting snapshot.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SubscriberQueueStats {
    pub queued: usize,
    pub delivered: u64,
    pub dropped_backpressure: u64,
    pub bound_at: u64,
}

/// Global delivery and backpressure counters across the bus.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct EventDeliveryStats {
    pub counter: u64,
    pub emitted: u64,
    pub delivered: u64,
    pub dropped_backpressure: u64,
    pub skipped_bound_at: u64,
    pub active_subscriptions: usize,
}

struct PendingEvent {
    n: u64,
    frame: EventFrame,
}

struct SubscriberState {
    link_id: u64,
    channel: String,
    bound_at: u64,
    queue: VecDeque<EventFrame>,
    delivered: u64,
    dropped_backpressure: u64,
}

/// Purely in-memory ephemeral pub/sub event bus with strict per-channel FIFO ordering.
pub struct EventBus {
    limits: EventBusLimits,
    counter: u64,
    next_subscriber_id: u64,
    channel_seqs: HashMap<String, u64>,
    pending_flush: VecDeque<PendingEvent>,
    subscribers: BTreeMap<u64, SubscriberState>,
    channel_index: HashMap<String, Vec<u64>>,
    link_index: HashMap<u64, Vec<u64>>,
    emitted: u64,
    delivered: u64,
    dropped_backpressure: u64,
    skipped_bound_at: u64,
}

impl EventBus {
    pub fn new(limits: EventBusLimits) -> Self {
        Self {
            limits,
            counter: 0,
            next_subscriber_id: 1,
            channel_seqs: HashMap::new(),
            pending_flush: VecDeque::new(),
            subscribers: BTreeMap::new(),
            channel_index: HashMap::new(),
            link_index: HashMap::new(),
            emitted: 0,
            delivered: 0,
            dropped_backpressure: 0,
            skipped_bound_at: 0,
        }
    }

    pub fn limits(&self) -> EventBusLimits {
        self.limits
    }

    /// Current host event counter (`bound_at` watermark for new subscriptions).
    pub fn counter(&self) -> u64 {
        self.counter
    }

    /// Bind a new subscription on `channel` owned by `link_id`.
    ///
    /// The subscription receives only events emitted strictly after `bound_at` (`n > bound_at`),
    /// matching `packages/chord/src/host/events.ts`.
    pub fn subscribe(
        &mut self,
        channel: impl Into<String>,
        link_id: u64,
    ) -> Result<EventSubscriptionHandle, EventError> {
        let channel = channel.into();
        validate_channel(&channel)?;
        let current = self.channel_index.get(&channel).map_or(0, Vec::len);
        if current >= self.limits.max_subscribers_per_channel {
            return Err(EventError::SubscriberLimitExceeded {
                channel,
                max_subscribers: self.limits.max_subscribers_per_channel,
            });
        }
        let subscriber_id = self.next_subscriber_id;
        self.next_subscriber_id += 1;
        let bound_at = self.counter;

        self.subscribers.insert(
            subscriber_id,
            SubscriberState {
                link_id,
                channel: channel.clone(),
                bound_at,
                queue: VecDeque::new(),
                delivered: 0,
                dropped_backpressure: 0,
            },
        );
        self.channel_index
            .entry(channel.clone())
            .or_default()
            .push(subscriber_id);
        self.link_index.entry(link_id).or_default().push(subscriber_id);

        Ok(EventSubscriptionHandle {
            subscriber_id,
            link_id,
            channel,
            bound_at,
        })
    }

    /// Remove one subscription by id.
    pub fn unsubscribe(&mut self, subscriber_id: u64) -> bool {
        let Some(sub) = self.subscribers.remove(&subscriber_id) else {
            return false;
        };
        if let Some(ids) = self.channel_index.get_mut(&sub.channel) {
            ids.retain(|&id| id != subscriber_id);
            if ids.is_empty() {
                self.channel_index.remove(&sub.channel);
            }
        }
        if let Some(ids) = self.link_index.get_mut(&sub.link_id) {
            ids.retain(|&id| id != subscriber_id);
            if ids.is_empty() {
                self.link_index.remove(&sub.link_id);
            }
        }
        true
    }

    /// Remove all subscriptions owned by `link_id` on link teardown.
    pub fn teardown_link(&mut self, link_id: u64) -> usize {
        let Some(ids) = self.link_index.remove(&link_id) else {
            return 0;
        };
        let mut removed = 0;
        for id in ids {
            if let Some(sub) = self.subscribers.remove(&id) {
                removed += 1;
                if let Some(ch_ids) = self.channel_index.get_mut(&sub.channel) {
                    ch_ids.retain(|&x| x != id);
                    if ch_ids.is_empty() {
                        self.channel_index.remove(&sub.channel);
                    }
                }
            }
        }
        removed
    }

    /// Queue an event for the next [`Self::flush`], assigning the next host counter value `n`
    /// and strict per-channel FIFO sequence number.
    pub fn queue_emit(
        &mut self,
        channel: impl Into<String>,
        origin_link: Option<u64>,
        payload: Value,
        emitted_at_ms: u64,
    ) -> Result<EventFrame, EventError> {
        let channel = channel.into();
        validate_channel(&channel)?;
        let encoded_len = serde_json::to_vec(&payload)
            .map_err(|err| EventError::InvalidChannel(err.to_string()))?
            .len();
        if encoded_len > self.limits.max_payload_bytes {
            return Err(EventError::PayloadTooLarge {
                bytes: encoded_len,
                max_bytes: self.limits.max_payload_bytes,
            });
        }

        self.counter += 1;
        let n = self.counter;
        let seq_slot = self.channel_seqs.entry(channel.clone()).or_insert(0);
        *seq_slot += 1;
        let frame = EventFrame {
            channel,
            seq: *seq_slot,
            origin_link,
            payload,
            emitted_at_ms,
        };
        self.emitted += 1;
        self.pending_flush.push_back(PendingEvent {
            n,
            frame: frame.clone(),
        });
        Ok(frame)
    }

    /// Flush all queued events into subscriber queues in strict emit order, then subscription order.
    ///
    /// Returns the list of distinct `link_id`s that received at least one event. Nothing is retained
    /// in the pending list once the flush completes.
    pub fn flush(&mut self) -> Vec<u64> {
        let mut touched_links = Vec::new();
        let max_q = self.limits.max_queue_per_subscriber.max(1);
        let policy = self.limits.backpressure;

        while let Some(pending) = self.pending_flush.pop_front() {
            let Some(sub_ids) = self.channel_index.get(&pending.frame.channel) else {
                continue;
            };
            let sub_ids_copy: Vec<u64> = sub_ids.clone();
            for sub_id in sub_ids_copy {
                let Some(sub) = self.subscribers.get_mut(&sub_id) else {
                    continue;
                };
                if pending.n <= sub.bound_at {
                    self.skipped_bound_at += 1;
                    continue;
                }
                if sub.queue.len() >= max_q {
                    match policy {
                        BackpressurePolicy::DropNewest => {
                            sub.dropped_backpressure += 1;
                            self.dropped_backpressure += 1;
                            continue;
                        }
                        BackpressurePolicy::DropOldest => {
                            let _ = sub.queue.pop_front();
                            sub.dropped_backpressure += 1;
                            self.dropped_backpressure += 1;
                        }
                    }
                }
                sub.queue.push_back(pending.frame.clone());
                sub.delivered += 1;
                self.delivered += 1;
                if !touched_links.contains(&sub.link_id) {
                    touched_links.push(sub.link_id);
                }
            }
        }
        touched_links
    }

    /// Queue and immediately flush one event, returning the emitted frame and touched link IDs.
    pub fn emit(
        &mut self,
        channel: impl Into<String>,
        origin_link: Option<u64>,
        payload: Value,
        emitted_at_ms: u64,
    ) -> Result<(EventFrame, Vec<u64>), EventError> {
        let frame = self.queue_emit(channel, origin_link, payload, emitted_at_ms)?;
        let links = self.flush();
        Ok((frame, links))
    }

    /// Drain all queued frames for one subscription in FIFO order.
    pub fn drain_subscriber(&mut self, subscriber_id: u64) -> Vec<EventFrame> {
        let Some(sub) = self.subscribers.get_mut(&subscriber_id) else {
            return Vec::new();
        };
        sub.queue.drain(..).collect()
    }

    /// Drain up to `max_items` queued frames across every subscription owned by `link_id`.
    pub fn drain_link(&mut self, link_id: u64, max_items: usize) -> Vec<(u64, EventFrame)> {
        let Some(ids) = self.link_index.get(&link_id) else {
            return Vec::new();
        };
        let ids_copy: Vec<u64> = ids.clone();
        let mut out = Vec::new();
        for sub_id in ids_copy {
            if out.len() >= max_items {
                break;
            }
            if let Some(sub) = self.subscribers.get_mut(&sub_id) {
                while out.len() < max_items {
                    let Some(frame) = sub.queue.pop_front() else {
                        break;
                    };
                    out.push((sub_id, frame));
                }
            }
        }
        out
    }

    /// Queue statistics for one subscriber.
    pub fn subscriber_stats(&self, subscriber_id: u64) -> Option<SubscriberQueueStats> {
        self.subscribers.get(&subscriber_id).map(|s| SubscriberQueueStats {
            queued: s.queue.len(),
            delivered: s.delivered,
            dropped_backpressure: s.dropped_backpressure,
            bound_at: s.bound_at,
        })
    }

    /// Global bus counters.
    pub fn stats(&self) -> EventDeliveryStats {
        EventDeliveryStats {
            counter: self.counter,
            emitted: self.emitted,
            delivered: self.delivered,
            dropped_backpressure: self.dropped_backpressure,
            skipped_bound_at: self.skipped_bound_at,
            active_subscriptions: self.subscribers.len(),
        }
    }
}

fn validate_channel(channel: &str) -> Result<(), EventError> {
    if channel.is_empty() || channel.len() > 256 {
        return Err(EventError::InvalidChannel(
            "channel name must be 1..=256 bytes".to_owned(),
        ));
    }
    Ok(())
}
