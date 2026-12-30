use super::state::{FenceError, FenceStamp, SessionAccess, WorkerLease, WorkerLifecycleState, WorkerPolicy};
use crate::SessionId;

/// Deterministic input events driving `SessionWorkerMachine`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WorkerEvent {
    Ensure {
        required_gen: u64,
    },
    Adopt {
        pid: u32,
        gen_id: u64,
        lease_token: String,
    },
    ChildSpawned {
        epoch: u64,
        pid: u32,
    },
    HandshakeReady {
        epoch: u64,
        pid: u32,
        gen_id: u64,
        lease_token: String,
    },
    ReleaseDemand,
    ToolStarted,
    ToolFinished,
    TimerTick,
    ChildExited {
        epoch: u64,
        pid: u32,
        reason: String,
    },
    ExplicitRetry {
        required_gen: u64,
    },
    StopSession,
    ServerStop,
    DrainTimeout,
    ValidateAppend(FenceStamp),
}

/// Side effects emitted by `SessionWorkerMachine::step` for the supervisor runtime to execute.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WorkerEffect {
    Spawn { epoch: u64, gen_id: u64 },
    SendDrain { epoch: u64, pid: u32 },
    ForceKill { epoch: u64, pid: u32 },
    ArmIdleTimer { deadline_ms: u64 },
    CancelIdleTimer,
    ArmBackoffTimer { ready_at_ms: u64 },
    AppendAccepted { epoch: u64 },
    AppendRejected(FenceError),
}

/// Pure, fake-clock-testable state machine for a single session's worker ownership.
#[derive(Clone, Debug)]
pub struct SessionWorkerMachine {
    access: SessionAccess,
    policy: WorkerPolicy,
}

impl SessionWorkerMachine {
    pub fn new(session_id: SessionId, policy: WorkerPolicy) -> Self {
        Self {
            access: SessionAccess::new(session_id),
            policy,
        }
    }

    pub fn access(&self) -> &SessionAccess {
        &self.access
    }

    pub fn policy(&self) -> &WorkerPolicy {
        &self.policy
    }

    pub fn check_fence(&self, stamp: &FenceStamp) -> Result<(), FenceError> {
        self.access.check_fence(stamp)
    }

    pub fn step(&mut self, event: WorkerEvent, now_ms: u64) -> Vec<WorkerEffect> {
        match event {
            WorkerEvent::Ensure { required_gen } => self.on_ensure(required_gen, now_ms),
            WorkerEvent::Adopt {
                pid,
                gen_id,
                lease_token,
            } => self.on_adopt(pid, gen_id, lease_token, now_ms),
            WorkerEvent::ChildSpawned { epoch, pid } => {
                self.on_child_spawned(epoch, pid);
                Vec::new()
            }
            WorkerEvent::HandshakeReady {
                epoch,
                pid,
                gen_id,
                lease_token,
            } => self.on_handshake_ready(epoch, pid, gen_id, lease_token, now_ms),
            WorkerEvent::ReleaseDemand => self.on_release_demand(now_ms),
            WorkerEvent::ToolStarted => self.on_tool_started(),
            WorkerEvent::ToolFinished => self.on_tool_finished(now_ms),
            WorkerEvent::TimerTick => self.on_timer_tick(now_ms),
            WorkerEvent::ChildExited { epoch, pid, reason } => self.on_child_exited(epoch, pid, reason, now_ms),
            WorkerEvent::ExplicitRetry { required_gen } => self.on_explicit_retry(required_gen, now_ms),
            WorkerEvent::StopSession => self.on_stop_session(now_ms),
            WorkerEvent::ServerStop => self.on_server_stop(now_ms),
            WorkerEvent::DrainTimeout => self.on_drain_timeout(),
            WorkerEvent::ValidateAppend(stamp) => match self.access.check_fence(&stamp) {
                Ok(()) => vec![WorkerEffect::AppendAccepted { epoch: stamp.epoch }],
                Err(err) => vec![WorkerEffect::AppendRejected(err)],
            },
        }
    }

    fn spawn_new_epoch(&mut self, gen_id: u64, now_ms: u64) -> Vec<WorkerEffect> {
        self.access.current_epoch = self.access.current_epoch.saturating_add(1);
        let epoch = self.access.current_epoch;
        self.access.state = WorkerLifecycleState::Starting { epoch, pid: 0 };
        self.access.active_lease = None;
        self.access.active_gen_id = Some(gen_id);
        self.access.pending_gen_id = None;
        self.access.idle_deadline_ms = None;
        self.access.drain_deadline_ms = None;
        self.access.backoff_until_ms = None;
        self.access.startup_deadline_ms = Some(now_ms.saturating_add(self.policy.startup_timeout_ms));
        vec![WorkerEffect::Spawn { epoch, gen_id }]
    }

    fn begin_drain(&mut self, epoch: u64, pid: u32, now_ms: u64) -> Vec<WorkerEffect> {
        self.access.state = WorkerLifecycleState::Draining { epoch, pid };
        self.access.active_lease = None;
        self.access.idle_deadline_ms = None;
        self.access.startup_deadline_ms = None;
        self.access.drain_deadline_ms = Some(now_ms.saturating_add(self.policy.drain_timeout_ms));
        vec![WorkerEffect::SendDrain { epoch, pid }]
    }

    fn maybe_arm_idle(&mut self, now_ms: u64) -> Vec<WorkerEffect> {
        if matches!(self.access.state, WorkerLifecycleState::Ready { .. })
            && self.access.demand == 0
            && self.access.active_tools == 0
        {
            let deadline_ms = now_ms.saturating_add(self.policy.idle_timeout_ms);
            self.access.idle_deadline_ms = Some(deadline_ms);
            vec![WorkerEffect::ArmIdleTimer { deadline_ms }]
        } else {
            Vec::new()
        }
    }

    fn cancel_idle(&mut self) -> Vec<WorkerEffect> {
        if self.access.idle_deadline_ms.take().is_some() {
            vec![WorkerEffect::CancelIdleTimer]
        } else {
            Vec::new()
        }
    }

    fn on_ensure(&mut self, required_gen: u64, now_ms: u64) -> Vec<WorkerEffect> {
        if self.access.server_stopping {
            return Vec::new();
        }
        self.access.demand = self.access.demand.saturating_add(1);
        let mut effects = self.cancel_idle();

        match self.access.state.clone() {
            WorkerLifecycleState::Stopped => {
                effects.extend(self.spawn_new_epoch(required_gen, now_ms));
            }
            WorkerLifecycleState::Starting { .. } => {
                // Single-flight: coalesce onto the in-flight spawn; record pending gen if mismatched.
                if self.access.active_gen_id != Some(required_gen) {
                    self.access.pending_gen_id = Some(required_gen);
                }
            }
            WorkerLifecycleState::Ready { epoch, pid, gen_id, .. } => {
                if gen_id != required_gen {
                    self.access.pending_gen_id = Some(required_gen);
                    effects.extend(self.begin_drain(epoch, pid, now_ms));
                }
            }
            WorkerLifecycleState::Draining { .. } => {
                self.access.pending_gen_id = Some(required_gen);
            }
            WorkerLifecycleState::Crashed { .. } => {
                let backoff_ready = self.access.backoff_until_ms.is_none_or(|ready_at| now_ms >= ready_at);
                if backoff_ready {
                    effects.extend(self.spawn_new_epoch(required_gen, now_ms));
                } else {
                    self.access.pending_gen_id = Some(required_gen);
                }
            }
            WorkerLifecycleState::Exhausted { .. } => {
                // Remains exhausted until an explicit retry resets the crash budget.
            }
        }
        effects
    }

    fn on_adopt(&mut self, pid: u32, gen_id: u64, lease_token: String, now_ms: u64) -> Vec<WorkerEffect> {
        if self.access.server_stopping || pid == 0 {
            return Vec::new();
        }
        if !matches!(self.access.state, WorkerLifecycleState::Stopped) {
            return Vec::new();
        }
        self.access.current_epoch = self.access.current_epoch.saturating_add(1);
        let epoch = self.access.current_epoch;
        let lease = WorkerLease {
            session_id: self.access.session_id.clone(),
            epoch,
            lease_token: lease_token.clone(),
            gen_id,
            pid,
            issued_at_ms: now_ms,
        };
        self.access.state = WorkerLifecycleState::Ready {
            epoch,
            pid,
            gen_id,
            lease_id: lease_token,
        };
        self.access.active_lease = Some(lease);
        self.access.active_gen_id = Some(gen_id);
        self.access.pending_gen_id = None;
        self.access.startup_deadline_ms = None;
        self.access.drain_deadline_ms = None;
        self.access.backoff_until_ms = None;
        self.maybe_arm_idle(now_ms)
    }

    fn on_child_spawned(&mut self, epoch: u64, pid: u32) {
        if let WorkerLifecycleState::Starting {
            epoch: cur_epoch,
            pid: cur_pid,
        } = &mut self.access.state
            && *cur_epoch == epoch
        {
            *cur_pid = pid;
        }
    }

    fn on_handshake_ready(
        &mut self,
        epoch: u64,
        pid: u32,
        gen_id: u64,
        lease_token: String,
        now_ms: u64,
    ) -> Vec<WorkerEffect> {
        let WorkerLifecycleState::Starting { epoch: cur_epoch, .. } = self.access.state else {
            return Vec::new();
        };
        if cur_epoch != epoch || self.access.server_stopping {
            return Vec::new();
        }
        self.access.startup_deadline_ms = None;

        if let Some(pending) = self.access.pending_gen_id
            && pending != gen_id
        {
            return self.begin_drain(epoch, pid, now_ms);
        }

        let lease = WorkerLease {
            session_id: self.access.session_id.clone(),
            epoch,
            lease_token: lease_token.clone(),
            gen_id,
            pid,
            issued_at_ms: now_ms,
        };
        self.access.state = WorkerLifecycleState::Ready {
            epoch,
            pid,
            gen_id,
            lease_id: lease_token,
        };
        self.access.active_lease = Some(lease);
        self.access.active_gen_id = Some(gen_id);
        self.access.pending_gen_id = None;
        self.maybe_arm_idle(now_ms)
    }

    fn on_release_demand(&mut self, now_ms: u64) -> Vec<WorkerEffect> {
        self.access.demand = self.access.demand.saturating_sub(1);
        self.maybe_arm_idle(now_ms)
    }

    fn on_tool_started(&mut self) -> Vec<WorkerEffect> {
        self.access.active_tools = self.access.active_tools.saturating_add(1);
        self.cancel_idle()
    }

    fn on_tool_finished(&mut self, now_ms: u64) -> Vec<WorkerEffect> {
        self.access.active_tools = self.access.active_tools.saturating_sub(1);
        self.maybe_arm_idle(now_ms)
    }

    fn on_timer_tick(&mut self, now_ms: u64) -> Vec<WorkerEffect> {
        let mut effects = Vec::new();

        if let Some(deadline) = self.access.drain_deadline_ms
            && now_ms >= deadline
            && let WorkerLifecycleState::Draining { epoch, pid } = self.access.state
        {
            self.access.drain_deadline_ms = None;
            effects.push(WorkerEffect::ForceKill { epoch, pid });
            return effects;
        }

        if let Some(deadline) = self.access.startup_deadline_ms
            && now_ms >= deadline
            && let WorkerLifecycleState::Starting { epoch, pid } = self.access.state
        {
            self.access.startup_deadline_ms = None;
            effects.push(WorkerEffect::ForceKill { epoch, pid });
            return effects;
        }

        if let Some(deadline) = self.access.idle_deadline_ms
            && now_ms >= deadline
        {
            self.access.idle_deadline_ms = None;
            if let WorkerLifecycleState::Ready { epoch, pid, .. } = self.access.state
                && self.access.demand == 0
                && self.access.active_tools == 0
            {
                effects.extend(self.begin_drain(epoch, pid, now_ms));
                return effects;
            }
        }

        if let Some(ready_at) = self.access.backoff_until_ms
            && now_ms >= ready_at
            && !self.access.server_stopping
            && matches!(self.access.state, WorkerLifecycleState::Crashed { .. })
        {
            self.access.backoff_until_ms = None;
            if self.access.demand > 0 || self.access.pending_gen_id.is_some() {
                let gen_id = self.access.pending_gen_id.or(self.access.active_gen_id).unwrap_or(1);
                effects.extend(self.spawn_new_epoch(gen_id, now_ms));
            }
        }

        effects
    }

    fn on_child_exited(&mut self, epoch: u64, _pid: u32, reason: String, now_ms: u64) -> Vec<WorkerEffect> {
        let Some(cur_epoch) = self.access.state.epoch() else {
            return Vec::new();
        };
        if cur_epoch != epoch {
            return Vec::new();
        }

        self.access.active_lease = None;
        self.access.active_tools = 0;
        self.access.idle_deadline_ms = None;
        self.access.startup_deadline_ms = None;
        self.access.drain_deadline_ms = None;

        if matches!(self.access.state, WorkerLifecycleState::Draining { .. }) {
            if !self.access.server_stopping
                && let Some(next_gen) = self.access.pending_gen_id.take()
            {
                return self.spawn_new_epoch(next_gen, now_ms);
            }
            self.access.state = WorkerLifecycleState::Stopped;
            self.access.pending_gen_id = None;
            return Vec::new();
        }

        if self.access.server_stopping {
            self.access.state = WorkerLifecycleState::Stopped;
            return Vec::new();
        }

        // Reset rapid-crash counter if the previous crash was outside the configured crash window.
        if let Some(prev_ms) = self.access.last_crash_ms
            && now_ms.saturating_sub(prev_ms) > self.policy.crash_window_ms
        {
            self.access.crash_attempts = 0;
        }
        self.access.crash_attempts = self.access.crash_attempts.saturating_add(1);
        self.access.last_crash_ms = Some(now_ms);
        let attempts = self.access.crash_attempts;

        if attempts >= self.policy.max_crash_attempts {
            self.access.backoff_until_ms = None;
            self.access.state = WorkerLifecycleState::Exhausted { attempts, reason };
            return Vec::new();
        }

        let next_backoff_ms = self.policy.backoff_for_attempt(attempts);
        let ready_at_ms = now_ms.saturating_add(next_backoff_ms);
        self.access.backoff_until_ms = Some(ready_at_ms);
        self.access.state = WorkerLifecycleState::Crashed {
            attempts,
            next_backoff_ms,
            reason,
        };
        vec![WorkerEffect::ArmBackoffTimer { ready_at_ms }]
    }

    fn on_explicit_retry(&mut self, required_gen: u64, now_ms: u64) -> Vec<WorkerEffect> {
        if self.access.server_stopping {
            return Vec::new();
        }
        self.access.crash_attempts = 0;
        self.access.last_crash_ms = None;
        self.access.backoff_until_ms = None;
        if self.access.demand == 0 {
            self.access.demand = 1;
        }
        match self.access.state.clone() {
            WorkerLifecycleState::Stopped
            | WorkerLifecycleState::Crashed { .. }
            | WorkerLifecycleState::Exhausted { .. } => self.spawn_new_epoch(required_gen, now_ms),
            WorkerLifecycleState::Ready { epoch, pid, gen_id, .. } => {
                if gen_id == required_gen {
                    self.cancel_idle()
                } else {
                    self.access.pending_gen_id = Some(required_gen);
                    self.begin_drain(epoch, pid, now_ms)
                }
            }
            WorkerLifecycleState::Starting { .. } | WorkerLifecycleState::Draining { .. } => {
                self.access.pending_gen_id = Some(required_gen);
                Vec::new()
            }
        }
    }

    fn on_stop_session(&mut self, now_ms: u64) -> Vec<WorkerEffect> {
        self.access.pending_gen_id = None;
        self.access.backoff_until_ms = None;
        match self.access.state.clone() {
            WorkerLifecycleState::Starting { epoch, pid } | WorkerLifecycleState::Ready { epoch, pid, .. } => {
                self.begin_drain(epoch, pid, now_ms)
            }
            WorkerLifecycleState::Draining { .. }
            | WorkerLifecycleState::Stopped
            | WorkerLifecycleState::Crashed { .. }
            | WorkerLifecycleState::Exhausted { .. } => Vec::new(),
        }
    }

    fn on_server_stop(&mut self, now_ms: u64) -> Vec<WorkerEffect> {
        self.access.server_stopping = true;
        self.access.pending_gen_id = None;
        self.access.backoff_until_ms = None;
        match self.access.state.clone() {
            WorkerLifecycleState::Starting { epoch, pid } | WorkerLifecycleState::Ready { epoch, pid, .. } => {
                self.begin_drain(epoch, pid, now_ms)
            }
            WorkerLifecycleState::Draining { .. }
            | WorkerLifecycleState::Stopped
            | WorkerLifecycleState::Crashed { .. }
            | WorkerLifecycleState::Exhausted { .. } => Vec::new(),
        }
    }

    fn on_drain_timeout(&mut self) -> Vec<WorkerEffect> {
        if let WorkerLifecycleState::Draining { epoch, pid } = self.access.state {
            self.access.drain_deadline_ms = None;
            vec![WorkerEffect::ForceKill { epoch, pid }]
        } else {
            Vec::new()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sid(name: &str) -> SessionId {
        match name.parse() {
            Ok(id) => id,
            Err(err) => panic!("valid test session id: {err}"),
        }
    }

    fn fast_policy() -> WorkerPolicy {
        WorkerPolicy {
            idle_timeout_ms: 1_000,
            startup_timeout_ms: 5_000,
            drain_timeout_ms: 500,
            max_crash_attempts: 3,
            initial_backoff_ms: 100,
            max_backoff_ms: 1_000,
            crash_window_ms: 60_000,
        }
    }

    #[test]
    fn single_flight_ensure_coalesces_concurrent_opens() {
        let mut m = SessionWorkerMachine::new(sid("sess-a"), fast_policy());
        let e1 = m.step(WorkerEvent::Ensure { required_gen: 1 }, 100);
        assert_eq!(e1, vec![WorkerEffect::Spawn { epoch: 1, gen_id: 1 }]);
        let e2 = m.step(WorkerEvent::Ensure { required_gen: 1 }, 101);
        assert!(e2.is_empty());
        assert_eq!(m.access().current_epoch, 1);
        assert_eq!(m.access().demand, 2);
    }

    #[test]
    fn idle_stop_respects_late_demand_and_active_tools() {
        let mut m = SessionWorkerMachine::new(sid("sess-idle"), fast_policy());
        let _ = m.step(WorkerEvent::Ensure { required_gen: 1 }, 0);
        let _ = m.step(WorkerEvent::ChildSpawned { epoch: 1, pid: 101 }, 10);
        let _ = m.step(
            WorkerEvent::HandshakeReady {
                epoch: 1,
                pid: 101,
                gen_id: 1,
                lease_token: "tok-1".to_owned(),
            },
            20,
        );

        // Active tool blocks idle timer even when demand drops to 0.
        let _ = m.step(WorkerEvent::ToolStarted, 30);
        let eff = m.step(WorkerEvent::ReleaseDemand, 40);
        assert!(eff.is_empty());
        assert!(m.access().idle_deadline_ms.is_none());

        // Tool finishes -> idle timer arms at 50 + 1000 = 1050.
        let eff = m.step(WorkerEvent::ToolFinished, 50);
        assert_eq!(eff, vec![WorkerEffect::ArmIdleTimer { deadline_ms: 1050 }]);

        // Late demand cancels idle timer before expiry.
        let eff = m.step(WorkerEvent::Ensure { required_gen: 1 }, 900);
        assert_eq!(eff, vec![WorkerEffect::CancelIdleTimer]);
        assert!(m.step(WorkerEvent::TimerTick, 1100).is_empty());
        assert!(matches!(m.access().state, WorkerLifecycleState::Ready { .. }));

        // Drop demand again and let timer expire -> drains.
        let _ = m.step(WorkerEvent::ReleaseDemand, 1200);
        let eff = m.step(WorkerEvent::TimerTick, 2200);
        assert_eq!(eff, vec![WorkerEffect::SendDrain { epoch: 1, pid: 101 }]);
        assert!(matches!(
            m.access().state,
            WorkerLifecycleState::Draining { epoch: 1, pid: 101 }
        ));
    }

    #[test]
    fn incompatible_generation_drains_and_respawns_and_fences_old_epoch() {
        let mut m = SessionWorkerMachine::new(sid("sess-gen"), fast_policy());
        let _ = m.step(WorkerEvent::Ensure { required_gen: 1 }, 0);
        let _ = m.step(
            WorkerEvent::HandshakeReady {
                epoch: 1,
                pid: 201,
                gen_id: 1,
                lease_token: "tok-1".to_owned(),
            },
            10,
        );
        let old_stamp = FenceStamp {
            session_id: sid("sess-gen"),
            epoch: 1,
            lease_token: "tok-1".to_owned(),
        };
        assert!(m.check_fence(&old_stamp).is_ok());

        // Incompatible gen=2 triggers drain.
        let eff = m.step(WorkerEvent::Ensure { required_gen: 2 }, 20);
        assert_eq!(eff, vec![WorkerEffect::SendDrain { epoch: 1, pid: 201 }]);
        // Draining epoch is immediately fenced out.
        assert_eq!(m.check_fence(&old_stamp), Err(FenceError::DrainingEpoch { epoch: 1 }));

        // Old child exits -> spawns epoch 2 for gen 2.
        let eff = m.step(
            WorkerEvent::ChildExited {
                epoch: 1,
                pid: 201,
                reason: "drained".to_owned(),
            },
            30,
        );
        assert_eq!(eff, vec![WorkerEffect::Spawn { epoch: 2, gen_id: 2 }]);
        let _ = m.step(
            WorkerEvent::HandshakeReady {
                epoch: 2,
                pid: 202,
                gen_id: 2,
                lease_token: "tok-2".to_owned(),
            },
            40,
        );
        assert_eq!(
            m.check_fence(&old_stamp),
            Err(FenceError::SupersededEpoch {
                presented: 1,
                current: 2
            })
        );
        let new_stamp = FenceStamp {
            session_id: sid("sess-gen"),
            epoch: 2,
            lease_token: "tok-2".to_owned(),
        };
        assert!(m.check_fence(&new_stamp).is_ok());
    }

    #[test]
    fn crash_budget_exhausts_and_explicit_retry_resets() {
        let mut m = SessionWorkerMachine::new(sid("sess-crash"), fast_policy());
        let _ = m.step(WorkerEvent::Ensure { required_gen: 1 }, 0);
        let eff1 = m.step(
            WorkerEvent::ChildExited {
                epoch: 1,
                pid: 301,
                reason: "sigsegv".to_owned(),
            },
            10,
        );
        assert_eq!(eff1, vec![WorkerEffect::ArmBackoffTimer { ready_at_ms: 110 }]);
        assert!(matches!(
            m.access().state,
            WorkerLifecycleState::Crashed { attempts: 1, .. }
        ));

        // Backoff expires -> auto-respawns epoch 2.
        let eff2 = m.step(WorkerEvent::TimerTick, 110);
        assert_eq!(eff2, vec![WorkerEffect::Spawn { epoch: 2, gen_id: 1 }]);
        let _ = m.step(
            WorkerEvent::ChildExited {
                epoch: 2,
                pid: 302,
                reason: "sigsegv".to_owned(),
            },
            120,
        );
        // Backoff 200ms -> expires at 320.
        let eff3 = m.step(WorkerEvent::TimerTick, 320);
        assert_eq!(eff3, vec![WorkerEffect::Spawn { epoch: 3, gen_id: 1 }]);
        let eff4 = m.step(
            WorkerEvent::ChildExited {
                epoch: 3,
                pid: 303,
                reason: "oom".to_owned(),
            },
            330,
        );
        assert!(eff4.is_empty());
        assert_eq!(
            m.access().state,
            WorkerLifecycleState::Exhausted {
                attempts: 3,
                reason: "oom".to_owned()
            }
        );

        // Ensure while Exhausted does NOT spawn.
        assert!(m.step(WorkerEvent::Ensure { required_gen: 1 }, 400).is_empty());

        // ExplicitRetry resets crash budget and spawns epoch 4.
        let eff5 = m.step(WorkerEvent::ExplicitRetry { required_gen: 1 }, 500);
        assert_eq!(eff5, vec![WorkerEffect::Spawn { epoch: 4, gen_id: 1 }]);
        assert_eq!(m.access().crash_attempts, 0);
    }

    #[test]
    fn supervisor_adoption_and_server_stop_escalation() {
        let mut m = SessionWorkerMachine::new(sid("sess-adopt"), fast_policy());
        let eff = m.step(
            WorkerEvent::Adopt {
                pid: 404,
                gen_id: 7,
                lease_token: "adopted-tok".to_owned(),
            },
            100,
        );
        assert_eq!(eff, vec![WorkerEffect::ArmIdleTimer { deadline_ms: 1100 }]);
        assert_eq!(
            m.access().state,
            WorkerLifecycleState::Ready {
                epoch: 1,
                pid: 404,
                gen_id: 7,
                lease_id: "adopted-tok".to_owned(),
            }
        );

        // Server stop sends drain, then drain timeout escalates to ForceKill.
        let stop_eff = m.step(WorkerEvent::ServerStop, 200);
        assert_eq!(stop_eff, vec![WorkerEffect::SendDrain { epoch: 1, pid: 404 }]);
        let kill_eff = m.step(WorkerEvent::TimerTick, 700);
        assert_eq!(kill_eff, vec![WorkerEffect::ForceKill { epoch: 1, pid: 404 }]);
        let _ = m.step(
            WorkerEvent::ChildExited {
                epoch: 1,
                pid: 404,
                reason: "killed".to_owned(),
            },
            710,
        );
        assert_eq!(m.access().state, WorkerLifecycleState::Stopped);
    }
}
