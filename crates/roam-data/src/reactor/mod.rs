//! Chord v6 protocol reactor: contract negotiation, reactive subscriptions, bounded queues, and calls.

pub mod calls;
pub mod contract;
pub mod ephemeral;
pub mod session;

pub use calls::{
    CallAdmission, CallCancelToken, CallHandler, CallInvocation, CallReply, CallTracker, ReplyChunk,
    SettledCallOutcome, chord_wire_error,
};
pub use contract::{
    AdmissionHook, ContractDeclaration, ContractKind, GrantDecision, MemberSpec, TickSpec, canonicalize_schema,
};
pub use ephemeral::{EPHEMERAL_CONTRACT_NAME, EPHEMERAL_DEFAULT_SCOPE, EphemeralService, register_ephemeral_contract};

use crate::events::{EventBus, EventBusLimits, EventDeliveryStats, EventError, EventFrame};
use crate::link::{Link, LinkError};
use crate::presence::{
    PresenceChange, PresenceEntry, PresenceError, PresenceFrame, PresenceKey, PresenceLimits, PresenceRegistry,
    PresenceStats,
};
use crate::view::{DependencyKey, RetentionPolicy, ViewComputeFn, ViewDiffMode, ViewEngine, ViewUpdate};
use roam_core::wire::PartLimits;
use serde_json::{Map, Value};
use std::collections::{BTreeSet, HashMap};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, RwLock};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

/// Default server UUIDv7-shaped incarnation string.
pub const DEFAULT_INCARNATION: &str = "01950000-0000-7000-8000-000000000001";

/// Runtime configuration for a [`ChordReactor`].
#[derive(Clone, Debug)]
pub struct ReactorConfig {
    pub incarnation: String,
    pub call_window: u64,
    pub in_flight_window: usize,
    pub max_queue_frames: usize,
    pub compression: bool,
    pub part_limits: PartLimits,
    pub retention_policy: RetentionPolicy,
    pub evict_on_overflow: bool,
}

impl ReactorConfig {
    pub fn standard() -> Self {
        Self {
            incarnation: DEFAULT_INCARNATION.to_owned(),
            call_window: 64,
            in_flight_window: 2,
            max_queue_frames: 64,
            compression: true,
            part_limits: PartLimits::default(),
            retention_policy: RetentionPolicy::standard(),
            evict_on_overflow: false,
        }
    }
}

/// Snapshot of reactor counters for observability and verification.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ReactorStats {
    pub snapshots_sent: u64,
    pub deltas_sent: u64,
    pub resnapshots_sent: u64,
    pub evictions: u64,
    pub calls_executed: u64,
    pub calls_deduped: u64,
    pub calls_aborted: u64,
    pub compressed_parts_sent: u64,
    pub events_sent: u64,
    pub presence_updates: u64,
}

#[derive(Default)]
pub(crate) struct ReactorCounters {
    pub(crate) snapshots_sent: AtomicU64,
    pub(crate) deltas_sent: AtomicU64,
    pub(crate) resnapshots_sent: AtomicU64,
    pub(crate) evictions: AtomicU64,
    pub(crate) calls_executed: AtomicU64,
    pub(crate) calls_deduped: AtomicU64,
    pub(crate) calls_aborted: AtomicU64,
    pub(crate) compressed_parts_sent: AtomicU64,
    pub(crate) events_sent: AtomicU64,
    pub(crate) presence_updates: AtomicU64,
    pub(crate) active_holds: AtomicUsize,
}

impl ReactorCounters {
    fn snapshot(&self) -> ReactorStats {
        ReactorStats {
            snapshots_sent: self.snapshots_sent.load(Ordering::Relaxed),
            deltas_sent: self.deltas_sent.load(Ordering::Relaxed),
            resnapshots_sent: self.resnapshots_sent.load(Ordering::Relaxed),
            evictions: self.evictions.load(Ordering::Relaxed),
            calls_executed: self.calls_executed.load(Ordering::Relaxed),
            calls_deduped: self.calls_deduped.load(Ordering::Relaxed),
            calls_aborted: self.calls_aborted.load(Ordering::Relaxed),
            compressed_parts_sent: self.compressed_parts_sent.load(Ordering::Relaxed),
            events_sent: self.events_sent.load(Ordering::Relaxed),
            presence_updates: self.presence_updates.load(Ordering::Relaxed),
        }
    }
}

pub(crate) enum SessionEvent {
    ViewChanged { view_id: String },
    ReevaluateAdmission { done: tokio::sync::oneshot::Sender<usize> },
    EventsPending,
    Shutdown,
}

struct SessionSignal {
    tx: mpsc::Sender<SessionEvent>,
    overflow_flag: Arc<AtomicBool>,
}

type TeardownHook = Arc<dyn Fn(u64) + Send + Sync>;

pub(crate) struct ReactorShared {
    pub(crate) config: ReactorConfig,
    contracts: RwLock<HashMap<String, ContractDeclaration>>,
    methods: RwLock<HashMap<(String, String), CallHandler>>,
    views: Mutex<ViewEngine>,
    presence: Mutex<PresenceRegistry>,
    events: Mutex<EventBus>,
    presence_views: RwLock<HashMap<String, String>>,
    teardown_hooks: RwLock<Vec<TeardownHook>>,
    sessions: Mutex<HashMap<u64, SessionSignal>>,
    next_session_id: AtomicU64,
    pub(crate) stats: ReactorCounters,
}

impl ReactorShared {
    pub(crate) fn lock_views(&self) -> MutexGuard<'_, ViewEngine> {
        self.views.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(crate) fn lock_presence(&self) -> MutexGuard<'_, PresenceRegistry> {
        self.presence.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(crate) fn lock_events(&self) -> MutexGuard<'_, EventBus> {
        self.events.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(crate) fn get_contract(&self, name: &str) -> Option<ContractDeclaration> {
        self.contracts
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(name)
            .cloned()
    }

    pub(crate) fn get_method(&self, contract: &str, method: &str) -> Option<CallHandler> {
        self.methods
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&(contract.to_owned(), method.to_owned()))
            .cloned()
    }

    pub(crate) fn remove_session(&self, session_id: u64) {
        self.sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&session_id);

        let cleared_changes = self.lock_presence().teardown_link(session_id);
        let mut scopes = BTreeSet::new();
        for change in &cleared_changes {
            if let PresenceChange::Cleared { key, .. } = change {
                scopes.insert(key.scope.clone());
            }
        }
        if !cleared_changes.is_empty() {
            self.stats
                .presence_updates
                .fetch_add(cleared_changes.len() as u64, Ordering::Relaxed);
        }
        for scope in scopes {
            self.sync_presence_scope_view(&scope);
        }

        self.lock_events().teardown_link(session_id);

        let hooks: Vec<TeardownHook> = self
            .teardown_hooks
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        for hook in hooks {
            hook(session_id);
        }
    }

    pub(crate) fn sync_presence_scope_view(&self, scope: &str) {
        let view_id = self
            .presence_views
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(scope)
            .cloned();
        let Some(view_id) = view_id else {
            return;
        };
        let snapshot_json = {
            let reg = self.lock_presence();
            let now_ms = reg.monotonic_now_ms();
            let frames = reg.snapshot_scope_with_links(scope, now_ms);
            presence_snapshot_value(&frames)
        };
        let updated = self
            .lock_views()
            .mutate_value(&view_id, |slot| *slot = snapshot_json)
            .is_some();
        if updated {
            self.broadcast_view_changed(&view_id);
        }
    }

    fn broadcast_view_changed(&self, view_id: &str) {
        let sessions = self.sessions.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        for signal in sessions.values() {
            match signal.tx.try_send(SessionEvent::ViewChanged {
                view_id: view_id.to_owned(),
            }) {
                Ok(()) => {}
                Err(mpsc::error::TrySendError::Full(_)) => {
                    signal.overflow_flag.store(true, Ordering::Release);
                }
                Err(mpsc::error::TrySendError::Closed(_)) => {}
            }
        }
    }

    pub(crate) fn notify_events_pending(&self, link_ids: &[u64]) {
        let sessions = self.sessions.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        for &link_id in link_ids {
            if let Some(signal) = sessions.get(&link_id) {
                drop(signal.tx.try_send(SessionEvent::EventsPending));
            }
        }
    }
}

fn presence_snapshot_value(frames: &[(u64, PresenceFrame)]) -> Value {
    let mut map = Map::new();
    for (link_id, frame) in frames {
        let key = format!("{link_id}:{}", frame.cursor_id);
        let val = serde_json::to_value(frame).unwrap_or(Value::Null);
        map.insert(key, val);
    }
    Value::Object(map)
}

/// Canonical view identifier scoping a contract's state member inside [`ViewEngine`].
pub fn view_id_for(contract_name: &str, member_name: &str) -> String {
    format!("{contract_name}::{member_name}")
}

/// Canonical ephemeral event channel identifier for `(contract_name, event_member_name)`.
pub fn event_channel_for(contract_name: &str, member_name: &str) -> String {
    format!("{contract_name}::{member_name}")
}

/// Multi-session Chord v6 reactive view reactor.
#[derive(Clone)]
pub struct ChordReactor {
    shared: Arc<ReactorShared>,
}

impl ChordReactor {
    pub fn new(config: ReactorConfig) -> Self {
        Self::with_ephemeral_limits(config, PresenceLimits::default(), EventBusLimits::default())
    }

    pub fn with_ephemeral_limits(
        config: ReactorConfig,
        presence_limits: PresenceLimits,
        event_limits: EventBusLimits,
    ) -> Self {
        let retention = config.retention_policy;
        Self {
            shared: Arc::new(ReactorShared {
                config,
                contracts: RwLock::new(HashMap::new()),
                methods: RwLock::new(HashMap::new()),
                views: Mutex::new(ViewEngine::new(retention)),
                presence: Mutex::new(PresenceRegistry::new(presence_limits)),
                events: Mutex::new(EventBus::new(event_limits)),
                presence_views: RwLock::new(HashMap::new()),
                teardown_hooks: RwLock::new(Vec::new()),
                sessions: Mutex::new(HashMap::new()),
                next_session_id: AtomicU64::new(1),
                stats: ReactorCounters::default(),
            }),
        }
    }

    /// Bind an ephemeral presence scope to an in-memory reactive state view (never touches SQLite).
    pub fn link_presence_view(&self, scope: impl Into<String>, contract_name: &str, member_name: &str) {
        let scope = scope.into();
        let vid = view_id_for(contract_name, member_name);
        self.shared
            .presence_views
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(scope.clone(), vid);
        self.shared.sync_presence_scope_view(&scope);
    }

    /// Register a callback invoked with `link_id` whenever a peer session disconnects.
    pub fn on_teardown(&self, hook: Arc<dyn Fn(u64) + Send + Sync>) {
        self.shared
            .teardown_hooks
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(hook);
    }

    /// Upsert an ephemeral presence cursor in memory and fan out to any linked presence view.
    pub fn upsert_presence(
        &self,
        key: PresenceKey,
        payload: Value,
        ttl_ms: u64,
        entry: Option<PresenceEntry>,
    ) -> Result<PresenceChange, PresenceError> {
        let scope = key.scope.clone();
        let change = {
            let mut reg = self.shared.lock_presence();
            let now_ms = reg.monotonic_now_ms();
            reg.upsert(key, payload, ttl_ms, entry, now_ms)?
        };
        self.shared.stats.presence_updates.fetch_add(1, Ordering::Relaxed);
        self.shared.sync_presence_scope_view(&scope);
        Ok(change)
    }

    /// Explicitly clear an ephemeral presence cursor and refresh any linked view.
    pub fn clear_presence(&self, key: &PresenceKey) -> Option<PresenceChange> {
        let change = self.shared.lock_presence().clear(key);
        if change.is_some() {
            self.shared.stats.presence_updates.fetch_add(1, Ordering::Relaxed);
            self.shared.sync_presence_scope_view(&key.scope);
        }
        change
    }

    /// Sweep expired presence cursors at the current monotonic clock and refresh affected views.
    pub fn sweep_expired_presence(&self) -> Vec<PresenceChange> {
        let changes = {
            let mut reg = self.shared.lock_presence();
            let now_ms = reg.monotonic_now_ms();
            reg.sweep_expired(now_ms)
        };
        let mut scopes = BTreeSet::new();
        for change in &changes {
            if let PresenceChange::Cleared { key, .. } = change {
                scopes.insert(key.scope.clone());
            }
        }
        for scope in scopes {
            self.shared.sync_presence_scope_view(&scope);
        }
        changes
    }

    /// Return current live presence frames for `scope` without touching durable storage.
    pub fn presence_snapshot(&self, scope: &str) -> Vec<PresenceFrame> {
        let reg = self.shared.lock_presence();
        let now_ms = reg.monotonic_now_ms();
        reg.snapshot_scope(scope, now_ms)
    }

    pub fn presence_stats(&self) -> PresenceStats {
        self.shared.lock_presence().stats()
    }

    /// Emit a transient event on `(contract_name, member_name)` and deliver `ChordMessage::Event` (`0x12`)
    /// to every active hold bound before this emission.
    pub fn emit_event(
        &self,
        contract_name: &str,
        member_name: &str,
        origin_link: Option<u64>,
        payload: Value,
        emitted_at_ms: u64,
    ) -> Result<EventFrame, EventError> {
        let channel = event_channel_for(contract_name, member_name);
        let (frame, touched_links) = self
            .shared
            .lock_events()
            .emit(channel, origin_link, payload, emitted_at_ms)?;
        if !touched_links.is_empty() {
            self.shared.notify_events_pending(&touched_links);
        }
        Ok(frame)
    }

    pub fn event_bus_stats(&self) -> EventDeliveryStats {
        self.shared.lock_events().stats()
    }

    pub fn config(&self) -> &ReactorConfig {
        &self.shared.config
    }

    pub fn stats(&self) -> ReactorStats {
        self.shared.stats.snapshot()
    }

    pub fn active_sessions(&self) -> usize {
        self.shared
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len()
    }

    pub fn active_holds(&self) -> usize {
        self.shared.stats.active_holds.load(Ordering::Relaxed)
    }

    /// Register a contract declaration and initialize state views for all its declared state/ordered members.
    pub fn register_contract(&self, contract: ContractDeclaration) {
        {
            let mut views = self.shared.lock_views();
            for (member_name, spec) in &contract.members {
                let vid = view_id_for(&contract.name, member_name);
                match spec {
                    MemberSpec::State { default_value, .. } => {
                        views.register_state_view(
                            vid.clone(),
                            default_value.clone(),
                            ViewDiffMode::JsonDiff,
                            [DependencyKey::State(vid)],
                        );
                    }
                    MemberSpec::Ordered { spec, default_rows, .. } => {
                        views.register_state_view(
                            vid.clone(),
                            Value::Array(default_rows.clone()),
                            ViewDiffMode::Ordered(spec.clone()),
                            [DependencyKey::State(vid)],
                        );
                    }
                    MemberSpec::Method { .. } | MemberSpec::Event { .. } => {}
                }
            }
        }
        self.shared
            .contracts
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(contract.name.clone(), contract);
    }

    /// Register an async method handler for `(contract_name, method_name)`.
    pub fn register_method(
        &self,
        contract_name: impl Into<String>,
        method_name: impl Into<String>,
        handler: CallHandler,
    ) {
        self.shared
            .methods
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert((contract_name.into(), method_name.into()), handler);
    }

    /// Bind a dependency-tracked computed view to a contract's state member.
    pub fn register_computed_member(
        &self,
        contract_name: &str,
        member_name: &str,
        mode: ViewDiffMode,
        deps: impl IntoIterator<Item = DependencyKey>,
        compute: ViewComputeFn,
    ) -> Result<Value, String> {
        let vid = view_id_for(contract_name, member_name);
        self.shared
            .lock_views()
            .register_computed_view(vid, mode, deps, compute)
    }

    /// Commit a new value for a contract's state member and non-blockingly fan out updates to all subscribers.
    pub fn set_member_value(&self, contract_name: &str, member_name: &str, value: Value) -> Option<ViewUpdate> {
        self.mutate_member(contract_name, member_name, |slot| *slot = value)
    }

    /// Mutate a contract's state member in place and fan out the resulting delta.
    pub fn mutate_member(
        &self,
        contract_name: &str,
        member_name: &str,
        mutate: impl FnOnce(&mut Value),
    ) -> Option<ViewUpdate> {
        let vid = view_id_for(contract_name, member_name);
        let update = self.shared.lock_views().mutate_value(&vid, mutate)?;
        self.shared.broadcast_view_changed(&vid);
        Some(update)
    }

    /// Recompute all views depending on `dep` and fan out every changed view's delta.
    pub fn invalidate_dependency(&self, dep: &DependencyKey) -> Result<Vec<ViewUpdate>, String> {
        let updates = self.shared.lock_views().invalidate(dep)?;
        for update in &updates {
            self.shared.broadcast_view_changed(&update.view_id);
        }
        Ok(updates)
    }

    pub fn member_snapshot(&self, contract_name: &str, member_name: &str) -> Option<(u64, Value)> {
        let vid = view_id_for(contract_name, member_name);
        self.shared.lock_views().snapshot(&vid)
    }

    /// Spawn a background session task serving `link` over the Chord v6 wire protocol.
    pub fn spawn_session(&self, link: Link) -> JoinHandle<Result<(), LinkError>> {
        let session_id = self.shared.next_session_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = mpsc::channel(self.shared.config.max_queue_frames.max(1));
        let overflow_flag = Arc::new(AtomicBool::new(false));
        self.shared
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(
                session_id,
                SessionSignal {
                    tx,
                    overflow_flag: overflow_flag.clone(),
                },
            );
        let runner = session::SessionRunner::new(session::SessionInit {
            session_id,
            shared: self.shared.clone(),
            link,
            event_rx: rx,
            overflow_flag,
        });
        tokio::spawn(runner.run())
    }

    /// Re-evaluates admission for every active hold across all sessions and awaits wire removal
    /// (`ChordMessage::Gone`) for every unauthorized reader before returning.
    pub async fn revoke_unauthorized_holds(&self) -> usize {
        let senders: Vec<mpsc::Sender<SessionEvent>> = {
            let sessions = self
                .shared
                .sessions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            sessions.values().map(|signal| signal.tx.clone()).collect()
        };
        let mut receivers = Vec::with_capacity(senders.len());
        for sender in senders {
            let (done_tx, done_rx) = tokio::sync::oneshot::channel();
            if sender
                .send(SessionEvent::ReevaluateAdmission { done: done_tx })
                .await
                .is_ok()
            {
                receivers.push(done_rx);
            }
        }
        let mut total_revoked = 0usize;
        for rx in receivers {
            if let Ok(count) = rx.await {
                total_revoked += count;
            }
        }
        total_revoked
    }

    /// Signal every active session to shut down cleanly.
    pub fn shutdown_all(&self) {
        let sessions = self
            .shared
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for signal in sessions.values() {
            drop(signal.tx.try_send(SessionEvent::Shutdown));
        }
    }
}
