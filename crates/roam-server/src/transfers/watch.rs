//! Live directory watch broadcast hub so connected viewers observe finalized uploads without refreshing.

use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::sync::broadcast;

const MAX_RETAINED_EVENTS: usize = 256;
const BROADCAST_CAPACITY: usize = 128;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DirectoryWatchNotice {
    pub machine_id: String,
    pub dir: String,
    pub path: String,
    pub name: String,
    pub kind: String,
    pub size: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DirectoryWatchEvent {
    pub seq: u64,
    pub machine_id: String,
    pub dir: String,
    pub path: String,
    pub name: String,
    pub kind: String,
    pub size: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    pub timestamp_ms: u64,
}

#[derive(Clone)]
pub struct DirectoryWatchHub {
    next_seq: Arc<AtomicU64>,
    history: Arc<RwLock<VecDeque<DirectoryWatchEvent>>>,
    tx: broadcast::Sender<DirectoryWatchEvent>,
}

impl Default for DirectoryWatchHub {
    fn default() -> Self {
        Self::new()
    }
}

impl DirectoryWatchHub {
    pub fn new() -> Self {
        let (tx, _) = broadcast::channel(BROADCAST_CAPACITY);
        Self {
            next_seq: Arc::new(AtomicU64::new(1)),
            history: Arc::new(RwLock::new(VecDeque::with_capacity(MAX_RETAINED_EVENTS))),
            tx,
        }
    }

    pub fn publish(&self, notice: DirectoryWatchNotice) -> DirectoryWatchEvent {
        let seq = self.next_seq.fetch_add(1, Ordering::SeqCst);
        let timestamp_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .ok()
            .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX));
        let event = DirectoryWatchEvent {
            seq,
            machine_id: notice.machine_id,
            dir: notice.dir,
            path: notice.path,
            name: notice.name,
            kind: notice.kind,
            size: notice.size,
            sha256: notice.sha256,
            timestamp_ms,
        };
        if let Ok(mut guard) = self.history.write() {
            if guard.len() >= MAX_RETAINED_EVENTS {
                guard.pop_front();
            }
            guard.push_back(event.clone());
        }
        // Zero active subscribers is normal when no browser viewer is connected.
        drop(self.tx.send(event.clone()));
        event
    }

    pub fn latest_seq(&self) -> u64 {
        self.next_seq.load(Ordering::SeqCst).saturating_sub(1)
    }

    pub fn events_since(&self, since_seq: u64, dir_filter: Option<&str>) -> Vec<DirectoryWatchEvent> {
        let Ok(guard) = self.history.read() else {
            return Vec::new();
        };
        let normalized_dir = dir_filter.map(|d| d.trim().trim_matches('/'));
        guard
            .iter()
            .filter(|ev| ev.seq > since_seq)
            .filter(|ev| normalized_dir.is_none_or(|d| ev.dir == d))
            .cloned()
            .collect()
    }

    pub fn subscribe(&self) -> broadcast::Receiver<DirectoryWatchEvent> {
        self.tx.subscribe()
    }
}
