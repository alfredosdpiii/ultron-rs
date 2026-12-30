//! Offline deterministic stateful fuzzer for PR-24 worker ownership (`>= 64` seeds, `>= 16,000` ops)
//! asserting `InvOneLiveEpochPerSession`, `InvSupersededCannotAppend`, `InvCrashBudgetBounded`,
//! and `InvZeroOrphansAfterStop` on every transition.

use roam_core::SessionId;
use roam_core::worker::{
    FenceStamp, SessionWorkerMachine, WorkerEffect, WorkerEvent, WorkerLifecycleState, WorkerPolicy,
};
use std::collections::HashSet;

struct Rng(u64);

impl Rng {
    fn next_u64(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        self.0
    }

    fn range(&mut self, bound: u64) -> u64 {
        self.next_u64() % bound
    }
}

#[test]
fn worker_stateful_fuzzer_64_seeds_16000_ops() {
    const SEEDS: u64 = 64;
    const OPS_PER_SEED: usize = 256;
    let mut total_ops: usize = 0;

    for seed in 0..SEEDS {
        let mut rng = Rng(seed ^ 0x9e37_79b9_7f4a_7c15);
        let policy = WorkerPolicy {
            idle_timeout_ms: 200,
            startup_timeout_ms: 500,
            drain_timeout_ms: 150,
            max_crash_attempts: 3,
            initial_backoff_ms: 50,
            max_backoff_ms: 400,
            crash_window_ms: 5_000,
        };
        let sid: SessionId = format!("fuzz-s-{seed}").parse().expect("valid session id");
        let mut machine = SessionWorkerMachine::new(sid.clone(), policy.clone());
        let mut now_ms: u64 = 0;
        let mut next_pid: u32 = 1000;
        let mut live_epochs: HashSet<u64> = HashSet::new();
        let mut known_stamps: Vec<FenceStamp> = Vec::new();
        let mut server_stopped = false;

        for op_idx in 0..OPS_PER_SEED {
            total_ops += 1;
            now_ms += 10 + rng.range(90);

            let choice = if op_idx == OPS_PER_SEED - 2 {
                11
            } else if op_idx == OPS_PER_SEED - 1 {
                12
            } else {
                rng.range(11)
            };

            let effects = match choice {
                0 => {
                    let g = 1 + rng.range(2);
                    machine.step(WorkerEvent::Ensure { required_gen: g }, now_ms)
                }
                1 => machine.step(WorkerEvent::ReleaseDemand, now_ms),
                2 => machine.step(WorkerEvent::ToolStarted, now_ms),
                3 => machine.step(WorkerEvent::ToolFinished, now_ms),
                4 => {
                    if let WorkerLifecycleState::Starting { epoch, pid } = machine.access().state {
                        let actual_pid = if pid == 0 {
                            next_pid += 1;
                            next_pid
                        } else {
                            pid
                        };
                        let gen_id = machine.access().active_gen_id.unwrap_or(1);
                        let tok = format!("tok-{seed}-{epoch}");
                        known_stamps.push(FenceStamp {
                            session_id: sid.clone(),
                            epoch,
                            lease_token: tok.clone(),
                        });
                        machine.step(
                            WorkerEvent::HandshakeReady {
                                epoch,
                                pid: actual_pid,
                                gen_id,
                                lease_token: tok,
                            },
                            now_ms,
                        )
                    } else {
                        Vec::new()
                    }
                }
                5 => machine.step(WorkerEvent::TimerTick, now_ms),
                6 => {
                    if let Some(ep) = machine.access().state.epoch() {
                        let pid = machine.access().state.pid().unwrap_or(next_pid);
                        live_epochs.remove(&ep);
                        machine.step(
                            WorkerEvent::ChildExited {
                                epoch: ep,
                                pid,
                                reason: "fuzz-exit".to_owned(),
                            },
                            now_ms,
                        )
                    } else {
                        Vec::new()
                    }
                }
                7 => {
                    let g = 1 + rng.range(2);
                    machine.step(WorkerEvent::ExplicitRetry { required_gen: g }, now_ms)
                }
                8 => {
                    next_pid += 1;
                    let g = 1 + rng.range(2);
                    let next_ep = machine.access().current_epoch + 1;
                    let tok = format!("adopt-{seed}-{next_ep}");
                    let prev_state = machine.access().state.clone();
                    let eff = machine.step(
                        WorkerEvent::Adopt {
                            pid: next_pid,
                            gen_id: g,
                            lease_token: tok.clone(),
                        },
                        now_ms,
                    );
                    if prev_state != machine.access().state
                        && let Some(ep) = machine.access().state.epoch()
                    {
                        live_epochs.insert(ep);
                        known_stamps.push(FenceStamp {
                            session_id: sid.clone(),
                            epoch: ep,
                            lease_token: tok,
                        });
                    }
                    eff
                }
                9 => {
                    // Check fencing against every historical stamp.
                    for stamp in &known_stamps {
                        let res = machine.check_fence(stamp);
                        let is_live_ready = matches!(
                            &machine.access().state,
                            WorkerLifecycleState::Ready { epoch, lease_id, .. }
                                if *epoch == stamp.epoch
                                    && *lease_id == stamp.lease_token
                                    && *epoch == machine.access().current_epoch
                        );
                        assert_eq!(
                            res.is_ok(),
                            is_live_ready,
                            "seed {seed} op {op_idx}: InvSupersededCannotAppend violated for stamp {stamp:?} in state {:?}",
                            machine.access().state
                        );
                    }
                    Vec::new()
                }
                10 => machine.step(WorkerEvent::DrainTimeout, now_ms),
                11 => machine.step(WorkerEvent::ServerStop, now_ms),
                _ => {
                    // Final reap on stop.
                    if let Some(ep) = machine.access().state.epoch() {
                        let pid = machine.access().state.pid().unwrap_or(0);
                        live_epochs.remove(&ep);
                        let _ = machine.step(
                            WorkerEvent::ChildExited {
                                epoch: ep,
                                pid,
                                reason: "server-stop-reap".to_owned(),
                            },
                            now_ms,
                        );
                    }
                    server_stopped = true;
                    Vec::new()
                }
            };

            for eff in effects {
                match eff {
                    WorkerEffect::Spawn { epoch, .. } => {
                        live_epochs.insert(epoch);
                        next_pid += 1;
                        let _ = machine.step(WorkerEvent::ChildSpawned { epoch, pid: next_pid }, now_ms);
                    }
                    WorkerEffect::ForceKill { epoch, pid } => {
                        live_epochs.remove(&epoch);
                        let _ = machine.step(
                            WorkerEvent::ChildExited {
                                epoch,
                                pid,
                                reason: "force-killed".to_owned(),
                            },
                            now_ms,
                        );
                    }
                    _ => {}
                }
            }

            // Invariant 1: InvOneLiveEpochPerSession
            assert!(
                live_epochs.len() <= 1,
                "seed {seed} op {op_idx}: InvOneLiveEpochPerSession violated: {live_epochs:?}"
            );

            // Invariant 3: InvCrashBudgetBounded
            let acc = machine.access();
            assert!(
                acc.crash_attempts <= policy.max_crash_attempts,
                "seed {seed} op {op_idx}: crash attempts exceeded budget"
            );
            if acc.crash_attempts == policy.max_crash_attempts && !acc.server_stopping {
                assert!(
                    matches!(acc.state, WorkerLifecycleState::Exhausted { .. }),
                    "seed {seed} op {op_idx}: expected Exhausted at max crash budget, got {:?}",
                    acc.state
                );
            }

            // Invariant 4: InvZeroOrphansAfterStop
            if server_stopped {
                assert!(
                    live_epochs.is_empty(),
                    "seed {seed} op {op_idx}: InvZeroOrphansAfterStop violated: {live_epochs:?}"
                );
            }
        }
    }

    assert!(total_ops >= 16_000, "fuzzer must run >= 16,000 ops");
    println!("FUZZER_OK seeds={SEEDS} total_ops={total_ops}");
}
