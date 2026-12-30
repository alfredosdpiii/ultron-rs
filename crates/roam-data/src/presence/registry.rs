//! In-memory presence table tracking per-link ownership, monotonic TTL bounds, scope caps, and subscriber fanout.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;
use std::time::Instant;
use tokio::sync::mpsc;

/// Unique key identifying one ephemeral presence cursor owned by a connected link.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct PresenceKey {
    pub scope: String,
    pub link_id: u64,
    pub cursor_id: String,
}

impl PresenceKey {
    pub fn new(scope: impl Into<String>, link_id: u64, cursor_id: impl Into<String>) -> Self {
        Self {
            scope: scope.into(),
            link_id,
            cursor_id: cursor_id.into(),
        }
    }
}

/// Chord §19 reference presence descriptor (`params`, optional `principal`, and `incarnation`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PresenceEntry {
    pub params: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub principal: Option<Value>,
    pub incarnation: String,
}

/// One live ephemeral presence record held in memory until cleared, expired, or torn down on link disconnect.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PresenceFrame {
    pub scope: String,
    pub cursor_id: String,
    pub payload: Value,
    pub ttl_ms: u64,
    pub updated_at_ms: u64,
    pub expires_at_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry: Option<PresenceEntry>,
}

/// Mutation applied to a [`PresenceRegistry`].
#[derive(Clone, Debug, PartialEq)]
pub enum PresenceUpdate {
    Upsert {
        key: PresenceKey,
        payload: Value,
        ttl_ms: u64,
        entry: Option<Box<PresenceEntry>>,
    },
    Clear {
        key: PresenceKey,
    },
}

/// Why a presence cursor was removed from the registry.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum PresenceClearReason {
    Explicit,
    Disconnect,
    Expired,
}

/// Change notification fanned out to subscribers watching a presence scope.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum PresenceChange {
    Upserted {
        link_id: u64,
        frame: Box<PresenceFrame>,
    },
    Cleared {
        key: PresenceKey,
        reason: PresenceClearReason,
    },
}

/// Retention and payload limits enforced by [`PresenceRegistry`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PresenceLimits {
    pub max_entries_per_scope: usize,
    pub max_ttl_ms: u64,
    pub max_payload_bytes: usize,
    pub max_scopes: usize,
}

impl Default for PresenceLimits {
    fn default() -> Self {
        Self {
            max_entries_per_scope: 1024,
            max_ttl_ms: 60_000,
            max_payload_bytes: 16 * 1024,
            max_scopes: 4096,
        }
    }
}

/// Failure returned when a presence update violates validation or retention limits.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PresenceError {
    InvalidKey(String),
    InvalidTtl { ttl_ms: u64, max_ttl_ms: u64 },
    PayloadTooLarge { bytes: usize, max_bytes: usize },
    ScopeCapacityExceeded { scope: String, max_entries: usize },
    ScopeLimitExceeded { max_scopes: usize },
}

impl fmt::Display for PresenceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidKey(msg) => write!(f, "invalid presence key: {msg}"),
            Self::InvalidTtl { ttl_ms, max_ttl_ms } => {
                write!(f, "invalid presence ttl_ms {ttl_ms} (allowed 1..={max_ttl_ms})")
            }
            Self::PayloadTooLarge { bytes, max_bytes } => {
                write!(f, "presence payload {bytes} bytes exceeds limit {max_bytes}")
            }
            Self::ScopeCapacityExceeded { scope, max_entries } => {
                write!(f, "presence scope '{scope}' reached cap of {max_entries} entries")
            }
            Self::ScopeLimitExceeded { max_scopes } => {
                write!(f, "presence registry reached cap of {max_scopes} scopes")
            }
        }
    }
}

impl std::error::Error for PresenceError {}

/// Observability counters for [`PresenceRegistry`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PresenceStats {
    pub live_entries: usize,
    pub live_scopes: usize,
    pub upserts: u64,
    pub explicit_clears: u64,
    pub disconnect_clears: u64,
    pub expired_clears: u64,
    pub dropped_notifications: u64,
}

/// Purely in-memory ephemeral presence registry.
///
/// Holds no durable storage handle; presence updates and teardowns never touch SQLite.
pub struct PresenceRegistry {
    limits: PresenceLimits,
    epoch: Instant,
    entries: BTreeMap<PresenceKey, PresenceFrame>,
    link_index: HashMap<u64, BTreeSet<(String, String)>>,
    scope_counts: HashMap<String, usize>,
    subscribers: HashMap<String, HashMap<u64, mpsc::Sender<PresenceChange>>>,
    upserts: u64,
    explicit_clears: u64,
    disconnect_clears: u64,
    expired_clears: u64,
    dropped_notifications: u64,
}

impl PresenceRegistry {
    pub fn new(limits: PresenceLimits) -> Self {
        Self {
            limits,
            epoch: Instant::now(),
            entries: BTreeMap::new(),
            link_index: HashMap::new(),
            scope_counts: HashMap::new(),
            subscribers: HashMap::new(),
            upserts: 0,
            explicit_clears: 0,
            disconnect_clears: 0,
            expired_clears: 0,
            dropped_notifications: 0,
        }
    }

    pub fn limits(&self) -> PresenceLimits {
        self.limits
    }

    /// Monotonic milliseconds elapsed since this registry was created.
    pub fn monotonic_now_ms(&self) -> u64 {
        u64::try_from(self.epoch.elapsed().as_millis()).unwrap_or(u64::MAX)
    }

    /// Apply an upsert or explicit clear at monotonic timestamp `now_ms`.
    pub fn apply(&mut self, update: PresenceUpdate, now_ms: u64) -> Result<Option<PresenceChange>, PresenceError> {
        match update {
            PresenceUpdate::Upsert {
                key,
                payload,
                ttl_ms,
                entry,
            } => self.upsert(key, payload, ttl_ms, entry.map(|e| *e), now_ms).map(Some),
            PresenceUpdate::Clear { key } => Ok(self.clear(&key)),
        }
    }

    /// Upsert one cursor owned by `key.link_id`, sweeping expired entries in the same scope first.
    pub fn upsert(
        &mut self,
        key: PresenceKey,
        payload: Value,
        ttl_ms: u64,
        entry: Option<PresenceEntry>,
        now_ms: u64,
    ) -> Result<PresenceChange, PresenceError> {
        validate_key(&key)?;
        if ttl_ms == 0 || ttl_ms > self.limits.max_ttl_ms {
            return Err(PresenceError::InvalidTtl {
                ttl_ms,
                max_ttl_ms: self.limits.max_ttl_ms,
            });
        }
        let encoded_len = serde_json::to_vec(&payload)
            .map_err(|err| PresenceError::InvalidKey(err.to_string()))?
            .len();
        if encoded_len > self.limits.max_payload_bytes {
            return Err(PresenceError::PayloadTooLarge {
                bytes: encoded_len,
                max_bytes: self.limits.max_payload_bytes,
            });
        }

        // Reclaim expired slots in this scope before enforcing scope capacity caps.
        self.sweep_scope_expired(&key.scope, now_ms);

        let is_existing = self.entries.contains_key(&key);
        if !is_existing {
            let current_scope_count = self.scope_counts.get(&key.scope).copied().unwrap_or(0);
            if current_scope_count == 0 && self.scope_counts.len() >= self.limits.max_scopes {
                return Err(PresenceError::ScopeLimitExceeded {
                    max_scopes: self.limits.max_scopes,
                });
            }
            if current_scope_count >= self.limits.max_entries_per_scope {
                return Err(PresenceError::ScopeCapacityExceeded {
                    scope: key.scope,
                    max_entries: self.limits.max_entries_per_scope,
                });
            }
        }

        let frame = PresenceFrame {
            scope: key.scope.clone(),
            cursor_id: key.cursor_id.clone(),
            payload,
            ttl_ms,
            updated_at_ms: now_ms,
            expires_at_ms: now_ms.saturating_add(ttl_ms),
            entry,
        };

        let link_id = key.link_id;
        let scope = key.scope.clone();
        if self.entries.insert(key.clone(), frame.clone()).is_none() {
            *self.scope_counts.entry(scope.clone()).or_insert(0) += 1;
            self.link_index
                .entry(link_id)
                .or_default()
                .insert((scope.clone(), key.cursor_id));
        }
        self.upserts += 1;

        let change = PresenceChange::Upserted {
            link_id,
            frame: Box::new(frame),
        };
        self.fanout(&scope, &change);
        Ok(change)
    }

    /// Explicitly clear a single cursor if present.
    pub fn clear(&mut self, key: &PresenceKey) -> Option<PresenceChange> {
        self.entries.remove(key)?;
        self.detach_index(key);
        self.explicit_clears += 1;
        let change = PresenceChange::Cleared {
            key: key.clone(),
            reason: PresenceClearReason::Explicit,
        };
        self.fanout(&key.scope, &change);
        Some(change)
    }

    /// Atomically remove every presence cursor and subscription owned by `link_id` on disconnect.
    pub fn teardown_link(&mut self, link_id: u64) -> Vec<PresenceChange> {
        for subs in self.subscribers.values_mut() {
            subs.remove(&link_id);
        }
        self.subscribers.retain(|_, subs| !subs.is_empty());

        let Some(owned) = self.link_index.remove(&link_id) else {
            return Vec::new();
        };

        let mut changes = Vec::with_capacity(owned.len());
        for (scope, cursor_id) in owned {
            let key = PresenceKey {
                scope: scope.clone(),
                link_id,
                cursor_id,
            };
            if self.entries.remove(&key).is_some() {
                self.decrement_scope_count(&scope);
                self.disconnect_clears += 1;
                let change = PresenceChange::Cleared {
                    key,
                    reason: PresenceClearReason::Disconnect,
                };
                self.fanout(&scope, &change);
                changes.push(change);
            }
        }
        changes
    }

    /// Remove every entry whose `expires_at_ms <= now_ms` and fan out expirations to subscribers.
    pub fn sweep_expired(&mut self, now_ms: u64) -> Vec<PresenceChange> {
        let expired: Vec<PresenceKey> = self
            .entries
            .iter()
            .filter(|(_, frame)| frame.expires_at_ms <= now_ms)
            .map(|(key, _)| key.clone())
            .collect();
        self.remove_expired_keys(expired)
    }

    fn sweep_scope_expired(&mut self, scope: &str, now_ms: u64) -> Vec<PresenceChange> {
        let expired: Vec<PresenceKey> = self
            .entries
            .iter()
            .filter(|(key, frame)| key.scope == scope && frame.expires_at_ms <= now_ms)
            .map(|(key, _)| key.clone())
            .collect();
        self.remove_expired_keys(expired)
    }

    fn remove_expired_keys(&mut self, expired: Vec<PresenceKey>) -> Vec<PresenceChange> {
        let mut changes = Vec::with_capacity(expired.len());
        for key in expired {
            if self.entries.remove(&key).is_some() {
                self.detach_index(&key);
                self.expired_clears += 1;
                let change = PresenceChange::Cleared {
                    key: key.clone(),
                    reason: PresenceClearReason::Expired,
                };
                self.fanout(&key.scope, &change);
                changes.push(change);
            }
        }
        changes
    }

    /// Subscribe `link_id` to live changes on `scope` with a bounded channel capacity.
    pub fn subscribe(
        &mut self,
        scope: impl Into<String>,
        link_id: u64,
        queue_cap: usize,
    ) -> mpsc::Receiver<PresenceChange> {
        let (tx, rx) = mpsc::channel(queue_cap.max(1));
        self.subscribers.entry(scope.into()).or_default().insert(link_id, tx);
        rx
    }

    /// Unsubscribe `link_id` from `scope`.
    pub fn unsubscribe(&mut self, scope: &str, link_id: u64) {
        if let Some(subs) = self.subscribers.get_mut(scope) {
            subs.remove(&link_id);
            if subs.is_empty() {
                self.subscribers.remove(scope);
            }
        }
    }

    /// Return all live (non-expired at `now_ms`) presence frames in `scope` in deterministic key order.
    pub fn snapshot_scope(&self, scope: &str, now_ms: u64) -> Vec<PresenceFrame> {
        self.entries
            .iter()
            .filter(|(key, frame)| key.scope == scope && frame.expires_at_ms > now_ms)
            .map(|(_, frame)| frame.clone())
            .collect()
    }

    /// Return all live entries across a scope as `(link_id, PresenceFrame)` pairs in deterministic order.
    pub fn snapshot_scope_with_links(&self, scope: &str, now_ms: u64) -> Vec<(u64, PresenceFrame)> {
        self.entries
            .iter()
            .filter(|(key, frame)| key.scope == scope && frame.expires_at_ms > now_ms)
            .map(|(key, frame)| (key.link_id, frame.clone()))
            .collect()
    }

    /// Return Chord §19 [`PresenceEntry`] items currently live in `scope`.
    pub fn references_snapshot(&self, scope: &str, now_ms: u64) -> Vec<PresenceEntry> {
        self.entries
            .iter()
            .filter(|(key, frame)| key.scope == scope && frame.expires_at_ms > now_ms)
            .filter_map(|(_, frame)| frame.entry.clone())
            .collect()
    }

    /// Number of cursors currently owned by `link_id` (including not-yet-swept entries).
    pub fn link_cursor_count(&self, link_id: u64) -> usize {
        self.link_index.get(&link_id).map_or(0, BTreeSet::len)
    }

    /// Number of entries currently stored in `scope`.
    pub fn scope_len(&self, scope: &str) -> usize {
        self.scope_counts.get(scope).copied().unwrap_or(0)
    }

    /// Total number of entries stored across all scopes.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn stats(&self) -> PresenceStats {
        PresenceStats {
            live_entries: self.entries.len(),
            live_scopes: self.scope_counts.len(),
            upserts: self.upserts,
            explicit_clears: self.explicit_clears,
            disconnect_clears: self.disconnect_clears,
            expired_clears: self.expired_clears,
            dropped_notifications: self.dropped_notifications,
        }
    }

    fn detach_index(&mut self, key: &PresenceKey) {
        self.decrement_scope_count(&key.scope);
        if let Some(owned) = self.link_index.get_mut(&key.link_id) {
            owned.remove(&(key.scope.clone(), key.cursor_id.clone()));
            if owned.is_empty() {
                self.link_index.remove(&key.link_id);
            }
        }
    }

    fn decrement_scope_count(&mut self, scope: &str) {
        if let Some(count) = self.scope_counts.get_mut(scope) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                self.scope_counts.remove(scope);
            }
        }
    }

    fn fanout(&mut self, scope: &str, change: &PresenceChange) {
        let Some(subs) = self.subscribers.get_mut(scope) else {
            return;
        };
        let mut closed = Vec::new();
        for (&link_id, tx) in subs.iter() {
            match tx.try_send(change.clone()) {
                Ok(()) => {}
                Err(mpsc::error::TrySendError::Full(_)) => {
                    self.dropped_notifications += 1;
                }
                Err(mpsc::error::TrySendError::Closed(_)) => {
                    closed.push(link_id);
                }
            }
        }
        for link_id in closed {
            subs.remove(&link_id);
        }
        if subs.is_empty() {
            self.subscribers.remove(scope);
        }
    }
}

fn validate_key(key: &PresenceKey) -> Result<(), PresenceError> {
    if key.scope.is_empty() || key.scope.len() > 256 {
        return Err(PresenceError::InvalidKey("scope must be 1..=256 bytes".to_owned()));
    }
    if key.cursor_id.is_empty() || key.cursor_id.len() > 256 {
        return Err(PresenceError::InvalidKey("cursor_id must be 1..=256 bytes".to_owned()));
    }
    Ok(())
}
