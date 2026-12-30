use super::protocol::{MachineError, MachineLeaseId, MachineWatchEvent, WatchId};
use roam_core::machine::ProtectedPaths;
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::UNIX_EPOCH;

#[derive(Clone, Debug, PartialEq, Eq)]
struct FileStamp {
    len: u64,
    mtime_nanos: u128,
}

struct OwnedWatch {
    lease_id: MachineLeaseId,
    path: PathBuf,
    snapshot: BTreeMap<String, FileStamp>,
}

/// Manages lease-owned directory/file watches that are automatically torn down when a lease revokes.
#[derive(Clone, Default)]
pub struct WatchManager {
    next_id: Arc<AtomicU64>,
    watches: Arc<Mutex<HashMap<WatchId, OwnedWatch>>>,
}

impl WatchManager {
    pub fn new() -> Self {
        Self {
            next_id: Arc::new(AtomicU64::new(1)),
            watches: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub fn register(
        &self,
        lease_id: &MachineLeaseId,
        path: PathBuf,
        protected: &ProtectedPaths,
    ) -> Result<WatchId, MachineError> {
        let snapshot = capture_snapshot(&path, protected);
        let id = WatchId(self.next_id.fetch_add(1, Ordering::Relaxed));
        if let Ok(mut map) = self.watches.lock() {
            map.insert(
                id,
                OwnedWatch {
                    lease_id: lease_id.clone(),
                    path,
                    snapshot,
                },
            );
        }
        Ok(id)
    }

    pub fn poll(
        &self,
        lease_id: &MachineLeaseId,
        watch_id: WatchId,
        protected: &ProtectedPaths,
    ) -> Result<Vec<MachineWatchEvent>, MachineError> {
        let mut map = self.watches.lock().map_err(|_| MachineError::Io {
            message: "watch lock poisoned".to_owned(),
        })?;
        let watch = map.get_mut(&watch_id).ok_or_else(|| MachineError::NotFound {
            message: format!("watch {} not found", watch_id.0),
        })?;
        if &watch.lease_id != lease_id {
            return Err(MachineError::InvalidLease {
                lease_id: lease_id.0.clone(),
            });
        }
        let fresh = capture_snapshot(&watch.path, protected);
        let events = diff_snapshots(&watch.snapshot, &fresh);
        watch.snapshot = fresh;
        Ok(events)
    }

    pub fn close(&self, lease_id: &MachineLeaseId, watch_id: WatchId) -> Result<bool, MachineError> {
        let mut map = self.watches.lock().map_err(|_| MachineError::Io {
            message: "watch lock poisoned".to_owned(),
        })?;
        let Some(watch) = map.get(&watch_id) else {
            return Ok(false);
        };
        if &watch.lease_id != lease_id {
            return Err(MachineError::InvalidLease {
                lease_id: lease_id.0.clone(),
            });
        }
        Ok(map.remove(&watch_id).is_some())
    }

    pub fn revoke_lease(&self, lease_id: &MachineLeaseId) -> usize {
        let Ok(mut map) = self.watches.lock() else {
            return 0;
        };
        let before = map.len();
        map.retain(|_, w| &w.lease_id != lease_id);
        before - map.len()
    }

    pub fn active_count(&self, lease_id: &MachineLeaseId) -> usize {
        self.watches
            .lock()
            .ok()
            .map_or(0, |map| map.values().filter(|w| &w.lease_id == lease_id).count())
    }
}

fn capture_snapshot(root: &Path, protected: &ProtectedPaths) -> BTreeMap<String, FileStamp> {
    let mut snap = BTreeMap::new();
    if root.is_file() {
        if !protected.is_protected(root)
            && let Some(stamp) = file_stamp(root)
        {
            snap.insert(root.to_string_lossy().into_owned(), stamp);
        }
        return snap;
    }
    let Ok(entries) = fs::read_dir(root) else {
        return snap;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if protected.is_protected(&path) {
            continue;
        }
        if let Some(stamp) = file_stamp(&path) {
            let name = entry.file_name().to_string_lossy().into_owned();
            snap.insert(name, stamp);
        }
    }
    snap
}

fn file_stamp(path: &Path) -> Option<FileStamp> {
    let meta = fs::metadata(path).ok()?;
    let mtime_nanos = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_nanos());
    Some(FileStamp {
        len: meta.len(),
        mtime_nanos,
    })
}

fn diff_snapshots(prev: &BTreeMap<String, FileStamp>, next: &BTreeMap<String, FileStamp>) -> Vec<MachineWatchEvent> {
    let mut events = Vec::new();
    for (name, stamp) in next {
        match prev.get(name) {
            None => events.push(MachineWatchEvent {
                path: name.clone(),
                kind: "created".to_owned(),
            }),
            Some(old) if old != stamp => events.push(MachineWatchEvent {
                path: name.clone(),
                kind: "modified".to_owned(),
            }),
            _ => {}
        }
    }
    for name in prev.keys() {
        if !next.contains_key(name) {
            events.push(MachineWatchEvent {
                path: name.clone(),
                kind: "removed".to_owned(),
            });
        }
    }
    events
}
