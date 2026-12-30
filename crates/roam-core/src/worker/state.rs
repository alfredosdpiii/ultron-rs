use crate::SessionId;
use serde::{Deserialize, Serialize};
use std::fmt;

/// Named worker lifecycle state for a single session.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum WorkerLifecycleState {
    Stopped,
    Starting {
        epoch: u64,
        pid: u32,
    },
    Ready {
        epoch: u64,
        pid: u32,
        gen_id: u64,
        lease_id: String,
    },
    Draining {
        epoch: u64,
        pid: u32,
    },
    Crashed {
        attempts: u32,
        next_backoff_ms: u64,
        reason: String,
    },
    Exhausted {
        attempts: u32,
        reason: String,
    },
}

impl WorkerLifecycleState {
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Stopped => "stopped",
            Self::Starting { .. } => "starting",
            Self::Ready { .. } => "ready",
            Self::Draining { .. } => "draining",
            Self::Crashed { .. } => "crashed",
            Self::Exhausted { .. } => "exhausted",
        }
    }

    pub const fn pid(&self) -> Option<u32> {
        match self {
            Self::Starting { pid, .. } | Self::Ready { pid, .. } | Self::Draining { pid, .. } => {
                if *pid == 0 {
                    None
                } else {
                    Some(*pid)
                }
            }
            Self::Stopped | Self::Crashed { .. } | Self::Exhausted { .. } => None,
        }
    }

    pub const fn epoch(&self) -> Option<u64> {
        match self {
            Self::Starting { epoch, .. } | Self::Ready { epoch, .. } | Self::Draining { epoch, .. } => Some(*epoch),
            Self::Stopped | Self::Crashed { .. } | Self::Exhausted { .. } => None,
        }
    }

    pub fn reason(&self) -> Option<&str> {
        match self {
            Self::Crashed { reason, .. } | Self::Exhausted { reason, .. } => Some(reason.as_str()),
            Self::Stopped | Self::Starting { .. } | Self::Ready { .. } | Self::Draining { .. } => None,
        }
    }
}

/// Active per-session lease issued to a ready worker epoch.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkerLease {
    pub session_id: SessionId,
    pub epoch: u64,
    pub lease_token: String,
    pub gen_id: u64,
    pub pid: u32,
    pub issued_at_ms: u64,
}

impl WorkerLease {
    pub fn fence_stamp(&self) -> FenceStamp {
        FenceStamp {
            session_id: self.session_id.clone(),
            epoch: self.epoch,
            lease_token: self.lease_token.clone(),
        }
    }
}

/// Fencing credentials carried on every worker append or RPC to the server.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FenceStamp {
    pub session_id: SessionId,
    pub epoch: u64,
    pub lease_token: String,
}

/// Rejection reasons when a worker append or RPC fails epoch/lease fencing.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "code", rename_all = "snake_case")]
pub enum FenceError {
    SessionMismatch { expected: SessionId, presented: SessionId },
    WorkerNotReady { state: String },
    NoActiveLease,
    DrainingEpoch { epoch: u64 },
    SupersededEpoch { presented: u64, current: u64 },
    InvalidLeaseToken,
}

impl fmt::Display for FenceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SessionMismatch { expected, presented } => write!(
                f,
                "fence session mismatch: expected {}, got {}",
                expected.as_str(),
                presented.as_str()
            ),
            Self::WorkerNotReady { state } => {
                write!(f, "worker is not ready for fenced appends (state={state})")
            }
            Self::NoActiveLease => f.write_str("session has no active worker lease"),
            Self::DrainingEpoch { epoch } => {
                write!(f, "worker epoch {epoch} is draining and fenced out")
            }
            Self::SupersededEpoch { presented, current } => {
                write!(f, "worker epoch {presented} is superseded by current epoch {current}")
            }
            Self::InvalidLeaseToken => f.write_str("worker lease token does not match active lease"),
        }
    }
}

impl std::error::Error for FenceError {}

/// Timing and crash-budget policy governing session worker supervision.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkerPolicy {
    pub idle_timeout_ms: u64,
    pub startup_timeout_ms: u64,
    pub drain_timeout_ms: u64,
    pub max_crash_attempts: u32,
    pub initial_backoff_ms: u64,
    pub max_backoff_ms: u64,
    pub crash_window_ms: u64,
}

impl Default for WorkerPolicy {
    fn default() -> Self {
        Self {
            idle_timeout_ms: 5 * 60 * 1_000,
            startup_timeout_ms: 60 * 1_000,
            drain_timeout_ms: 5 * 1_000,
            max_crash_attempts: 4,
            initial_backoff_ms: 1_000,
            max_backoff_ms: 10 * 60 * 1_000,
            crash_window_ms: 60 * 60 * 1_000,
        }
    }
}

impl WorkerPolicy {
    pub fn backoff_for_attempt(&self, attempts: u32) -> u64 {
        let shift = attempts.saturating_sub(1).min(20);
        let scaled = self.initial_backoff_ms.saturating_mul(1u64 << shift);
        scaled.min(self.max_backoff_ms)
    }
}

/// Per-session worker ownership, lease, demand, and fencing state.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionAccess {
    pub session_id: SessionId,
    pub current_epoch: u64,
    pub state: WorkerLifecycleState,
    pub active_lease: Option<WorkerLease>,
    pub demand: u32,
    pub active_tools: u32,
    pub idle_deadline_ms: Option<u64>,
    pub startup_deadline_ms: Option<u64>,
    pub drain_deadline_ms: Option<u64>,
    pub backoff_until_ms: Option<u64>,
    pub crash_attempts: u32,
    pub last_crash_ms: Option<u64>,
    pub active_gen_id: Option<u64>,
    pub pending_gen_id: Option<u64>,
    pub server_stopping: bool,
}

impl SessionAccess {
    pub fn new(session_id: SessionId) -> Self {
        Self {
            session_id,
            current_epoch: 0,
            state: WorkerLifecycleState::Stopped,
            active_lease: None,
            demand: 0,
            active_tools: 0,
            idle_deadline_ms: None,
            startup_deadline_ms: None,
            drain_deadline_ms: None,
            backoff_until_ms: None,
            crash_attempts: 0,
            last_crash_ms: None,
            active_gen_id: None,
            pending_gen_id: None,
            server_stopping: false,
        }
    }

    /// Strict fencing predicate: only the current live `Ready` epoch with matching session and lease token may append.
    pub fn check_fence(&self, stamp: &FenceStamp) -> Result<(), FenceError> {
        if stamp.session_id != self.session_id {
            return Err(FenceError::SessionMismatch {
                expected: self.session_id.clone(),
                presented: stamp.session_id.clone(),
            });
        }
        match &self.state {
            WorkerLifecycleState::Draining { epoch, .. } => {
                if stamp.epoch == *epoch {
                    return Err(FenceError::DrainingEpoch { epoch: *epoch });
                }
                return Err(FenceError::SupersededEpoch {
                    presented: stamp.epoch,
                    current: self.current_epoch,
                });
            }
            WorkerLifecycleState::Ready { epoch, .. } => {
                if stamp.epoch != *epoch || stamp.epoch != self.current_epoch {
                    return Err(FenceError::SupersededEpoch {
                        presented: stamp.epoch,
                        current: self.current_epoch,
                    });
                }
            }
            other => {
                if stamp.epoch < self.current_epoch {
                    return Err(FenceError::SupersededEpoch {
                        presented: stamp.epoch,
                        current: self.current_epoch,
                    });
                }
                return Err(FenceError::WorkerNotReady {
                    state: other.as_str().to_owned(),
                });
            }
        }
        let Some(lease) = &self.active_lease else {
            return Err(FenceError::NoActiveLease);
        };
        if lease.epoch != stamp.epoch {
            return Err(FenceError::SupersededEpoch {
                presented: stamp.epoch,
                current: lease.epoch,
            });
        }
        if lease.lease_token != stamp.lease_token {
            return Err(FenceError::InvalidLeaseToken);
        }
        Ok(())
    }
}
