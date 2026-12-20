//! A root's REPL lanes: named kernels, each running one cell at a time on a thread of its own, so a
//! cell that outlives its tool call never blocks the turn.
//!
//! - A root opens more lanes ([`Lanes::open`], or `rlm.lane.open` from a cell); each has its own
//!   Python state.
//! - [`Lanes::run`] returns when the cell ends, when its tool-call budget passes
//!   ([`CellOutcome::Running`]: the caller then [`Lanes::detach`]es or [`Lanes::cancel`]s it), or
//!   as soon as the cell parks on a host-side wait (`rlm.collect` / `rlm.merge` waiting on
//!   children): such a cell is detached at once, so the wait happens in the host, not in the turn.
//! - A detached cell's end is pushed to the [`CellEnd`] channel (no polling).
//! - A busy lane never refuses the `rlm` tool ([`Lanes::start_routed`]): the next cell runs in a
//!   side lane of it (`<lane>-side-<n>`, its own kernel, host requests answered as the lane's), the
//!   busy cell is detached (its end arrives as the lane's [`CellEnd`]), and the cell's result
//!   starts with a note naming the busy cell and how to stop it (`rlm.cancel(id)`). A cell being
//!   cancelled is waited for instead; once the lane is free its idle side lanes close.
//! - Cancelling a cell first aborts its host waits (a parked `rlm.collect` raises in Python and the
//!   cell ends with its kernel and variables intact); only a cell still running after the grace
//!   period has its kernel killed (its Python state is lost and the lane's next cell starts a fresh
//!   kernel).
//! - Live kernels are bounded by a [`KernelPool`]: a cell leases its lane's kernel, an idle
//!   unpinned kernel is snapshotted and evicted to make room (or after its idle TTL), and the
//!   lane's next cell starts a kernel that restores that snapshot. When every live kernel is
//!   running or pinned, opening or running another lane is refused with the pool's capacity error.
//!   `rlm.pool` reports it.

pub mod kernel_pool;
pub mod lane_names;

use std::collections::{BTreeMap, HashMap};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use jsrt::sync;
use kernel::{ExecutionResult, HostHandler, Kernel, Signal};
use ultron_json::{JsonEncode, JsonMap, JsonValue};

use crate::kernel_pool::{KernelPool, KernelPoolOptions, Lease, PoolableKernel};

/// Creates a lane's kernel (not yet started) for a lane name.
pub type LaneFactory = Arc<dyn Fn(&str) -> Result<Kernel, String> + Send + Sync>;

/// Called with `true` when a request starts waiting host-side on children and `false` when that
/// wait ends: how a lane learns its cell is parked.
pub type Park = Arc<dyn Fn(bool) + Send + Sync>;

/// Makes the handler for one cell's host requests other than the lane API: `signal` is aborted when
/// the cell ends or is cancelled, and the handler calls `park(true)` / `park(false)` around a
/// host-side wait.
pub type LaneHandlers = Arc<dyn Fn(&str, Signal, Park) -> Arc<dyn HostHandler> + Send + Sync>;

pub struct LanesOptions {
    pub create: LaneFactory,
    pub handlers: LaneHandlers,
    /// Most lanes open at once (the root's "main" included).
    pub max_lanes: usize,
    /// How long a cancelled cell may take to end after its host waits are aborted before its kernel
    /// is killed.
    pub cancel_grace: Duration,
    /// Bounds on live kernels; `None` means every open lane keeps its kernel up to `max_lanes`.
    pub pool: Option<PoolLimits>,
}

/// Where a lane's snapshot goes before its kernel is evicted (the lane kernel's own snapshot path,
/// so the next kernel restores it at startup); `None` evicts without one.
pub type SnapshotPathFn = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;

/// The session's kernel pool (`createUltronRlmTool`: `maxLive` 16, `maxPinned` half of it, 30 min
/// idle TTL).
#[derive(Clone)]
pub struct PoolLimits {
    pub max_live: usize,
    pub max_pinned: Option<usize>,
    pub idle_ttl: Duration,
    pub snapshot_path: Option<SnapshotPathFn>,
    /// The pool's clock in milliseconds since the epoch (none: the system clock), for idle times.
    pub now: Option<Arc<dyn Fn() -> f64 + Send + Sync>>,
}

/// How often the session sweeps idle kernels (`setInterval(() => kernels.sweep(), 60_000)`).
pub const IDLE_SWEEP_INTERVAL: Duration = Duration::from_secs(60);

const DEFAULT_IDLE_TTL_SECS: u64 = 30 * 60;
const CANCEL_WAIT_SLACK_SECS: u64 = 15;
const KILL_AWAIT_SECS: u64 = 10;
const MAX_WAIT_GRACE_MS: u64 = 250;

impl PoolLimits {
    /// The TS defaults for `max_live` kernels: half of them pinnable, a 30 minute idle TTL.
    pub fn new(max_live: usize, snapshot_path: Option<SnapshotPathFn>) -> Self {
        Self {
            max_live,
            max_pinned: Some(max_live / 2),
            idle_ttl: Duration::from_secs(DEFAULT_IDLE_TTL_SECS),
            snapshot_path,
            now: None,
        }
    }
}

/// A lane's kernel in the pool. A kernel that never started has nothing to save: its eviction
/// leaves the lane's snapshot as it is (writing one would overwrite restored state with empty).
struct LaneKernel(Arc<Kernel>);

impl PoolableKernel for LaneKernel {
    fn snapshot(&mut self, path: &str) -> Result<Vec<String>, String> {
        if self.0.pid().is_none() {
            return Ok(Vec::new());
        }
        let reply = self
            .0
            .snapshot(Some(std::path::Path::new(path)))
            .map_err(|error| error.to_string())?;
        crate::kernel_pool::snapshot_outcome(&reply.to_json())
    }

    fn shutdown(&mut self) {
        self.0.shutdown();
    }
}

/// How [`Lanes::run`] returned.
#[derive(Debug, Clone, PartialEq)]
pub enum CellOutcome {
    /// The cell ended within its budget (or its kernel failed: the error text).
    Done(Result<ExecutionResult, String>),
    /// The cell still runs. `parked`: it waits on the host and was detached already; otherwise its
    /// budget passed and the caller decides ([`Lanes::detach`] or [`Lanes::cancel`]).
    Running { cell: String, parked: bool },
}

/// A detached cell ended.
#[derive(Debug, Clone, PartialEq)]
pub struct CellEnd {
    pub cell: String,
    pub lane: String,
    pub outcome: Result<ExecutionResult, String>,
}

struct Cell {
    lane: String,
    /// The lane kernel running this cell, used to send an in-band interrupt before killing it.
    kernel: Arc<Kernel>,
    /// The lane kernel's lease, released when the cell ends.
    lease: Option<Lease>,
    /// Aborted when the cell ends or is cancelled: ends its host waits.
    waits: Signal,
    /// Aborted to kill the kernel when a cancelled cell does not end.
    kill: Signal,
    parked: usize,
    detached: bool,
    cancelled: bool,
    /// A caller is in [`Lanes::wait`] for this cell, and how many [`Lanes::cancel`]s are: the last
    /// of them to see the cell's outcome removes its record.
    waiting: bool,
    cancellers: usize,
    started: Instant,
    outcome: Option<Result<ExecutionResult, String>>,
}

struct Lane {
    busy: Option<String>,
    /// A side lane [`Lanes::start_routed`] opened for this lane while it was busy: its cells' host
    /// requests are this lane's, and its detached cells' ends are reported as this lane's.
    serves: Option<String>,
}

/// A cell [`Lanes::start_routed`] started.
#[derive(Debug, Clone, PartialEq)]
pub struct Started {
    pub cell: String,
    /// The lane it runs in: the one asked for, or a side lane of it.
    pub lane: String,
    /// When it runs in a side lane: the one line the cell's result starts with.
    pub note: Option<String>,
}

/// The note a cell run in side lane `side` starts its result with, `lane` still running `cell` for
/// `secs` seconds.
pub fn side_lane_note(lane: &str, cell: &str, secs: u64, side: &str) -> String {
    let prefix = format!("[lane {lane} is still running {cell} (started {secs}s ago);");
    format!("{prefix} this ran in lane {side}; await rlm.cancel(\"{cell}\") stops it]")
}

#[derive(Default)]
struct State {
    lanes: BTreeMap<String, Lane>,
    cells: HashMap<String, Cell>,
    next_cell: u64,
    closed: bool,
}

impl State {
    /// The detached cells of `lane` (its own or its side lanes') still running.
    fn detached_of<'a>(
        &'a self,
        lane: &'a str,
    ) -> impl Iterator<Item = (&'a String, &'a Cell)> + 'a {
        self.cells
            .iter()
            .filter(|(_, cell)| cell.detached && cell.outcome.is_none())
            .filter(move |(_, cell)| {
                let owner = self
                    .lanes
                    .get(&cell.lane)
                    .and_then(|entry| entry.serves.as_deref());
                owner.unwrap_or(&cell.lane) == lane
            })
    }
}

struct Inner {
    state: Mutex<State>,
    changed: Condvar,
    events: Mutex<Sender<CellEnd>>,
    /// Live kernels (taken after `state`, never the other way round).
    pool: Mutex<KernelPool<LaneKernel>>,
    options: LanesOptions,
    /// Told the type of every host request a cell's kernel makes (the session's runtime counters).
    observer: Mutex<Option<RequestObserver>>,
    /// Adds to what `rlm.pool` reports (the session's file-hook guard statistics).
    pool_extra: Mutex<Option<PoolExtra>>,
}

/// Sees the type of each host request a cell makes, before it is answered.
pub type RequestObserver = Arc<dyn Fn(&str) + Send + Sync>;
/// Completes an `rlm.pool` report.
pub type PoolExtra = Arc<dyn Fn(&mut JsonValue) + Send + Sync>;

/// A root's lanes; clones share them.
#[derive(Clone)]
pub struct Lanes {
    inner: Arc<Inner>,
}

/// The per-cell host handler: lane API requests go to the lanes, the rest to the cell's handler.
struct CellHandler {
    lanes: Lanes,
    cell: String,
    inner: Arc<dyn HostHandler>,
}

impl HostHandler for CellHandler {
    fn handle(
        &self,
        kind: &str,
        payload: JsonMap,
        signal: &Signal,
    ) -> Result<JsonValue, String> {
        let observer = sync::lock(&self.lanes.inner.observer).clone();
        if let Some(observer) = observer {
            observer(kind);
        }
        if is_lane_request(kind) {
            return self.lanes.request(kind, payload, Some(&self.cell));
        }
        self.inner.handle(kind, payload, signal)
    }
}

fn is_lane_request(kind: &str) -> bool {
    kind.starts_with("rlm.lane")
        || kind.starts_with("rlm.cell")
        || kind == "rlm.cancel"
        || kind == "rlm.recovery"
        || kind == "rlm.pool"
}

impl Lanes {
    pub fn new(options: LanesOptions) -> Result<(Self, Receiver<CellEnd>), String> {
        if options.max_lanes < 1 {
            return Err("max_lanes must be a positive integer".into());
        }

        let limits = options.pool.clone();
        let snapshot_path = limits
            .as_ref()
            .and_then(|limit| limit.snapshot_path.clone());
        let max_live = limits
            .as_ref()
            .map_or(options.max_lanes, |limit| limit.max_live);
        let idle_ttl_ms = limits
            .as_ref()
            .map_or(f64::MAX, |limit| limit.idle_ttl.as_secs_f64() * 1000.0);
        let max_pinned = limits.as_ref().and_then(|limit| limit.max_pinned);
        let now: Box<dyn Fn() -> f64 + Send> = match limits.as_ref().and_then(|l| l.now.clone()) {
            Some(clock) => Box::new(move || clock()),
            None => Box::new(|| jsrt::date::now_ms() as f64),
        };

        let pool = KernelPool::new(KernelPoolOptions {
            create: Box::new(|lane: &str| -> LaneKernel {
                unreachable!("lane {lane} kernels are created by Lanes")
            }),
            max_live,
            idle_ttl_ms,
            max_pinned,
            snapshot_path: snapshot_path.map(|path| {
                Box::new(move |lane: &str| path(lane)) as crate::kernel_pool::SnapshotPath
            }),
            now,
        })?;

        let (sender, receiver) = channel();
        let inner = Inner {
            state: Mutex::new(State::default()),
            changed: Condvar::new(),
            events: Mutex::new(sender),
            pool: Mutex::new(pool),
            options,
            observer: Mutex::new(None),
            pool_extra: Mutex::new(None),
        };
        Ok((
            Self {
                inner: Arc::new(inner),
            },
            receiver,
        ))
    }

    fn pool(&self) -> MutexGuard<'_, KernelPool<LaneKernel>> {
        sync::lock(&self.inner.pool)
    }

    /// Lease `lane`'s kernel, starting a new one (which restores the lane's snapshot) when it has
    /// none live. Idle kernels past their TTL go first.
    fn lease(&self, lane: &str) -> Result<(Lease, Arc<Kernel>), String> {
        let mut pool = self.pool();
        pool.sweep();
        let create = self.inner.options.create.clone();
        let lease = pool.acquire_with(lane, || create(lane).map(|k| LaneKernel(Arc::new(k))))?;
        let kernel = pool
            .kernel(lease)
            .map(|entry| entry.0.clone())
            .ok_or("leased kernel vanished")?;
        Ok((lease, kernel))
    }

    /// `kernels.sweep()`: snapshot and evict every idle unpinned kernel past its TTL; returns the
    /// lanes it evicted.
    pub fn sweep(&self) -> Vec<String> {
        if sync::lock(&self.inner.state).closed {
            return Vec::new();
        }
        self.pool()
            .sweep()
            .iter()
            .filter(|record| record.get("evicted").and_then(JsonValue::as_bool) == Some(true))
            .filter_map(|record| {
                record
                    .get("lane")
                    .and_then(JsonValue::as_str)
                    .map(str::to_string)
            })
            .collect()
    }

    /// Sweep idle kernels on every tick until `ticks` closes (the session's sweeper).
    /// Each sweep's evicted lanes go to `swept`, when given.
    pub fn sweep_on(
        &self,
        ticks: Receiver<()>,
        swept: Option<Sender<Vec<String>>>,
    ) -> std::thread::JoinHandle<()> {
        let lanes = self.clone();
        std::thread::spawn(move || {
            while ticks.recv().is_ok() {
                let evicted = lanes.sweep();
                if let Some(swept) = &swept {
                    let _ = swept.send(evicted);
                }
            }
        })
    }

    /// Sweep idle kernels every `interval` until the session stops: `stopped(interval)` waits up to
    /// `interval` and says whether the session stopped.
    pub fn sweep_every(
        &self,
        interval: Duration,
        stopped: impl Fn(Duration) -> bool + Send + 'static,
    ) {
        let (tick, ticks) = channel();
        let _ = self.sweep_on(ticks, None);
        std::thread::spawn(move || {
            while !stopped(interval) {
                if tick.send(()).is_err() {
                    return;
                }
            }
        });
    }

    /// Whether a kernel for `lane` could be admitted now: it has one, there is room, or an idle
    /// unpinned kernel can make room. Expired idle kernels go first, as with a lease.
    fn check_room(&self, lane: &str) -> Result<(), String> {
        let mut pool = self.pool();
        pool.sweep();
        let stats = pool.stats();
        let lanes = stats
            .get("lanes")
            .and_then(JsonValue::as_array)
            .cloned()
            .unwrap_or_default();
        let live = stats.get("live").and_then(JsonValue::as_u64).unwrap_or(0) as usize;
        let max = stats
            .get("maxLive")
            .and_then(JsonValue::as_u64)
            .unwrap_or(0) as usize;

        let has_lane = lanes
            .iter()
            .any(|item| item.get("lane").and_then(JsonValue::as_str) == Some(lane));
        let evictable = lanes.iter().any(|item| {
            let idle = item.get("running").and_then(JsonValue::as_u64) == Some(0);
            let unpinned = item
                .get("pinnedBy")
                .and_then(JsonValue::as_array)
                .is_none_or(Vec::is_empty);
            idle && unpinned
        });

        if has_lane || live < max || evictable {
            Ok(())
        } else {
            Err(crate::kernel_pool::capacity_error(live, max))
        }
    }

    /// Keeps `lane`'s kernel live for `holder` (a retained instance); false when the pool has no
    /// pin left.
    pub fn pin(&self, lane: &str, holder: &str) -> bool {
        !sync::lock(&self.inner.state).closed && self.pool().pin(lane, holder).is_ok()
    }

    pub fn unpin(&self, lane: &str, holder: &str) {
        self.pool().unpin(lane, holder);
    }

    /// Every host request a cell makes is shown to `observer` first.
    pub fn observe_requests(&self, observer: RequestObserver) {
        *sync::lock(&self.inner.observer) = Some(observer);
    }

    /// `rlm.pool` reports, inspected or asked by a cell, are completed by `extra`.
    pub fn extend_pool_stats(&self, extra: PoolExtra) {
        *sync::lock(&self.inner.pool_extra) = Some(extra);
    }

    /// `rlm.pool`: live kernels, their leases, pins and idle time, and how many evictions happened,
    /// plus what [`Lanes::extend_pool_stats`] adds.
    pub fn pool_stats(&self) -> JsonValue {
        let mut stats = self.kernel_pool_stats();
        let extra = sync::lock(&self.inner.pool_extra).clone();
        if let Some(extra) = extra {
            extra(&mut stats);
        }
        stats
    }

    fn kernel_pool_stats(&self) -> JsonValue {
        let mut pool = self.pool();
        let mut stats = pool.stats();
        let evicted_count = pool
            .evictions()
            .iter()
            .filter(|rec| rec.get("evicted").and_then(JsonValue::as_bool) == Some(true))
            .count();

        let (total, measured, cap) = collect_lane_memory(&mut pool, &mut stats);
        if let Some(map) = stats.as_object_mut() {
            map.insert("evictions".into(), JsonValue::from(evicted_count));
            if measured {
                map.insert("memoryBytes".into(), JsonValue::from(total));
            }
            if let Some(limit) = cap {
                map.insert("memoryCapBytes".into(), JsonValue::from(limit));
            }
        }
        stats
    }

    /// Opens a lane (idempotent); its kernel starts with its first cell.
    pub fn open(&self, lane: &str) -> Result<(), String> {
        if lane.trim().is_empty() {
            return Err("lane must be a nonempty string".into());
        }
        let mut state = sync::lock(&self.inner.state);
        if state.closed {
            return Err("REPL lanes are closed".into());
        }
        if state.lanes.contains_key(lane) {
            return Ok(());
        }
        if state.lanes.len() >= self.inner.options.max_lanes {
            return Err(format!(
                "REPL lane limit reached: {} of {} lanes are open; close one first",
                state.lanes.len(),
                self.inner.options.max_lanes
            ));
        }

        self.check_room(lane)?;
        state.lanes.insert(
            lane.to_string(),
            Lane {
                busy: None,
                serves: None,
            },
        );
        Ok(())
    }

    /// Closes an idle lane and shuts its kernel down.
    pub fn close_lane(&self, lane: &str) -> Result<(), String> {
        let mut state = sync::lock(&self.inner.state);
        match state.lanes.get(lane) {
            None => return Err(format!("Unknown REPL lane: {lane}")),
            Some(Lane {
                busy: Some(cell), ..
            }) => {
                return Err(format!(
                    "REPL lane {lane} is running {cell}; cancel it first"
                ));
            }
            Some(_) => state.lanes.remove(lane),
        };
        self.pool().discard(lane);
        Ok(())
    }

    /// Open lanes: name, running cell (or null) and kernel pid (or null before its first cell).
    pub fn list(&self) -> JsonValue {
        let state = sync::lock(&self.inner.state);
        let mut pool = self.pool();
        let items: Vec<JsonValue> = state
            .lanes
            .iter()
            .map(|(name, lane)| {
                let pid = pool.live(name).and_then(|kernel| kernel.0.pid());
                lane_list_entry(name, lane, pid)
            })
            .collect();
        JsonValue::Array(items)
    }

    /// Detached cells of `lane` (its own or its side lanes') still running: each one's end arrives
    /// as a [`CellEnd`] of `lane`.
    pub fn detached_running(&self, lane: &str) -> usize {
        let state = sync::lock(&self.inner.state);
        state.detached_of(lane).count()
    }

    /// The detached cells [`Lanes::detached_running`] counts, oldest first, for the TUI's
    /// running-work views (never given to a cell): `{cell, lane, parked, startedAt}` (`startedAt`
    /// in ms since the epoch), and `cancelling` for one being cancelled.
    pub fn detached_cells(&self, lane: &str) -> Vec<JsonValue> {
        let now = jsrt::date::now_ms() as u64;
        let state = sync::lock(&self.inner.state);
        let mut cells: Vec<(&String, &Cell)> = state.detached_of(lane).collect();
        cells.sort_by_key(|(_, cell)| cell.started);
        cells
            .into_iter()
            .map(|(id, cell)| {
                let started = now.saturating_sub(cell.started.elapsed().as_millis() as u64);
                let mut view = JsonMap::new();
                view.insert("cell".into(), JsonValue::from(id.clone()));
                view.insert("lane".into(), JsonValue::from(cell.lane.clone()));
                view.insert("parked".into(), JsonValue::from(cell.parked > 0));
                view.insert("startedAt".into(), JsonValue::from(started));
                if cell.cancelled {
                    view.insert("cancelling".into(), JsonValue::from(true));
                }
                JsonValue::Object(view)
            })
            .collect()
    }

    /// The live kernel of an open lane (none while it is evicted).
    pub fn kernel(&self, lane: &str) -> Option<Arc<Kernel>> {
        if !sync::lock(&self.inner.state).lanes.contains_key(lane) {
            return None;
        }
        self.pool().live(lane).map(|kernel| kernel.0.clone())
    }

    /// Runs a cell in `lane`, returning within `budget` (see [`CellOutcome`]). A lane still running
    /// a cell refuses.
    pub fn run(&self, lane: &str, code: &str, budget: Duration) -> Result<CellOutcome, String> {
        let cell = {
            let mut state = sync::lock(&self.inner.state);
            self.start_in(&mut state, lane, code)?
        };
        self.wait(&cell, budget)
    }

    /// Starts a cell in `lane`, never refused because the lane is busy: a lane whose cell is being
    /// cancelled is waited for, and a lane still running a cell runs this one in a side lane of its
    /// own (its own kernel; host requests answered as `lane`'s), the busy cell detached so its end
    /// arrives as a [`CellEnd`] of `lane`. Once `lane` is free again its idle side lanes are
    /// closed. Wait for the cell with [`Lanes::wait`].
    pub fn start_routed(&self, lane: &str, code: &str) -> Result<Started, String> {
        let mut state = sync::lock(&self.inner.state);
        let deadline = Instant::now()
            + self.inner.options.cancel_grace
            + Duration::from_secs(CANCEL_WAIT_SLACK_SECS);
        loop {
            let busy = state
                .lanes
                .get(lane)
                .and_then(|entry| entry.busy.clone());
            let Some(busy) = busy else {
                self.close_idle_sides(&mut state, lane);
                let cell = self.start_in(&mut state, lane, code)?;
                return Ok(Started {
                    cell,
                    lane: lane.to_string(),
                    note: None,
                });
            };

            let left = deadline.saturating_duration_since(Instant::now());
            let cancelling = state.cells.get(&busy).is_some_and(|cell| cell.cancelled);
            if !cancelling || left.is_zero() {
                return self.start_in_side_lane(&mut state, lane, &busy, code);
            }

            state = self.wait_changed(state, left);
        }
    }

    fn start_in_side_lane(
        &self,
        state: &mut State,
        lane: &str,
        busy: &str,
        code: &str,
    ) -> Result<Started, String> {
        let secs = state
            .cells
            .get(busy)
            .map_or(0, |cell| cell.started.elapsed().as_secs());
        let side = self.side_lane(state, lane).map_err(|error| {
            let prefix = format!(
                "REPL lane {lane} is still running {busy} and no side lane could open ({error}):"
            );
            format!("{prefix} await rlm.cancel(\"{busy}\") stops it")
        })?;
        let cell = self.start_in(state, &side, code)?;
        if let Some(busy_cell) = state.cells.get_mut(busy)
            && !busy_cell.cancelled
        {
            busy_cell.detached = true;
        }
        self.inner.changed.notify_all();
        Ok(Started {
            cell,
            note: Some(side_lane_note(lane, busy, secs, &side)),
            lane: side,
        })
    }

    /// An idle side lane of `lane`, or a new one (`<lane>-side-<n>`).
    fn side_lane(&self, state: &mut State, lane: &str) -> Result<String, String> {
        let reusable = state
            .lanes
            .iter()
            .find(|(_, entry)| entry.serves.as_deref() == Some(lane) && entry.busy.is_none());
        if let Some((name, _)) = reusable {
            return Ok(name.clone());
        }
        if state.lanes.len() >= self.inner.options.max_lanes {
            return Err(format!(
                "REPL lane limit reached: {} of {} lanes are open",
                state.lanes.len(),
                self.inner.options.max_lanes
            ));
        }
        let name = (1..)
            .map(|num| format!("{lane}-side-{num}"))
            .find(|candidate| !state.lanes.contains_key(candidate))
            .unwrap_or_default();
        self.check_room(&name)?;
        state.lanes.insert(
            name.clone(),
            Lane {
                busy: None,
                serves: Some(lane.to_string()),
            },
        );
        Ok(name)
    }

    /// Closes the idle side lanes of `lane` (their kernels go).
    fn close_idle_sides(&self, state: &mut State, lane: &str) {
        let idle: Vec<String> = state
            .lanes
            .iter()
            .filter(|(_, entry)| entry.serves.as_deref() == Some(lane) && entry.busy.is_none())
            .map(|(name, _)| name.clone())
            .collect();
        for name in idle {
            state.lanes.remove(&name);
            self.pool().discard(&name);
        }
    }

    /// Starts a cell in `lane` (refused while it is busy); returns its id.
    fn start_in(&self, state: &mut State, lane: &str, code: &str) -> Result<String, String> {
        if state.closed {
            return Err("REPL lanes are closed".into());
        }
        state.next_cell += 1;
        let id = format!("cell-{}", state.next_cell);
        let entry = state
            .lanes
            .get_mut(lane)
            .ok_or_else(|| format!("Unknown REPL lane: {lane}"))?;
        if let Some(cell) = &entry.busy {
            return Err(format!(
                "REPL lane {lane} is still running {cell}: \
                 cancel it, wait for its end, or run in another lane"
            ));
        }

        let owner = entry.serves.clone().unwrap_or_else(|| lane.to_string());
        let (lease, kernel) = self.lease(lane)?;
        if let Some(entry) = state.lanes.get_mut(lane) {
            entry.busy = Some(id.clone());
        }

        let (waits, kill) = (Signal::new(), Signal::new());
        state.cells.insert(
            id.clone(),
            Cell {
                lane: lane.to_string(),
                kernel: kernel.clone(),
                lease: Some(lease),
                waits: waits.clone(),
                kill: kill.clone(),
                parked: 0,
                detached: false,
                cancelled: false,
                waiting: false,
                cancellers: 0,
                started: Instant::now(),
                outcome: None,
            },
        );

        let park_lanes = self.clone();
        let park_cell = id.clone();
        let park: Park = Arc::new(move |active| {
            park_lanes.park(&park_cell, if active { 1 } else { -1 });
        });
        let handler: Arc<dyn HostHandler> = Arc::new(CellHandler {
            lanes: self.clone(),
            cell: id.clone(),
            inner: (self.inner.options.handlers)(&owner, waits, park),
        });

        let runner_lanes = self.clone();
        let source = code.to_string();
        let cell_id = id.clone();
        std::thread::spawn(move || {
            let outcome = kernel
                .execute(&source, Some(&kill), Some(handler))
                .map_err(|error| error.message().to_string());
            runner_lanes.ended(&cell_id, outcome);
        });
        Ok(id)
    }

    /// Waits for a started cell, returning within `budget` (see [`CellOutcome`]). A cell detached
    /// meanwhile (a call routed past it) returns as running and parked: its end arrives as a
    /// [`CellEnd`].
    pub fn wait(&self, id: &str, budget: Duration) -> Result<CellOutcome, String> {
        let deadline = Instant::now() + budget;
        let mut state = sync::lock(&self.inner.state);
        loop {
            match poll_cell_wait(&mut state, id, deadline)? {
                WaitStep::Ready(outcome) => return Ok(outcome),
                WaitStep::Sleep(left) => state = self.wait_changed(state, left),
            }
        }
    }

    fn wait_changed<'a>(
        &self,
        state: MutexGuard<'a, State>,
        timeout: Duration,
    ) -> MutexGuard<'a, State> {
        self.inner
            .changed
            .wait_timeout(state, timeout)
            .unwrap_or_else(PoisonError::into_inner)
            .0
    }

    fn park(&self, cell: &str, delta: isize) {
        let mut state = sync::lock(&self.inner.state);
        if let Some(entry) = state.cells.get_mut(cell) {
            entry.parked = entry.parked.saturating_add_signed(delta);
        }
        drop(state);
        self.inner.changed.notify_all();
    }

    fn ended(&self, id: &str, outcome: Result<ExecutionResult, String>) {
        let event = {
            let mut state = sync::lock(&self.inner.state);
            let Some(cell) = state.cells.get_mut(id) else {
                return;
            };
            cell.waits.abort("cell ended");
            cell.outcome = Some(outcome.clone());
            if let Some(lease) = cell.lease.take() {
                self.pool().release(lease);
            }

            let lane = cell.lane.clone();
            let waiting = cell.waiting;
            let detached = cell.detached && !cell.cancelled;
            let owner = state
                .lanes
                .get(&lane)
                .and_then(|entry| entry.serves.clone())
                .unwrap_or_else(|| lane.clone());
            let event = detached.then(|| CellEnd {
                cell: id.to_string(),
                lane: owner,
                outcome,
            });

            if event.is_some() && !waiting {
                state.cells.remove(id);
            }
            if let Some(entry) = state.lanes.get_mut(&lane)
                && entry.busy.as_deref() == Some(id)
            {
                entry.busy = None;
            }
            event
        };

        self.inner.changed.notify_all();
        if let Some(event) = event {
            let _ = sync::lock(&self.inner.events).send(event);
        }
    }

    /// Detaches a running cell: its end arrives on the [`CellEnd`] channel. A cell that already
    /// ended returns its outcome instead.
    pub fn detach(&self, id: &str) -> Result<Option<Result<ExecutionResult, String>>, String> {
        let mut state = sync::lock(&self.inner.state);
        let cell = state
            .cells
            .get_mut(id)
            .ok_or_else(|| format!("Unknown cell: {id}"))?;
        if let Some(outcome) = cell.outcome.clone() {
            state.cells.remove(id);
            return Ok(Some(outcome));
        }
        cell.detached = true;
        Ok(None)
    }

    /// Cancels a running cell and returns its outcome: its host waits end first, then an active
    /// Python cell is interrupted in-band (`interrupt` frame + `SIGINT`) so awaiting or looping
    /// cells unwind while keeping the kernel alive; a cell still running after the grace period has
    /// its kernel killed.
    pub fn cancel(&self, id: &str, reason: &str) -> Result<Result<ExecutionResult, String>, String> {
        let (kernel, waits, kill) = {
            let mut state = sync::lock(&self.inner.state);
            let cell = state
                .cells
                .get_mut(id)
                .ok_or_else(|| format!("Unknown cell: {id}"))?;
            cell.cancelled = true;
            cell.cancellers += 1;
            (cell.kernel.clone(), cell.waits.clone(), cell.kill.clone())
        };
        waits.abort(reason);
        let outcome = self.await_cancel_outcome(id, reason, &kernel, &kill);
        self.finish_cancel_cell(id);
        outcome
    }

    fn await_cancel_outcome(
        &self,
        id: &str,
        reason: &str,
        kernel: &Arc<Kernel>,
        kill: &Signal,
    ) -> Result<Result<ExecutionResult, String>, String> {
        let grace = self.inner.options.cancel_grace;
        let wait_grace = Duration::from_millis(MAX_WAIT_GRACE_MS).min(grace / 2);
        if let Some(outcome) = (!wait_grace.is_zero())
            .then(|| self.await_end(id, wait_grace))
            .flatten()
        {
            return Ok(outcome);
        }

        let _ = kernel.interrupt_active();
        let remaining = grace.saturating_sub(wait_grace);
        match self.await_end(id, remaining) {
            Some(outcome) => Ok(outcome),
            None => {
                kill.abort(reason);
                self.await_end(id, Duration::from_secs(KILL_AWAIT_SECS))
                    .ok_or_else(|| format!("cell {id} did not end after its kernel was killed"))
            }
        }
    }

    fn finish_cancel_cell(&self, id: &str) {
        let mut state = sync::lock(&self.inner.state);
        if let Some(cell) = state.cells.get_mut(id) {
            cell.cancellers -= 1;
            if cell.outcome.is_some() && cell.cancellers == 0 && !cell.waiting {
                state.cells.remove(id);
            }
        }
    }

    fn await_end(&self, id: &str, timeout: Duration) -> Option<Result<ExecutionResult, String>> {
        let deadline = Instant::now() + timeout;
        let mut state = sync::lock(&self.inner.state);
        loop {
            if let Some(outcome) = state.cells.get(id)?.outcome.clone() {
                return Some(outcome);
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return None;
            }
            state = self.wait_changed(state, left);
        }
    }

    /// The lane API a cell reaches through `rlm.host_request`, plus `rlm.pool`: `rlm.lanes`,
    /// `rlm.lane.open {lane}`, `rlm.lane.close {lane}`, `rlm.cells`, `rlm.cell.cancel {cell}` and
    /// `rlm.recovery` (the requesting cell's lane kernel's latest [`kernel::ContinuityReport`], or
    /// null). `own` is the requesting cell, which cannot cancel itself.
    pub fn request(
        &self,
        kind: &str,
        payload: JsonMap,
        own: Option<&str>,
    ) -> Result<JsonValue, String> {
        match kind {
            "rlm.lanes" => self.request_lanes(&payload),
            "rlm.lane.open" => self.request_lane_open(&payload),
            "rlm.lane.close" => self.request_lane_close(&payload),
            "rlm.cells" => self.request_cells(&payload),
            "rlm.cell.cancel" | "rlm.cancel" => self.request_cancel(&payload, own),
            "rlm.pool" => self.request_pool(&payload),
            "rlm.recovery" => self.request_recovery(&payload, own),
            other => Err(format!("Unknown host request: {other}")),
        }
    }

    fn request_lanes(&self, payload: &JsonMap) -> Result<JsonValue, String> {
        jsrt::payload::fields(payload, &[])?;
        let mut reply = JsonMap::new();
        reply.insert("lanes".into(), self.list());
        Ok(JsonValue::Object(reply))
    }

    fn request_lane_open(&self, payload: &JsonMap) -> Result<JsonValue, String> {
        jsrt::payload::fields(payload, &["lane"])?;
        self.open(&nonempty_field(payload, "lane")?)?;
        let mut reply = JsonMap::new();
        reply.insert("opened".into(), JsonValue::from(true));
        Ok(JsonValue::Object(reply))
    }

    fn request_lane_close(&self, payload: &JsonMap) -> Result<JsonValue, String> {
        jsrt::payload::fields(payload, &["lane"])?;
        self.close_lane(&nonempty_field(payload, "lane")?)?;
        let mut reply = JsonMap::new();
        reply.insert("closed".into(), JsonValue::from(true));
        Ok(JsonValue::Object(reply))
    }

    fn request_cells(&self, payload: &JsonMap) -> Result<JsonValue, String> {
        jsrt::payload::fields(payload, &[])?;
        let state = sync::lock(&self.inner.state);
        let mut cells: Vec<JsonValue> = state
            .cells
            .iter()
            .filter(|(_, cell)| cell.outcome.is_none())
            .map(|(id, cell)| {
                let mut entry = JsonMap::new();
                entry.insert("cell".into(), JsonValue::from(id.clone()));
                entry.insert("lane".into(), JsonValue::from(cell.lane.clone()));
                entry.insert("parked".into(), JsonValue::from(cell.parked > 0));
                entry.insert("detached".into(), JsonValue::from(cell.detached));
                if cell.cancelled {
                    entry.insert("cancelling".into(), JsonValue::from(true));
                }
                JsonValue::Object(entry)
            })
            .collect();
        cells.sort_by(|lhs, rhs| {
            let lhs_id = lhs.get("cell").and_then(JsonValue::as_str);
            let rhs_id = rhs.get("cell").and_then(JsonValue::as_str);
            lhs_id.cmp(&rhs_id)
        });
        let mut reply = JsonMap::new();
        reply.insert("cells".into(), JsonValue::Array(cells));
        Ok(JsonValue::Object(reply))
    }

    fn request_cancel(&self, payload: &JsonMap, own: Option<&str>) -> Result<JsonValue, String> {
        jsrt::payload::fields(payload, &["cell"])?;
        let cell = nonempty_field(payload, "cell")?;
        if own == Some(cell.as_str()) {
            return Err("a cell cannot cancel itself".into());
        }
        let outcome = self.cancel(&cell, "cancelled from another cell")?;
        let mut reply = JsonMap::new();
        reply.insert("cancelled".into(), JsonValue::from(true));
        match outcome {
            Ok(result) => {
                reply.insert("status".into(), result.status.to_json());
            }
            Err(error) => {
                reply.insert("status".into(), JsonValue::from("error"));
                reply.insert("error".into(), JsonValue::from(error));
            }
        }
        Ok(JsonValue::Object(reply))
    }

    fn request_pool(&self, payload: &JsonMap) -> Result<JsonValue, String> {
        jsrt::payload::fields(payload, &[])?;
        Ok(self.pool_stats())
    }

    fn request_recovery(&self, payload: &JsonMap, own: Option<&str>) -> Result<JsonValue, String> {
        jsrt::payload::fields(payload, &[])?;
        let lane = own
            .and_then(|cell| {
                sync::lock(&self.inner.state)
                    .cells
                    .get(cell)
                    .map(|entry| entry.lane.clone())
            })
            .ok_or("rlm.recovery: the request is not from a running cell")?;
        let report = self.kernel(&lane).and_then(|kernel| kernel.last_recovery());
        Ok(report.map_or(JsonValue::Null, |item| item.to_json()))
    }

    /// Cancels every running cell and shuts every lane down.
    pub fn close(&self) {
        let cells: Vec<String> = {
            let mut state = sync::lock(&self.inner.state);
            state.closed = true;
            state
                .cells
                .iter()
                .filter(|(_, cell)| cell.outcome.is_none())
                .map(|(id, _)| id.clone())
                .collect()
        };
        for cell in cells {
            let _ = self.cancel(&cell, "REPL lanes closed");
        }
        self.pool().close();
    }
}

fn collect_lane_memory(
    pool: &mut KernelPool<LaneKernel>,
    stats: &mut JsonValue,
) -> (u64, bool, Option<u64>) {
    let mut total = 0u64;
    let mut measured = false;
    let mut cap = None;
    let Some(lanes) = stats.get_mut("lanes").and_then(JsonValue::as_array_mut) else {
        return (total, measured, cap);
    };

    for lane in lanes {
        let name = lane
            .get("lane")
            .and_then(JsonValue::as_str)
            .unwrap_or_default()
            .to_string();
        let Some((bytes, lane_cap)) = pool.live(&name).and_then(|kernel| kernel.0.memory_usage())
        else {
            continue;
        };
        if let Some(map) = lane.as_object_mut() {
            map.insert("memoryBytes".into(), JsonValue::from(bytes));
        }
        total += bytes;
        measured = true;
        cap = lane_cap.or(cap);
    }

    (total, measured, cap)
}

fn nonempty_field(payload: &JsonMap, name: &str) -> Result<String, String> {
    match payload.get(name).and_then(JsonValue::as_str) {
        Some(text) if !text.trim().is_empty() => Ok(text.to_string()),
        _ => Err(format!("{name} must be a nonempty string")),
    }
}

fn lane_list_entry(name: &str, lane: &Lane, pid: Option<u32>) -> JsonValue {
    let busy = lane
        .busy
        .as_ref()
        .map_or(JsonValue::Null, |cell| JsonValue::from(cell.clone()));
    let pid_val = pid.map_or(JsonValue::Null, JsonValue::from);

    let mut entry = JsonMap::new();
    entry.insert("lane".into(), JsonValue::from(name));
    entry.insert("cell".into(), busy);
    entry.insert("pid".into(), pid_val);
    JsonValue::Object(entry)
}

enum WaitStep {
    Ready(CellOutcome),
    Sleep(Duration),
}

fn poll_cell_wait(state: &mut State, id: &str, deadline: Instant) -> Result<WaitStep, String> {
    let cell = state
        .cells
        .get_mut(id)
        .ok_or_else(|| format!("Unknown cell: {id}"))?;
    cell.waiting = true;

    if cell.detached {
        cell.waiting = false;
        let removable = cell.outcome.is_some() && cell.cancellers == 0;
        if removable {
            state.cells.remove(id);
        }
        return Ok(WaitStep::Ready(CellOutcome::Running {
            cell: id.to_string(),
            parked: true,
        }));
    }

    if let Some(outcome) = cell.outcome.clone() {
        cell.waiting = false;
        let removable = cell.cancellers == 0;
        if removable {
            state.cells.remove(id);
        }
        return Ok(WaitStep::Ready(CellOutcome::Done(outcome)));
    }

    if cell.parked > 0 {
        cell.detached = true;
        cell.waiting = false;
        return Ok(WaitStep::Ready(CellOutcome::Running {
            cell: id.to_string(),
            parked: true,
        }));
    }

    let left = deadline.saturating_duration_since(Instant::now());
    if left.is_zero() {
        cell.waiting = false;
        return Ok(WaitStep::Ready(CellOutcome::Running {
            cell: id.to_string(),
            parked: false,
        }));
    }

    Ok(WaitStep::Sleep(left))
}
