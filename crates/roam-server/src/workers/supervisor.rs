//! Single-flight session worker supervisor with real OS child processes, fencing, idle timers,
//! crash budget, explicit retry, and clean stop escalation.

use super::process::{
    HandshakeTrace, WorkerCommandSpec, drain_and_reap_child, is_pid_alive, spawn_and_handshake,
    terminate_pgid_best_effort,
};
use roam_core::SessionId;
use roam_core::worker::{
    FenceError, FenceStamp, SessionWorkerMachine, WorkerEffect, WorkerEvent, WorkerLease, WorkerLifecycleState,
    WorkerPolicy,
};
use rustix::process::Signal;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::{oneshot, watch};
use tokio::task::JoinHandle;

/// Snapshot of a single session worker for HTTP/CLI status output.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkerStatusEntry {
    pub session_id: String,
    pub state: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub epoch: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gen_id: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lease_id: Option<String>,
    pub demand: u32,
    pub active_tools: u32,
    pub crash_attempts: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Summary returned by `WorkerSupervisor::stop_all`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StopAllReport {
    pub stopped_sessions: usize,
    pub surviving_pids: Vec<u32>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WorkerSupervisorError {
    ServerStopping,
    Exhausted {
        attempts: u32,
        reason: String,
    },
    Backoff {
        attempts: u32,
        retry_after_ms: u64,
        reason: String,
    },
    SpawnFailed(String),
    NotFound(String),
    Internal(String),
}

impl WorkerSupervisorError {
    pub const fn code(&self) -> &'static str {
        match self {
            Self::ServerStopping => "server_stopping",
            Self::Exhausted { .. } => "worker_exhausted",
            Self::Backoff { .. } => "worker_backoff",
            Self::SpawnFailed(_) => "spawn_failed",
            Self::NotFound(_) => "not_found",
            Self::Internal(_) => "internal",
        }
    }
}

impl fmt::Display for WorkerSupervisorError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ServerStopping => f.write_str("server is stopping; new workers cannot start"),
            Self::Exhausted { attempts, reason } => {
                write!(f, "worker crash budget exhausted after {attempts} attempts: {reason}")
            }
            Self::Backoff {
                attempts,
                retry_after_ms,
                reason,
            } => write!(
                f,
                "worker in crash backoff (attempt {attempts}, retry in {retry_after_ms}ms): {reason}"
            ),
            Self::SpawnFailed(msg) => write!(f, "worker spawn failed: {msg}"),
            Self::NotFound(sid) => write!(f, "no worker tracked for session `{sid}`"),
            Self::Internal(msg) => write!(f, "worker supervisor internal error: {msg}"),
        }
    }
}

impl std::error::Error for WorkerSupervisorError {}

struct ChildWatcherArgs {
    entry: Arc<SessionEntry>,
    child: tokio::process::Child,
    stdin: tokio::process::ChildStdin,
    epoch: u64,
    pid: u32,
    pgid: i32,
    drain_rx: oneshot::Receiver<Duration>,
    exited_tx: watch::Sender<bool>,
}

struct LiveChildHandle {
    epoch: u64,
    pid: u32,
    pgid: i32,
    drain_tx: Option<oneshot::Sender<Duration>>,
    exited_rx: watch::Receiver<bool>,
}

struct SessionRuntime {
    machine: SessionWorkerMachine,
    live_child: Option<LiveChildHandle>,
    idle_task: Option<JoinHandle<()>>,
}

struct SessionEntry {
    op_lock: tokio::sync::Mutex<()>,
    runtime: Mutex<SessionRuntime>,
}

/// Multi-session OS worker supervisor with single-flight `ensure_worker` and epoch fencing.
pub struct WorkerSupervisor {
    policy: WorkerPolicy,
    command_spec: WorkerCommandSpec,
    sessions: RwLock<HashMap<SessionId, Arc<SessionEntry>>>,
    traces: Mutex<Vec<HandshakeTrace>>,
    token_seq: AtomicU64,
    server_stopping: AtomicBool,
}

impl WorkerSupervisor {
    pub fn new(policy: WorkerPolicy, command_spec: WorkerCommandSpec) -> Arc<Self> {
        Arc::new(Self {
            policy,
            command_spec,
            sessions: RwLock::new(HashMap::new()),
            traces: Mutex::new(Vec::new()),
            token_seq: AtomicU64::new(1),
            server_stopping: AtomicBool::new(false),
        })
    }

    pub fn with_defaults() -> Arc<Self> {
        Self::new(WorkerPolicy::default(), WorkerCommandSpec::default())
    }

    pub fn policy(&self) -> &WorkerPolicy {
        &self.policy
    }

    fn now_ms() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
    }

    fn next_lease_token(&self, session_id: &SessionId, epoch: u64) -> String {
        let seq = self.token_seq.fetch_add(1, Ordering::Relaxed);
        format!("lease-{}-{epoch}-{seq}", session_id.as_str())
    }

    fn get_or_create_entry(&self, session_id: &SessionId) -> Result<Arc<SessionEntry>, WorkerSupervisorError> {
        if let Ok(guard) = self.sessions.read()
            && let Some(entry) = guard.get(session_id)
        {
            return Ok(Arc::clone(entry));
        }
        let mut guard = self
            .sessions
            .write()
            .map_err(|_| WorkerSupervisorError::Internal("sessions lock poisoned".to_owned()))?;
        let entry = guard.entry(session_id.clone()).or_insert_with(|| {
            Arc::new(SessionEntry {
                op_lock: tokio::sync::Mutex::new(()),
                runtime: Mutex::new(SessionRuntime {
                    machine: SessionWorkerMachine::new(session_id.clone(), self.policy.clone()),
                    live_child: None,
                    idle_task: None,
                }),
            })
        });
        Ok(Arc::clone(entry))
    }

    /// Single-flight ensure: concurrent calls for the same session coalesce onto ONE child and ONE epoch.
    pub async fn ensure_worker(
        self: &Arc<Self>,
        session_id: &SessionId,
        required_gen: u64,
    ) -> Result<WorkerLease, WorkerSupervisorError> {
        if self.server_stopping.load(Ordering::Acquire) {
            return Err(WorkerSupervisorError::ServerStopping);
        }
        let entry = self.get_or_create_entry(session_id)?;
        let _op_guard = entry.op_lock.lock().await;
        if self.server_stopping.load(Ordering::Acquire) {
            return Err(WorkerSupervisorError::ServerStopping);
        }

        let now = Self::now_ms();
        let (effects, pre_result, drain_handle) = {
            let mut rt = entry
                .runtime
                .lock()
                .map_err(|_| WorkerSupervisorError::Internal("session lock poisoned".to_owned()))?;

            if let WorkerLifecycleState::Exhausted { attempts, reason } = &rt.machine.access().state {
                return Err(WorkerSupervisorError::Exhausted {
                    attempts: *attempts,
                    reason: reason.clone(),
                });
            }
            if let WorkerLifecycleState::Crashed { attempts, reason, .. } = &rt.machine.access().state
                && let Some(ready_at) = rt.machine.access().backoff_until_ms
                && now < ready_at
            {
                return Err(WorkerSupervisorError::Backoff {
                    attempts: *attempts,
                    retry_after_ms: ready_at.saturating_sub(now),
                    reason: reason.clone(),
                });
            }

            let effects = rt.machine.step(WorkerEvent::Ensure { required_gen }, now);
            if effects.iter().any(|e| matches!(e, WorkerEffect::CancelIdleTimer))
                && let Some(task) = rt.idle_task.take()
            {
                task.abort();
            }

            let ready_lease = if matches!(rt.machine.access().state, WorkerLifecycleState::Ready { .. }) {
                rt.machine.access().active_lease.clone()
            } else {
                None
            };

            let drain = if effects.iter().any(|e| matches!(e, WorkerEffect::SendDrain { .. })) {
                rt.live_child.as_mut().map(|c| {
                    let tx = c.drain_tx.take();
                    (tx, c.exited_rx.clone())
                })
            } else {
                None
            };

            (effects, ready_lease, drain)
        };

        if let Some(lease) = pre_result {
            return Ok(lease);
        }

        // If an incompatible generation triggered a drain, wait for the old child to exit cleanly first.
        let mut spawn_target = effects.iter().find_map(|e| match e {
            WorkerEffect::Spawn { epoch, gen_id } => Some((*epoch, *gen_id)),
            _ => None,
        });

        if let Some((drain_tx, mut exited_rx)) = drain_handle {
            let drain_wait = Duration::from_millis(self.policy.drain_timeout_ms);
            if let Some(tx) = drain_tx {
                let _ = tx.send(drain_wait);
            }
            while !*exited_rx.borrow() {
                if exited_rx.changed().await.is_err() {
                    break;
                }
            }
            // After watcher feeds ChildExited, check if machine already emitted a respawn epoch or is Stopped.
            let mut rt = entry
                .runtime
                .lock()
                .map_err(|_| WorkerSupervisorError::Internal("session lock poisoned".to_owned()))?;
            match &rt.machine.access().state {
                WorkerLifecycleState::Starting { epoch, .. } => {
                    let gen_id = rt.machine.access().active_gen_id.unwrap_or(required_gen);
                    spawn_target = Some((*epoch, gen_id));
                }
                WorkerLifecycleState::Stopped => {
                    let next_eff = rt.machine.step(WorkerEvent::Ensure { required_gen }, Self::now_ms());
                    spawn_target = next_eff.iter().find_map(|e| match e {
                        WorkerEffect::Spawn { epoch, gen_id } => Some((*epoch, *gen_id)),
                        _ => None,
                    });
                }
                _ => {}
            }
        }

        let Some((epoch, gen_id)) = spawn_target else {
            return Err(WorkerSupervisorError::Internal(
                "ensure_worker reached neither Ready nor Spawn".to_owned(),
            ));
        };

        self.finish_spawn(&entry, session_id, epoch, gen_id).await
    }

    async fn finish_spawn(
        self: &Arc<Self>,
        entry: &Arc<SessionEntry>,
        session_id: &SessionId,
        epoch: u64,
        gen_id: u64,
    ) -> Result<WorkerLease, WorkerSupervisorError> {
        let lease_token = self.next_lease_token(session_id, epoch);
        let startup_timeout = Duration::from_millis(self.policy.startup_timeout_ms);

        match spawn_and_handshake(
            &self.command_spec,
            session_id.as_str(),
            epoch,
            gen_id,
            &lease_token,
            startup_timeout,
        )
        .await
        {
            Ok(handshaken) => {
                let pid = handshaken.pid;
                let pgid = handshaken.pgid;
                let handshake_ms = handshaken.handshake_ms;

                if let Ok(mut traces) = self.traces.lock() {
                    traces.push(HandshakeTrace {
                        session_id: session_id.as_str().to_owned(),
                        epoch,
                        pid,
                        gen_id,
                        request_to_ready_ms: handshake_ms,
                    });
                }

                let (drain_tx, drain_rx) = oneshot::channel::<Duration>();
                let (exited_tx, exited_rx) = watch::channel(false);

                let (lease, idle_deadline) = {
                    let mut rt = entry
                        .runtime
                        .lock()
                        .map_err(|_| WorkerSupervisorError::Internal("session lock poisoned".to_owned()))?;
                    let now = Self::now_ms();
                    let _ = rt.machine.step(WorkerEvent::ChildSpawned { epoch, pid }, now);
                    let effects = rt.machine.step(
                        WorkerEvent::HandshakeReady {
                            epoch,
                            pid,
                            gen_id,
                            lease_token: lease_token.clone(),
                        },
                        now,
                    );
                    rt.live_child = Some(LiveChildHandle {
                        epoch,
                        pid,
                        pgid,
                        drain_tx: Some(drain_tx),
                        exited_rx,
                    });
                    let idle = effects.iter().find_map(|e| match e {
                        WorkerEffect::ArmIdleTimer { deadline_ms } => Some(*deadline_ms),
                        _ => None,
                    });
                    let lease = rt.machine.access().active_lease.clone();
                    (lease, idle)
                };

                self.spawn_child_watcher(ChildWatcherArgs {
                    entry: Arc::clone(entry),
                    child: handshaken.child,
                    stdin: handshaken.stdin,
                    epoch,
                    pid,
                    pgid,
                    drain_rx,
                    exited_tx,
                });

                if let Some(deadline_ms) = idle_deadline {
                    self.arm_idle_timer(Arc::clone(entry), session_id.clone(), deadline_ms);
                }

                lease.ok_or_else(|| {
                    WorkerSupervisorError::Internal("handshake completed without active lease".to_owned())
                })
            }
            Err(reason) => {
                if let Ok(mut rt) = entry.runtime.lock() {
                    let _ = rt.machine.step(
                        WorkerEvent::ChildExited {
                            epoch,
                            pid: 0,
                            reason: reason.clone(),
                        },
                        Self::now_ms(),
                    );
                }
                Err(WorkerSupervisorError::SpawnFailed(reason))
            }
        }
    }

    fn spawn_child_watcher(self: &Arc<Self>, args: ChildWatcherArgs) {
        let ChildWatcherArgs {
            entry,
            mut child,
            stdin,
            epoch,
            pid,
            pgid,
            drain_rx,
            exited_tx,
        } = args;
        tokio::spawn(async move {
            let mut stdin_opt = Some(stdin);
            let reason = tokio::select! {
                res = child.wait() => {
                    match res {
                        Ok(status) => format!("exited ({status})"),
                        Err(err) => format!("wait error: {err}"),
                    }
                }
                Ok(wait_budget) = drain_rx => {
                    drain_and_reap_child(&mut child, &mut stdin_opt, pgid, wait_budget).await
                }
            };

            if let Ok(mut rt) = entry.runtime.lock() {
                if rt.live_child.as_ref().is_some_and(|c| c.epoch == epoch) {
                    rt.live_child = None;
                }
                let _ = rt
                    .machine
                    .step(WorkerEvent::ChildExited { epoch, pid, reason }, Self::now_ms());
            }
            let _ = exited_tx.send(true);
        });
    }

    fn arm_idle_timer(self: &Arc<Self>, entry: Arc<SessionEntry>, session_id: SessionId, deadline_ms: u64) {
        let sup = Arc::clone(self);
        let entry_for_task = Arc::clone(&entry);
        let delay_ms = deadline_ms.saturating_sub(Self::now_ms());
        let handle = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(delay_ms)).await;
            let _op_guard = entry_for_task.op_lock.lock().await;
            let drain_target = {
                let Ok(mut rt) = entry_for_task.runtime.lock() else {
                    return;
                };
                let effects = rt.machine.step(WorkerEvent::TimerTick, Self::now_ms());
                if effects.iter().any(|e| matches!(e, WorkerEffect::SendDrain { .. })) {
                    rt.live_child.as_mut().map(|c| {
                        let tx = c.drain_tx.take();
                        (tx, c.exited_rx.clone())
                    })
                } else {
                    None
                }
            };
            if let Some((drain_tx, mut exited_rx)) = drain_target {
                let budget = Duration::from_millis(sup.policy.drain_timeout_ms);
                if let Some(tx) = drain_tx {
                    let _ = tx.send(budget);
                }
                while !*exited_rx.borrow() {
                    if exited_rx.changed().await.is_err() {
                        break;
                    }
                }
            }
            let _ = session_id;
        });

        if let Ok(mut rt) = entry.runtime.lock()
            && let Some(prev) = rt.idle_task.replace(handle)
        {
            prev.abort();
        }
    }

    /// Releases one unit of demand for a session, arming the idle timer if demand and active tools reach 0.
    pub fn release_demand(self: &Arc<Self>, session_id: &SessionId) {
        let entry = match self.sessions.read() {
            Ok(guard) => guard.get(session_id).cloned(),
            Err(_) => None,
        };
        let Some(entry) = entry else {
            return;
        };
        let deadline = {
            let Ok(mut rt) = entry.runtime.lock() else {
                return;
            };
            let effects = rt.machine.step(WorkerEvent::ReleaseDemand, Self::now_ms());
            effects.iter().find_map(|e| match e {
                WorkerEffect::ArmIdleTimer { deadline_ms } => Some(*deadline_ms),
                _ => None,
            })
        };
        if let Some(deadline_ms) = deadline {
            self.arm_idle_timer(entry, session_id.clone(), deadline_ms);
        }
    }

    pub fn tool_started(&self, session_id: &SessionId) {
        if let Ok(guard) = self.sessions.read()
            && let Some(entry) = guard.get(session_id)
            && let Ok(mut rt) = entry.runtime.lock()
        {
            let effects = rt.machine.step(WorkerEvent::ToolStarted, Self::now_ms());
            if effects.iter().any(|e| matches!(e, WorkerEffect::CancelIdleTimer))
                && let Some(task) = rt.idle_task.take()
            {
                task.abort();
            }
        }
    }

    pub fn tool_finished(self: &Arc<Self>, session_id: &SessionId) {
        let entry = match self.sessions.read() {
            Ok(guard) => guard.get(session_id).cloned(),
            Err(_) => None,
        };
        let Some(entry) = entry else {
            return;
        };
        let deadline = {
            let Ok(mut rt) = entry.runtime.lock() else {
                return;
            };
            let effects = rt.machine.step(WorkerEvent::ToolFinished, Self::now_ms());
            effects.iter().find_map(|e| match e {
                WorkerEffect::ArmIdleTimer { deadline_ms } => Some(*deadline_ms),
                _ => None,
            })
        };
        if let Some(deadline_ms) = deadline {
            self.arm_idle_timer(entry, session_id.clone(), deadline_ms);
        }
    }

    /// Strict fencing check for every worker append or RPC.
    pub fn validate_append(&self, stamp: &FenceStamp) -> Result<(), FenceError> {
        let entry = self
            .sessions
            .read()
            .ok()
            .and_then(|g| g.get(&stamp.session_id).cloned());
        let Some(entry) = entry else {
            return Err(FenceError::NoActiveLease);
        };
        let Ok(rt) = entry.runtime.lock() else {
            return Err(FenceError::NoActiveLease);
        };
        rt.machine.check_fence(stamp)
    }

    /// Adopts an existing live worker process (metadata recovery) into a monotonic epoch.
    pub fn adopt_worker(
        self: &Arc<Self>,
        session_id: &SessionId,
        pid: u32,
        gen_id: u64,
        lease_token: String,
    ) -> Result<WorkerLease, WorkerSupervisorError> {
        if self.server_stopping.load(Ordering::Acquire) {
            return Err(WorkerSupervisorError::ServerStopping);
        }
        let entry = self.get_or_create_entry(session_id)?;
        let (lease, idle_deadline) = {
            let mut rt = entry
                .runtime
                .lock()
                .map_err(|_| WorkerSupervisorError::Internal("session lock poisoned".to_owned()))?;
            let effects = rt.machine.step(
                WorkerEvent::Adopt {
                    pid,
                    gen_id,
                    lease_token,
                },
                Self::now_ms(),
            );
            let idle = effects.iter().find_map(|e| match e {
                WorkerEffect::ArmIdleTimer { deadline_ms } => Some(*deadline_ms),
                _ => None,
            });
            (rt.machine.access().active_lease.clone(), idle)
        };
        if let Some(deadline_ms) = idle_deadline {
            self.arm_idle_timer(entry, session_id.clone(), deadline_ms);
        }
        lease.ok_or_else(|| WorkerSupervisorError::Internal("adoption did not produce active lease".to_owned()))
    }

    /// Explicit operator retry: resets crash budget and spawns a fresh epoch.
    pub async fn retry_worker(
        self: &Arc<Self>,
        session_id: &SessionId,
        required_gen: u64,
    ) -> Result<WorkerLease, WorkerSupervisorError> {
        if self.server_stopping.load(Ordering::Acquire) {
            return Err(WorkerSupervisorError::ServerStopping);
        }
        let entry = self.get_or_create_entry(session_id)?;
        let _op_guard = entry.op_lock.lock().await;

        let (effects, existing_lease) = {
            let mut rt = entry
                .runtime
                .lock()
                .map_err(|_| WorkerSupervisorError::Internal("session lock poisoned".to_owned()))?;
            let effects = rt
                .machine
                .step(WorkerEvent::ExplicitRetry { required_gen }, Self::now_ms());
            let lease = if matches!(rt.machine.access().state, WorkerLifecycleState::Ready { .. }) {
                rt.machine.access().active_lease.clone()
            } else {
                None
            };
            (effects, lease)
        };

        if let Some(lease) = existing_lease {
            return Ok(lease);
        }

        let Some((epoch, gen_id)) = effects.iter().find_map(|e| match e {
            WorkerEffect::Spawn { epoch, gen_id } => Some((*epoch, *gen_id)),
            _ => None,
        }) else {
            return Err(WorkerSupervisorError::Internal(
                "explicit retry did not schedule a spawn".to_owned(),
            ));
        };

        self.finish_spawn(&entry, session_id, epoch, gen_id).await
    }

    /// Drains and reaps a single session worker within `wait`.
    pub async fn stop_worker(
        &self,
        session_id: &SessionId,
        wait: Duration,
    ) -> Result<WorkerStatusEntry, WorkerSupervisorError> {
        let entry = self
            .sessions
            .read()
            .ok()
            .and_then(|g| g.get(session_id).cloned())
            .ok_or_else(|| WorkerSupervisorError::NotFound(session_id.as_str().to_owned()))?;

        let _op_guard = entry.op_lock.lock().await;
        let drain_target = {
            let mut rt = entry
                .runtime
                .lock()
                .map_err(|_| WorkerSupervisorError::Internal("session lock poisoned".to_owned()))?;
            if let Some(task) = rt.idle_task.take() {
                task.abort();
            }
            let _ = rt.machine.step(WorkerEvent::StopSession, Self::now_ms());
            rt.live_child
                .as_mut()
                .map(|c| (c.drain_tx.take(), c.exited_rx.clone(), c.pgid))
        };

        if let Some((drain_tx, mut exited_rx, pgid)) = drain_target {
            if let Some(tx) = drain_tx {
                let _ = tx.send(wait);
            } else {
                terminate_pgid_best_effort(pgid, Signal::KILL);
            }
            let _ = tokio::time::timeout(wait + Duration::from_secs(1), async {
                while !*exited_rx.borrow() {
                    if exited_rx.changed().await.is_err() {
                        break;
                    }
                }
            })
            .await;
        }

        let rt = entry
            .runtime
            .lock()
            .map_err(|_| WorkerSupervisorError::Internal("session lock poisoned".to_owned()))?;
        Ok(Self::snapshot_entry(&rt))
    }

    /// Clean server stop: drains all workers concurrently and escalates SIGTERM -> SIGKILL so zero orphans remain.
    pub async fn stop_all(&self, wait: Duration) -> StopAllReport {
        self.server_stopping.store(true, Ordering::Release);
        let entries: Vec<(SessionId, Arc<SessionEntry>)> = self
            .sessions
            .read()
            .map_or_default(|g| g.iter().map(|(k, v)| (k.clone(), Arc::clone(v))).collect());

        let mut waiters: Vec<(u32, i32, watch::Receiver<bool>)> = Vec::new();
        for (_sid, entry) in &entries {
            if let Ok(mut rt) = entry.runtime.lock() {
                if let Some(task) = rt.idle_task.take() {
                    task.abort();
                }
                let _ = rt.machine.step(WorkerEvent::ServerStop, Self::now_ms());
                if let Some(child) = rt.live_child.as_mut() {
                    if let Some(tx) = child.drain_tx.take() {
                        let _ = tx.send(wait);
                    }
                    waiters.push((child.pid, child.pgid, child.exited_rx.clone()));
                }
            }
        }

        let mut surviving_pids = Vec::new();
        for (pid, pgid, mut exited_rx) in waiters {
            let done = tokio::time::timeout(wait + Duration::from_secs(1), async {
                while !*exited_rx.borrow() {
                    if exited_rx.changed().await.is_err() {
                        break;
                    }
                }
            })
            .await;
            if done.is_err() || is_pid_alive(pid) {
                terminate_pgid_best_effort(pgid, Signal::KILL);
                tokio::time::sleep(Duration::from_millis(25)).await;
                if is_pid_alive(pid) {
                    surviving_pids.push(pid);
                }
            }
        }

        StopAllReport {
            stopped_sessions: entries.len(),
            surviving_pids,
        }
    }

    /// Returns a deterministic snapshot of all tracked session workers.
    pub fn status(&self) -> Vec<WorkerStatusEntry> {
        let mut out = Vec::new();
        if let Ok(guard) = self.sessions.read() {
            for entry in guard.values() {
                if let Ok(rt) = entry.runtime.lock() {
                    out.push(Self::snapshot_entry(&rt));
                }
            }
        }
        out.sort_by(|a, b| a.session_id.cmp(&b.session_id));
        out
    }

    pub fn handshake_traces(&self) -> Vec<HandshakeTrace> {
        self.traces.lock().map_or_default(|g| g.clone())
    }

    fn snapshot_entry(rt: &SessionRuntime) -> WorkerStatusEntry {
        let access = rt.machine.access();
        WorkerStatusEntry {
            session_id: access.session_id.as_str().to_owned(),
            state: access.state.as_str().to_owned(),
            pid: access.state.pid(),
            epoch: access.state.epoch().or(if access.current_epoch > 0 {
                Some(access.current_epoch)
            } else {
                None
            }),
            gen_id: access.active_gen_id,
            lease_id: access.active_lease.as_ref().map(|l| l.lease_token.clone()),
            demand: access.demand,
            active_tools: access.active_tools,
            crash_attempts: access.crash_attempts,
            reason: access.state.reason().map(ToOwned::to_owned),
        }
    }
}
