//! Port of `kernel-pool.ts`: bounds live REPL kernels (lanes) per worker. Idle kernels are evicted
//! by TTL or to make room, never while a cell runs (an unreleased lease) or while a holder pins
//! the lane; with a snapshot path, state is saved first and a failed snapshot keeps the kernel.
//!
//! Synchronous: the pool lives behind the host's mutex, so admission is serialized by construction.

use std::collections::BTreeMap;

use ultron_json::{JsonEncode, JsonMap, JsonValue};

type CreateKernel<'a, K> = Box<dyn FnOnce() -> Result<K, String> + 'a>;

/// The part of a kernel the pool needs. `snapshot` returns the names it could not save, or an error.
pub trait PoolableKernel {
    fn snapshot(&mut self, path: &str) -> Result<Vec<String>, String>;
    fn shutdown(&mut self);
}

/// Real kernel integration: its snapshot is the host-signed one of [`kernel::Kernel::snapshot`],
/// and a call that fails refuses eviction.
impl PoolableKernel for kernel::Kernel {
    fn snapshot(&mut self, path: &str) -> Result<Vec<String>, String> {
        let reply = kernel::Kernel::snapshot(self, Some(std::path::Path::new(path)))
            .map_err(|error| error.to_string())?;
        snapshot_outcome(&reply.to_json())
    }

    fn shutdown(&mut self) {
        kernel::Kernel::shutdown(self);
    }
}

/// Where a lane's snapshot goes before eviction; `None` evicts without one.
pub type SnapshotPath = Box<dyn Fn(&str) -> Option<String> + Send>;

pub struct KernelPoolOptions<K> {
    pub create: Box<dyn FnMut(&str) -> K + Send>,
    pub max_live: usize,
    pub idle_ttl_ms: f64,
    pub max_pinned: Option<usize>,
    pub snapshot_path: Option<SnapshotPath>,
    pub now: Box<dyn Fn() -> f64 + Send>,
}

struct Entry<K> {
    kernel: K,
    running: usize,
    last_used: f64,
}

/// A lease: `release` it (via [`KernelPool::release`]) when the cell ends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Lease {
    id: u64,
}

const MAX_EVICTION_RECORDS: usize = 256;

/// Extracts the pool's snapshot outcome from a `KernelExecutionResult` JSON object:
/// the skipped names, or why it failed.
pub fn snapshot_outcome(reply: &JsonValue) -> Result<Vec<String>, String> {
    if reply.get("status").and_then(JsonValue::as_str) == Some("error") {
        let message = reply
            .get("error")
            .and_then(|err| err.get("evalue"))
            .and_then(JsonValue::as_str)
            .unwrap_or("snapshot failed");
        return Err(message.to_string());
    }

    let Some(skipped) = reply
        .get("snapshot")
        .and_then(|snap| snap.get("skipped"))
        .and_then(JsonValue::as_array)
    else {
        return Err("snapshot returned no report".into());
    };

    Ok(skipped
        .iter()
        .filter_map(|item| item.as_str().map(String::from))
        .collect())
}

pub fn capacity_error(live: usize, max: usize) -> String {
    format!("RLM kernel capacity exhausted: {live}/{max} kernels are running or pinned")
}

fn base_eviction_record(lane: &str, reason: &str, at: JsonValue, evicted: bool) -> JsonMap {
    let mut record = JsonMap::new();
    record.insert("lane".into(), JsonValue::from(lane));
    record.insert("reason".into(), JsonValue::from(reason));
    record.insert("at".into(), at);
    record.insert("evicted".into(), JsonValue::from(evicted));
    record.insert("restorable".into(), JsonValue::from("none"));
    record.insert("nonRestorable".into(), JsonValue::Array(Vec::new()));
    record
}

fn refusal_record(lane: &str, reason: &str, at: JsonValue, refused: &str) -> JsonValue {
    let mut record = JsonMap::new();
    record.insert("lane".into(), JsonValue::from(lane));
    record.insert("reason".into(), JsonValue::from(reason));
    record.insert("at".into(), at);
    record.insert("evicted".into(), JsonValue::from(false));
    record.insert("refused".into(), JsonValue::from(refused));
    record.insert("restorable".into(), JsonValue::from("none"));
    record.insert("nonRestorable".into(), JsonValue::Array(Vec::new()));
    JsonValue::Object(record)
}

pub struct KernelPool<K: PoolableKernel> {
    entries: Vec<(String, Entry<K>)>,
    pins: BTreeMap<String, Vec<String>>,
    leases: BTreeMap<u64, String>,
    next_lease: u64,
    records: Vec<JsonValue>,
    closed: bool,
    options: KernelPoolOptions<K>,
    max_pinned: usize,
}

impl<K: PoolableKernel> KernelPool<K> {
    pub fn new(options: KernelPoolOptions<K>) -> Result<Self, String> {
        if options.max_live < 1 {
            return Err("maxLive must be a positive integer".into());
        }
        if !options.idle_ttl_ms.is_finite() || options.idle_ttl_ms < 0.0 {
            return Err("idleTtlMs must be a nonnegative number".into());
        }

        let max_pinned = options.max_pinned.unwrap_or(options.max_live);
        if max_pinned > options.max_live {
            return Err("maxPinned must be an integer between 0 and maxLive".into());
        }

        Ok(Self {
            entries: Vec::new(),
            pins: BTreeMap::new(),
            leases: BTreeMap::new(),
            next_lease: 0,
            records: Vec::new(),
            closed: false,
            options,
            max_pinned,
        })
    }

    fn entry(&mut self, lane: &str) -> Option<&mut Entry<K>> {
        self.entries
            .iter_mut()
            .find(|(name, _)| name == lane)
            .map(|(_, entry)| entry)
    }

    /// Lease a lane's kernel, creating it (and evicting idle lanes to make room) when needed.
    pub fn acquire(&mut self, lane: &str) -> Result<Lease, String> {
        self.acquire_inner(lane, None)
    }

    /// [`KernelPool::acquire`] whose new kernel comes from `create` (which may fail: nothing is
    /// admitted then) instead of the pool's own factory.
    pub fn acquire_with(
        &mut self,
        lane: &str,
        create: impl FnOnce() -> Result<K, String>,
    ) -> Result<Lease, String> {
        self.acquire_inner(lane, Some(Box::new(create)))
    }

    fn acquire_inner(
        &mut self,
        lane: &str,
        create: Option<CreateKernel<'_, K>>,
    ) -> Result<Lease, String> {
        if self.closed {
            return Err("RLM kernel pool is closed".into());
        }

        if self.entry(lane).is_none() {
            self.admit_lane(lane, create)?;
        }

        let now = (self.options.now)();
        let entry = self.entry(lane).expect("admitted above");
        entry.running += 1;
        entry.last_used = now;

        self.next_lease += 1;
        self.leases.insert(self.next_lease, lane.to_string());
        Ok(Lease {
            id: self.next_lease,
        })
    }

    fn admit_lane(
        &mut self,
        lane: &str,
        create: Option<CreateKernel<'_, K>>,
    ) -> Result<(), String> {
        while self.entries.len() >= self.options.max_live {
            let Some(victim) = self.victims().into_iter().next() else {
                return Err(capacity_error(self.entries.len(), self.options.max_live));
            };
            let record = self.evict(&victim, "capacity");
            if record.get("evicted").and_then(JsonValue::as_bool) != Some(true) {
                return Err(capacity_error(self.entries.len(), self.options.max_live));
            }
        }

        let kernel = match create {
            Some(create_fn) => create_fn()?,
            None => (self.options.create)(lane),
        };
        let last_used = (self.options.now)();
        self.entries.push((
            lane.to_string(),
            Entry {
                kernel,
                running: 0,
                last_used,
            },
        ));
        Ok(())
    }

    pub fn kernel(&mut self, lease: Lease) -> Option<&mut K> {
        let lane = self.leases.get(&lease.id)?.clone();
        self.entry(&lane).map(|entry| &mut entry.kernel)
    }

    /// End a lease; releasing twice is a no-op.
    pub fn release(&mut self, lease: Lease) {
        let Some(lane) = self.leases.remove(&lease.id) else {
            return;
        };
        let now = (self.options.now)();
        if let Some(entry) = self.entry(&lane) {
            entry.running -= 1;
            entry.last_used = now;
        }
    }

    /// Idle, unpinned lanes, least recently used first.
    fn victims(&self) -> Vec<String> {
        let mut idle: Vec<&(String, Entry<K>)> = self
            .entries
            .iter()
            .filter(|(lane, entry)| entry.running == 0 && !self.is_pinned(lane))
            .collect();
        idle.sort_by(|lhs, rhs| lhs.1.last_used.total_cmp(&rhs.1.last_used));
        idle.into_iter().map(|(lane, _)| lane.clone()).collect()
    }

    fn is_pinned(&self, lane: &str) -> bool {
        self.pins
            .get(lane)
            .is_some_and(|holders| !holders.is_empty())
    }

    /// The lane's live kernel without leasing it.
    pub fn live(&mut self, lane: &str) -> Option<&mut K> {
        self.entry(lane).map(|entry| &mut entry.kernel)
    }

    pub fn pin(&mut self, lane: &str, holder: &str) -> Result<(), String> {
        if holder.is_empty() {
            return Err("pin holder must be nonempty".into());
        }

        let pinned = self.pins.len();
        let holders = self.pins.entry(lane.to_string()).or_default();
        if holders.is_empty() && pinned >= self.max_pinned {
            self.pins.retain(|_, items| !items.is_empty());
            return Err(capacity_error(pinned, self.max_pinned));
        }

        if !holders.iter().any(|existing| existing == holder) {
            holders.push(holder.to_string());
        }
        Ok(())
    }

    pub fn unpin(&mut self, lane: &str, holder: &str) {
        let Some(holders) = self.pins.get_mut(lane) else {
            return;
        };
        holders.retain(|existing| existing != holder);
        if holders.is_empty() {
            self.pins.remove(lane);
        }
    }

    /// Evict one lane (`reason`: idle, capacity, explicit, close). Refusals are recorded too.
    pub fn evict(&mut self, lane: &str, reason: &str) -> JsonValue {
        let at = jsrt::json::number((self.options.now)());
        let Some(index) = self.entries.iter().position(|(name, _)| name == lane) else {
            return self.record(refusal_record(lane, reason, at, "absent"));
        };

        let busy = self.entries[index].1.running > 0;
        if reason != "close" {
            if busy {
                return self.record(refusal_record(lane, reason, at, "running"));
            }
            if self.is_pinned(lane) {
                return self.record(refusal_record(lane, reason, at, "pinned"));
            }
        }

        let path = if busy {
            None
        } else {
            self.options
                .snapshot_path
                .as_ref()
                .and_then(|path_fn| path_fn(lane))
        };

        let mut result = base_eviction_record(lane, reason, at, true);
        if busy {
            result.insert(
                "error".into(),
                JsonValue::from("cell running at close; not snapshotted"),
            );
        }

        if let Some(path) = path
            && !self.try_snapshot_before_evict(index, &path, reason, &mut result)
        {
            return self.record(JsonValue::Object(result));
        }

        let (_, mut entry) = self.entries.remove(index);
        entry.kernel.shutdown();
        self.record(JsonValue::Object(result))
    }

    fn try_snapshot_before_evict(
        &mut self,
        index: usize,
        path: &str,
        reason: &str,
        result: &mut JsonMap,
    ) -> bool {
        result.insert("snapshotPath".into(), JsonValue::from(path));
        match self.entries[index].1.kernel.snapshot(path) {
            Ok(skipped) => {
                let restorable = if skipped.is_empty() {
                    "full"
                } else {
                    "partial"
                };
                result.insert("restorable".into(), JsonValue::from(restorable));
                result.insert("nonRestorable".into(), skipped.to_json());
                true
            }
            Err(error) => {
                result.insert("error".into(), JsonValue::from(error));
                if reason != "close" {
                    result.insert("evicted".into(), JsonValue::from(false));
                    result.insert("refused".into(), JsonValue::from("snapshot-failed"));
                    return false;
                }
                true
            }
        }
    }

    /// Drop a lane's kernel without a snapshot (its lane is closed for good), pins and all;
    /// returns `false` when it had none.
    pub fn discard(&mut self, lane: &str) -> bool {
        self.pins.remove(lane);
        let Some(index) = self.entries.iter().position(|(name, _)| name == lane) else {
            return false;
        };
        let (_, mut entry) = self.entries.remove(index);
        entry.kernel.shutdown();
        true
    }

    /// Evict every idle, unpinned kernel whose idle time reached the TTL.
    pub fn sweep(&mut self) -> Vec<JsonValue> {
        let now = (self.options.now)();
        let ttl = self.options.idle_ttl_ms;
        let expired: Vec<String> = self
            .victims()
            .into_iter()
            .filter(|lane| {
                self.entries
                    .iter()
                    .any(|(name, entry)| name == lane && now - entry.last_used >= ttl)
            })
            .collect();
        expired
            .iter()
            .map(|lane| self.evict(lane, "idle"))
            .collect()
    }

    pub fn stats(&self) -> JsonValue {
        let now = (self.options.now)();
        let lanes: Vec<JsonValue> = self
            .entries
            .iter()
            .map(|(lane, entry)| self.lane_stats(lane, entry, now))
            .collect();

        let mut report = JsonMap::new();
        report.insert("live".into(), JsonValue::from(self.entries.len()));
        report.insert("maxLive".into(), JsonValue::from(self.options.max_live));
        report.insert("lanes".into(), JsonValue::Array(lanes));
        JsonValue::Object(report)
    }

    fn lane_stats(&self, lane: &str, entry: &Entry<K>, now: f64) -> JsonValue {
        let pinned: Vec<JsonValue> = self
            .pins
            .get(lane)
            .map(|holders| holders.iter().cloned().map(JsonValue::from).collect())
            .unwrap_or_default();
        let idle = if entry.running > 0 {
            0.0
        } else {
            now - entry.last_used
        };

        let mut item = JsonMap::new();
        item.insert("lane".into(), JsonValue::from(lane));
        item.insert("running".into(), JsonValue::from(entry.running));
        item.insert("pinnedBy".into(), JsonValue::Array(pinned));
        item.insert("idleMs".into(), jsrt::json::number(idle));
        JsonValue::Object(item)
    }

    /// Eviction history, refusals included, oldest first (bounded).
    pub fn evictions(&self) -> &[JsonValue] {
        &self.records
    }

    fn record(&mut self, record: JsonValue) -> JsonValue {
        self.records.push(record.clone());
        if self.records.len() > MAX_EVICTION_RECORDS {
            self.records.remove(0);
        }
        record
    }

    /// Shut down every kernel, snapshotting idle ones first. Pins do not block close.
    pub fn close(&mut self) {
        self.closed = true;
        let lanes: Vec<String> = self.entries.iter().map(|(name, _)| name.clone()).collect();
        for lane in lanes {
            self.evict(&lane, "close");
        }
    }
}
