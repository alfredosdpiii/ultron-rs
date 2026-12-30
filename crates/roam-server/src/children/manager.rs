//! Scoped child-agent delegation manager: depth/concurrency enforcement,
//! strict authority narrowing, forked context isolation, timeout/failure
//! propagation, idempotent collect, restart reconciliation, and cascading cancel.

use super::store::ChildDelegationStore;
use super::types::{
    CancelChildResponse, CancelParentResponse, ChildDelegationError, ChildHandle, ChildLimits, ChildLineage,
    ChildProgressView, ChildResultRef, ChildState, ChildrenStatusView, ChildrenStoreSnapshot, CollectChildResponse,
    ReconcileReport, StartChildRequest,
};
use crate::identity::wall_now_ms;
use crate::session::SessionWorkspaceManager;
use std::collections::BTreeMap;
use std::future::Future;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;
use tokio::sync::watch;
use tokio::task::JoinHandle;

static CHILD_SEQ: AtomicU64 = AtomicU64::new(1);

struct ActiveTaskEntry {
    cancel_tx: watch::Sender<bool>,
    join_handle: Option<JoinHandle<()>>,
}

/// Coordinates scoped child conversations and durable lineage persistence.
pub struct ChildDelegationManager {
    store: ChildDelegationStore,
    state: RwLock<ChildrenStoreSnapshot>,
    tasks: RwLock<BTreeMap<String, ActiveTaskEntry>>,
    limits: ChildLimits,
    sessions: Option<Arc<SessionWorkspaceManager>>,
}

impl ChildDelegationManager {
    pub fn open(data_dir: &Path, sessions: Option<Arc<SessionWorkspaceManager>>) -> Result<Self, ChildDelegationError> {
        Self::open_with_limits(data_dir, sessions, ChildLimits::default())
    }

    pub fn open_with_limits(
        data_dir: &Path,
        sessions: Option<Arc<SessionWorkspaceManager>>,
        limits: ChildLimits,
    ) -> Result<Self, ChildDelegationError> {
        let store = ChildDelegationStore::open(data_dir)?;
        let mut snapshot = store.load()?;

        // Any child still marked Running on disk has no live worker after a process restart.
        let now_ms = wall_now_ms();
        let mut dirty = false;
        for handle in snapshot.handles.values_mut() {
            if handle.state == ChildState::Running {
                transition_to_terminal(
                    handle,
                    ChildState::Cancelled,
                    "reconciled orphaned child after server restart".to_owned(),
                    None,
                    Some("parent_restarted".to_owned()),
                    now_ms,
                );
                dirty = true;
            }
        }
        if dirty {
            store.save(&snapshot)?;
        }

        Ok(Self {
            store,
            state: RwLock::new(snapshot),
            tasks: RwLock::new(BTreeMap::new()),
            limits,
            sessions,
        })
    }

    pub fn limits(&self) -> ChildLimits {
        self.limits
    }

    pub fn sessions(&self) -> Option<&Arc<SessionWorkspaceManager>> {
        self.sessions.as_ref()
    }

    pub fn start_child(&self, req: StartChildRequest) -> Result<ChildHandle, ChildDelegationError> {
        req.validate()?;
        let mut guard = self.state.write().map_err(|_| ChildDelegationError::LockPoisoned)?;
        let (epoch, max_depth, depth) = self.enforce_limits(&mut guard, &req)?;

        let now_ms = wall_now_ms();
        let child_id = req
            .child_id
            .clone()
            .filter(|id| !id.trim().is_empty())
            .unwrap_or_else(|| format!("child-{now_ms}-{}", CHILD_SEQ.fetch_add(1, Ordering::Relaxed)));
        if guard.handles.contains_key(&child_id) {
            return Err(ChildDelegationError::InvalidRequest(format!(
                "child_id {child_id} already exists"
            )));
        }

        let lineage = ChildLineage::from_request(&req, depth, max_depth);
        let timeout_ms = req.timeout_ms.unwrap_or(self.limits.default_timeout_ms);
        let handle = ChildHandle::new(req, child_id, epoch, lineage, now_ms, timeout_ms);
        guard.handles.insert(handle.child_id.clone(), handle.clone());
        self.store.save(&guard)?;
        drop(guard);

        self.register_idle_task(&handle.child_id);
        Ok(handle)
    }

    fn enforce_limits(
        &self,
        guard: &mut ChildrenStoreSnapshot,
        req: &StartChildRequest,
    ) -> Result<(u64, u32, u32), ChildDelegationError> {
        let parent_id = req.parent_session_id.trim();
        if guard.cancelled_parents.contains(parent_id) {
            return Err(ChildDelegationError::ParentCancelled {
                parent_session_id: parent_id.to_owned(),
            });
        }
        let current_epoch = *guard.parent_epochs.get(parent_id).unwrap_or(&1);
        let requested_epoch = req.lease_epoch.unwrap_or(current_epoch);
        if requested_epoch < current_epoch {
            return Err(ChildDelegationError::StaleLeaseEpoch {
                parent_session_id: parent_id.to_owned(),
                provided: requested_epoch,
                current: current_epoch,
            });
        }
        guard.parent_epochs.insert(parent_id.to_owned(), requested_epoch);

        let max_depth = req
            .max_depth
            .map_or(self.limits.max_depth, |d| d.min(self.limits.max_depth));
        let depth = req.parent_depth.saturating_add(1);
        if depth > max_depth {
            return Err(ChildDelegationError::DepthLimitExceeded { depth, max_depth });
        }

        let active = guard
            .handles
            .values()
            .filter(|h| h.parent_session_id == parent_id && h.state == ChildState::Running)
            .count();
        if active >= self.limits.max_concurrent_per_parent {
            return Err(ChildDelegationError::ConcurrencyLimitExceeded {
                parent_session_id: parent_id.to_owned(),
                active,
                limit: self.limits.max_concurrent_per_parent,
            });
        }
        Ok((requested_epoch, max_depth, depth))
    }

    fn register_idle_task(&self, child_id: &str) {
        let (cancel_tx, _cancel_rx) = watch::channel(false);
        if let Ok(mut tasks) = self.tasks.write() {
            tasks.insert(
                child_id.to_owned(),
                ActiveTaskEntry {
                    cancel_tx,
                    join_handle: None,
                },
            );
        }
    }

    pub fn spawn_child_task<F, Fut>(
        self: &Arc<Self>,
        child_id: &str,
        timeout: Option<Duration>,
        work: F,
    ) -> Result<(), ChildDelegationError>
    where
        F: FnOnce(watch::Receiver<bool>) -> Fut + Send + 'static,
        Fut: Future<Output = Result<(String, Option<String>), String>> + Send + 'static,
    {
        let (cancel_tx, cancel_rx) = watch::channel(false);
        let mgr = Arc::clone(self);
        let cid = child_id.to_owned();

        let join_handle = tokio::spawn(async move {
            let outcome = run_child_future(cancel_rx, timeout, work).await;
            mgr.apply_task_outcome(&cid, outcome);
            mgr.remove_task_entry(&cid);
        });

        let mut tasks = self.tasks.write().map_err(|_| ChildDelegationError::LockPoisoned)?;
        tasks.insert(
            child_id.to_owned(),
            ActiveTaskEntry {
                cancel_tx,
                join_handle: Some(join_handle),
            },
        );
        Ok(())
    }

    fn apply_task_outcome(&self, cid: &str, outcome: TaskOutcome) {
        let result = match outcome {
            TaskOutcome::Completed(summary, output_ref) => self.complete_child(cid, summary, output_ref),
            TaskOutcome::Failed(err) => self.fail_child(cid, err),
            TaskOutcome::TimedOut(ms) => self.timeout_child(cid, ms),
            TaskOutcome::Cancelled => self
                .cancel_child(cid, Some("task cancelled".to_owned()))
                .and_then(|_| self.get_child(cid)),
        };
        if result.is_err() {
            // Child may have already transitioned concurrently.
        }
    }

    pub fn set_active_tool(&self, child_id: &str, tool_name: Option<String>) -> Result<(), ChildDelegationError> {
        let mut guard = self.state.write().map_err(|_| ChildDelegationError::LockPoisoned)?;
        let handle = guard
            .handles
            .get_mut(child_id)
            .ok_or_else(|| ChildDelegationError::ChildNotFound(child_id.to_owned()))?;
        if handle.state.is_terminal() {
            return Ok(());
        }
        handle.active_tool_call = tool_name;
        handle.updated_at_ms = wall_now_ms();
        self.store.save(&guard)
    }

    pub fn update_progress(&self, child_id: &str, note: String) -> Result<ChildHandle, ChildDelegationError> {
        let mut guard = self.state.write().map_err(|_| ChildDelegationError::LockPoisoned)?;
        let handle = guard
            .handles
            .get_mut(child_id)
            .ok_or_else(|| ChildDelegationError::ChildNotFound(child_id.to_owned()))?;
        if handle.state.is_terminal() {
            return Ok(handle.clone());
        }
        handle.progress_note = Some(note);
        handle.updated_at_ms = wall_now_ms();
        let out = handle.clone();
        self.store.save(&guard)?;
        Ok(out)
    }

    pub fn complete_child(
        &self,
        child_id: &str,
        summary: String,
        output_ref: Option<String>,
    ) -> Result<ChildHandle, ChildDelegationError> {
        self.finish_child(child_id, ChildState::Completed, summary, output_ref, None)
    }

    pub fn fail_child(&self, child_id: &str, error: String) -> Result<ChildHandle, ChildDelegationError> {
        self.finish_child(
            child_id,
            ChildState::Failed,
            format!("failed: {error}"),
            None,
            Some(error),
        )
    }

    pub fn timeout_child(&self, child_id: &str, elapsed_ms: u64) -> Result<ChildHandle, ChildDelegationError> {
        let msg = format!("child timed out after {elapsed_ms} ms");
        self.finish_child(child_id, ChildState::TimedOut, msg.clone(), None, Some(msg))
    }

    fn finish_child(
        &self,
        child_id: &str,
        state: ChildState,
        summary: String,
        output_ref: Option<String>,
        error: Option<String>,
    ) -> Result<ChildHandle, ChildDelegationError> {
        let mut guard = self.state.write().map_err(|_| ChildDelegationError::LockPoisoned)?;
        let handle = guard
            .handles
            .get_mut(child_id)
            .ok_or_else(|| ChildDelegationError::ChildNotFound(child_id.to_owned()))?;
        if handle.state.is_terminal() {
            return Ok(handle.clone());
        }
        transition_to_terminal(handle, state, summary, output_ref, error, wall_now_ms());
        let out = handle.clone();
        self.store.save(&guard)?;
        drop(guard);
        self.remove_task_entry(child_id);
        Ok(out)
    }

    pub fn check_timeouts(&self, now_ms: u64) -> Result<Vec<String>, ChildDelegationError> {
        let mut guard = self.state.write().map_err(|_| ChildDelegationError::LockPoisoned)?;
        let mut timed_out = Vec::new();
        for handle in guard.handles.values_mut() {
            if handle.state == ChildState::Running
                && let Some(deadline) = handle.deadline_ms
                && now_ms >= deadline
            {
                let elapsed = now_ms.saturating_sub(handle.created_at_ms);
                let msg = format!("child timed out after {elapsed} ms");
                transition_to_terminal(handle, ChildState::TimedOut, msg.clone(), None, Some(msg), now_ms);
                timed_out.push(handle.child_id.clone());
            }
        }
        if !timed_out.is_empty() {
            self.store.save(&guard)?;
        }
        drop(guard);
        for cid in &timed_out {
            self.abort_task_entry(cid);
        }
        Ok(timed_out)
    }

    pub fn get_child(&self, child_id: &str) -> Result<ChildHandle, ChildDelegationError> {
        let guard = self.state.read().map_err(|_| ChildDelegationError::LockPoisoned)?;
        guard
            .handles
            .get(child_id)
            .cloned()
            .ok_or_else(|| ChildDelegationError::ChildNotFound(child_id.to_owned()))
    }

    pub fn list_children(&self, parent_session_id: Option<&str>) -> Result<Vec<ChildHandle>, ChildDelegationError> {
        let guard = self.state.read().map_err(|_| ChildDelegationError::LockPoisoned)?;
        let mut list: Vec<ChildHandle> = guard
            .handles
            .values()
            .filter(|h| match parent_session_id {
                Some(pid) => h.parent_session_id == pid || h.lineage.ancestors.iter().any(|a| a == pid),
                None => true,
            })
            .cloned()
            .collect();
        list.sort_by_key(|h| (h.created_at_ms, h.child_id.clone()));
        Ok(list)
    }

    pub fn progress(&self, child_id: &str) -> Result<ChildProgressView, ChildDelegationError> {
        let handle = self.get_child(child_id)?;
        let elapsed_ms = handle
            .result_ref
            .as_ref()
            .map_or_else(|| wall_now_ms().saturating_sub(handle.created_at_ms), |r| r.elapsed_ms);
        Ok(ChildProgressView {
            child_id: handle.child_id,
            child_session_id: handle.child_session_id,
            parent_session_id: handle.parent_session_id,
            name: handle.name,
            state: handle.state,
            depth: handle.depth,
            max_depth: handle.max_depth,
            lease_epoch: handle.lease_epoch,
            elapsed_ms,
            scope_grants: handle.scope_grants,
            progress_note: handle.progress_note,
            active_tool_call: handle.active_tool_call,
            cost_notice: handle.cost_notice,
            result_ref: handle.result_ref,
        })
    }

    pub fn collect(&self, child_id: &str) -> Result<CollectChildResponse, ChildDelegationError> {
        let mut guard = self.state.write().map_err(|_| ChildDelegationError::LockPoisoned)?;
        let handle = guard
            .handles
            .get_mut(child_id)
            .ok_or_else(|| ChildDelegationError::ChildNotFound(child_id.to_owned()))?;
        if !handle.state.is_terminal() {
            return Err(ChildDelegationError::ChildStillRunning(child_id.to_owned()));
        }
        let result_ref = handle
            .result_ref
            .clone()
            .ok_or_else(|| ChildDelegationError::StorageIo(format!("terminal child {child_id} missing result_ref")))?;
        let idempotent_replay = handle.collect_count > 0;
        handle.collect_count = handle.collect_count.saturating_add(1);
        let resp = CollectChildResponse {
            child_id: handle.child_id.clone(),
            state: handle.state,
            result_ref,
            collect_count: handle.collect_count,
            idempotent_replay,
        };
        self.store.save(&guard)?;
        Ok(resp)
    }

    pub fn cancel_child(
        &self,
        child_id: &str,
        reason: Option<String>,
    ) -> Result<CancelChildResponse, ChildDelegationError> {
        let mut guard = self.state.write().map_err(|_| ChildDelegationError::LockPoisoned)?;
        let target = guard
            .handles
            .get(child_id)
            .cloned()
            .ok_or_else(|| ChildDelegationError::ChildNotFound(child_id.to_owned()))?;
        let target_session_id = target.child_session_id;

        let now_ms = wall_now_ms();
        let reason_text = reason.unwrap_or_else(|| "cancelled by caller".to_owned());
        let mut cancelled_ids = Vec::new();

        for handle in guard.handles.values_mut() {
            let is_target_or_descendant = handle.child_id == child_id
                || handle.parent_session_id == target_session_id
                || handle
                    .lineage
                    .ancestors
                    .iter()
                    .any(|a| a == &target_session_id || a == child_id);
            if is_target_or_descendant && handle.state == ChildState::Running {
                transition_to_terminal(
                    handle,
                    ChildState::Cancelled,
                    reason_text.clone(),
                    None,
                    Some("cancelled".to_owned()),
                    now_ms,
                );
                cancelled_ids.push(handle.child_id.clone());
            }
        }

        let already_terminal = cancelled_ids.is_empty();
        if !already_terminal {
            self.store.save(&guard)?;
        }
        let final_state = guard.handles.get(child_id).map_or(ChildState::Cancelled, |h| h.state);
        drop(guard);

        for cid in &cancelled_ids {
            self.abort_task_entry(cid);
        }

        Ok(CancelChildResponse {
            child_id: child_id.to_owned(),
            state: final_state,
            cancelled_ids,
            already_terminal,
        })
    }

    pub fn cancel_parent(
        &self,
        parent_session_id: &str,
        reason: Option<String>,
    ) -> Result<CancelParentResponse, ChildDelegationError> {
        let parent_id = parent_session_id.trim();
        if parent_id.is_empty() {
            return Err(ChildDelegationError::InvalidRequest(
                "parent_session_id must not be empty".to_owned(),
            ));
        }

        let mut guard = self.state.write().map_err(|_| ChildDelegationError::LockPoisoned)?;
        guard.cancelled_parents.insert(parent_id.to_owned());

        let now_ms = wall_now_ms();
        let reason_text = reason.unwrap_or_else(|| format!("parent session {parent_id} cancelled"));
        let mut cancelled_ids = Vec::new();

        for handle in guard.handles.values_mut() {
            if is_owned_by_parent(handle, parent_id) && handle.state == ChildState::Running {
                transition_to_terminal(
                    handle,
                    ChildState::Cancelled,
                    reason_text.clone(),
                    None,
                    Some("parent_cancelled".to_owned()),
                    now_ms,
                );
                cancelled_ids.push(handle.child_id.clone());
            }
        }

        let remaining_running = guard
            .handles
            .values()
            .filter(|h| is_owned_by_parent(h, parent_id) && h.state == ChildState::Running)
            .count();

        self.store.save(&guard)?;
        drop(guard);

        for cid in &cancelled_ids {
            self.abort_task_entry(cid);
        }

        Ok(CancelParentResponse {
            parent_session_id: parent_id.to_owned(),
            cancelled_ids,
            remaining_running,
        })
    }

    pub fn reconcile_parent_restart(
        &self,
        parent_session_id: &str,
        new_lease_epoch: u64,
    ) -> Result<ReconcileReport, ChildDelegationError> {
        let parent_id = parent_session_id.trim();
        if parent_id.is_empty() {
            return Err(ChildDelegationError::InvalidRequest(
                "parent_session_id must not be empty".to_owned(),
            ));
        }

        let mut guard = self.state.write().map_err(|_| ChildDelegationError::LockPoisoned)?;
        let current_epoch = *guard.parent_epochs.get(parent_id).unwrap_or(&1);
        let next_epoch = new_lease_epoch.max(current_epoch.saturating_add(1));
        guard.parent_epochs.insert(parent_id.to_owned(), next_epoch);
        guard.cancelled_parents.remove(parent_id);

        let now_ms = wall_now_ms();
        let mut reconciled_ids = Vec::new();
        for handle in guard.handles.values_mut() {
            if is_owned_by_parent(handle, parent_id)
                && handle.state == ChildState::Running
                && handle.lease_epoch < next_epoch
            {
                transition_to_terminal(
                    handle,
                    ChildState::Cancelled,
                    format!("reconciled orphaned child on parent restart (epoch {next_epoch})"),
                    None,
                    Some("parent_restarted".to_owned()),
                    now_ms,
                );
                reconciled_ids.push(handle.child_id.clone());
            }
        }

        let remaining_running = guard
            .handles
            .values()
            .filter(|h| h.parent_session_id == parent_id && h.state == ChildState::Running)
            .count();

        self.store.save(&guard)?;
        drop(guard);

        for cid in &reconciled_ids {
            self.abort_task_entry(cid);
        }

        Ok(ReconcileReport {
            parent_session_id: parent_id.to_owned(),
            lease_epoch: next_epoch,
            reconciled_ids,
            remaining_running,
        })
    }

    pub fn status(&self) -> Result<ChildrenStatusView, ChildDelegationError> {
        let guard = self.state.read().map_err(|_| ChildDelegationError::LockPoisoned)?;
        let active_tasks = self.tasks.read().map_or(0, |t| t.len());
        let total_children = guard.handles.len();
        let active_running = guard
            .handles
            .values()
            .filter(|h| h.state == ChildState::Running)
            .count();
        let orphan_running = guard
            .handles
            .values()
            .filter(|h| {
                h.state == ChildState::Running
                    && (guard.cancelled_parents.contains(&h.parent_session_id)
                        || guard.cancelled_parents.contains(&h.lineage.root_session_id))
            })
            .count();
        Ok(ChildrenStatusView {
            total_children,
            active_running,
            active_tasks,
            orphan_running,
        })
    }

    pub async fn shutdown_all(&self) {
        let entries: Vec<ActiveTaskEntry> = match self.tasks.write() {
            Ok(mut tasks) => std::mem::take(&mut *tasks).into_values().collect(),
            Err(_) => Vec::new(),
        };
        for entry in entries {
            let _sent = entry.cancel_tx.send(true);
            if let Some(handle) = entry.join_handle {
                handle.abort();
            }
        }
        if let Ok(mut guard) = self.state.write() {
            let now_ms = wall_now_ms();
            let mut dirty = false;
            for handle in guard.handles.values_mut() {
                if handle.state == ChildState::Running {
                    transition_to_terminal(
                        handle,
                        ChildState::Cancelled,
                        "server shutting down".to_owned(),
                        None,
                        Some("server_shutdown".to_owned()),
                        now_ms,
                    );
                    dirty = true;
                }
            }
            if dirty && self.store.save(&guard).is_err() {
                // Best-effort flush during shutdown.
            }
        }
    }

    fn remove_task_entry(&self, child_id: &str) {
        if let Ok(mut tasks) = self.tasks.write() {
            tasks.remove(child_id);
        }
    }

    fn abort_task_entry(&self, child_id: &str) {
        let removed = match self.tasks.write() {
            Ok(mut tasks) => tasks.remove(child_id),
            Err(_) => None,
        };
        if let Some(entry) = removed {
            let _sent = entry.cancel_tx.send(true);
            if let Some(handle) = entry.join_handle {
                handle.abort();
            }
        }
    }
}

enum TaskOutcome {
    Completed(String, Option<String>),
    Failed(String),
    TimedOut(u64),
    Cancelled,
}

async fn run_child_future<F, Fut>(cancel_rx: watch::Receiver<bool>, timeout: Option<Duration>, work: F) -> TaskOutcome
where
    F: FnOnce(watch::Receiver<bool>) -> Fut + Send + 'static,
    Fut: Future<Output = Result<(String, Option<String>), String>> + Send + 'static,
{
    let mut cancel_wait = cancel_rx.clone();
    let exec = work(cancel_rx);
    let wait_cancel = async move {
        while !*cancel_wait.borrow() {
            if cancel_wait.changed().await.is_err() {
                break;
            }
        }
    };
    let Some(dur) = timeout else {
        return tokio::select! {
            biased;
            () = wait_cancel => TaskOutcome::Cancelled,
            res = exec => map_work_result(res),
        };
    };
    tokio::select! {
        biased;
        () = wait_cancel => TaskOutcome::Cancelled,
        timed = tokio::time::timeout(dur, exec) => match timed {
            Ok(res) => map_work_result(res),
            Err(_) => TaskOutcome::TimedOut(dur.as_millis() as u64),
        }
    }
}

fn map_work_result(res: Result<(String, Option<String>), String>) -> TaskOutcome {
    match res {
        Ok((summary, output_ref)) => TaskOutcome::Completed(summary, output_ref),
        Err(err) => TaskOutcome::Failed(err),
    }
}

fn is_owned_by_parent(handle: &ChildHandle, parent_id: &str) -> bool {
    handle.parent_session_id == parent_id
        || handle.lineage.root_session_id == parent_id
        || handle.lineage.ancestors.iter().any(|a| a == parent_id)
}

fn transition_to_terminal(
    handle: &mut ChildHandle,
    state: ChildState,
    summary: String,
    output_ref: Option<String>,
    error: Option<String>,
    now_ms: u64,
) {
    let elapsed_ms = now_ms.saturating_sub(handle.created_at_ms);
    let result_id = format!("res-{}", handle.child_id);
    handle.state = state;
    handle.active_tool_call = None;
    handle.progress_note = Some(summary.clone());
    handle.updated_at_ms = now_ms;
    handle.result_ref = Some(ChildResultRef {
        result_id,
        child_id: handle.child_id.clone(),
        child_session_id: handle.child_session_id.clone(),
        status: state,
        summary,
        output_ref,
        error,
        finished_at_ms: now_ms,
        elapsed_ms,
    });
}
