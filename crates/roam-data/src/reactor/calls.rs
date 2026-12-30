//! Call dispatch, reply streams, duplicate-call deduplication, call windows, and `Abort` cancellation.

use roam_core::wire::{ChordError, ChordErrorCode, ChordErrorReason, WireError};
use serde_json::Value;
use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::sync::{Notify, mpsc};

const DEFAULT_DEDUP_CACHE_CAP: usize = 256;

/// Cooperative cancellation token triggered when the peer sends `Abort { call }` or closes the link.
#[derive(Clone, Debug, Default)]
pub struct CallCancelToken {
    cancelled: Arc<AtomicBool>,
    notify: Arc<Notify>,
}

impl CallCancelToken {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cancel(&self) {
        if !self.cancelled.swap(true, Ordering::AcqRel) {
            self.notify.notify_waiters();
        }
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }

    pub async fn cancelled(&self) {
        if self.is_cancelled() {
            return;
        }
        self.notify.notified().await;
    }
}

/// One chunk emitted by a streaming call handler before final settlement.
#[derive(Clone, Debug, PartialEq)]
pub struct ReplyChunk {
    pub data: Value,
    pub is_final: bool,
}

/// Settled or streaming return value of a contract method handler.
pub enum CallReply {
    Value(Option<Value>),
    ValueWithSegments {
        value: Option<Value>,
        segments: Vec<Vec<u8>>,
    },
    Stream(mpsc::Receiver<ReplyChunk>),
    Error(WireError),
}

/// Settled wire outcome cached for duplicate-call deduplication.
#[derive(Clone, Debug, PartialEq)]
pub enum SettledCallOutcome {
    Result(Option<Value>),
    ResultWithSegments {
        value: Option<Value>,
        segments: Vec<Vec<u8>>,
    },
    Error(WireError),
}

/// Invocation context passed to a registered contract method handler.
pub struct CallInvocation {
    pub link_id: u64,
    pub origin: Option<u64>,
    pub call_id: u64,
    pub hold_id: u64,
    pub contract: String,
    pub method: String,
    pub args: Option<Value>,
    pub segments: Option<Vec<Vec<u8>>>,
    pub cancel: CallCancelToken,
}

/// Async method handler registered on a [`crate::reactor::ChordReactor`].
pub type CallHandler = Arc<dyn Fn(CallInvocation) -> Pin<Box<dyn Future<Output = CallReply> + Send>> + Send + Sync>;

/// Result of admitting an incoming `(origin, call_id)` into a session's [`CallTracker`].
#[derive(Clone, Debug)]
pub enum CallAdmission {
    Accepted(CallCancelToken),
    DuplicateInFlight,
    DuplicateSettled(SettledCallOutcome),
    WindowExceeded,
}

/// Per-session call window, duplicate-call deduplicator, and cancellation registry.
pub struct CallTracker {
    window: usize,
    dedup_cap: usize,
    active: HashMap<(u64, u64), CallCancelToken>,
    settled: HashMap<(u64, u64), SettledCallOutcome>,
    settled_order: VecDeque<(u64, u64)>,
}

impl CallTracker {
    pub fn new(window: usize) -> Self {
        Self {
            window: window.max(1),
            dedup_cap: DEFAULT_DEDUP_CACHE_CAP,
            active: HashMap::new(),
            settled: HashMap::new(),
            settled_order: VecDeque::new(),
        }
    }

    pub fn active_count(&self) -> usize {
        self.active.len()
    }

    /// Admit a new call, returning [`CallAdmission::DuplicateInFlight`] or [`CallAdmission::DuplicateSettled`]
    /// if `(origin, call_id)` was already seen, or [`CallAdmission::WindowExceeded`] when the call window is full.
    pub fn admit(&mut self, origin: Option<u64>, call_id: u64) -> CallAdmission {
        let key = (origin.unwrap_or(0), call_id);
        if self.active.contains_key(&key) {
            return CallAdmission::DuplicateInFlight;
        }
        if let Some(outcome) = self.settled.get(&key) {
            return CallAdmission::DuplicateSettled(outcome.clone());
        }
        if self.active.len() >= self.window {
            return CallAdmission::WindowExceeded;
        }
        let token = CallCancelToken::new();
        self.active.insert(key, token.clone());
        CallAdmission::Accepted(token)
    }

    /// Record completion of an active call and keep its outcome in the bounded dedup cache.
    pub fn settle(&mut self, origin: Option<u64>, call_id: u64, outcome: SettledCallOutcome) -> bool {
        let key = (origin.unwrap_or(0), call_id);
        if self.active.remove(&key).is_none() {
            return false;
        }
        if self.settled.insert(key, outcome).is_none() {
            self.settled_order.push_back(key);
        }
        while self.settled_order.len() > self.dedup_cap {
            if let Some(oldest) = self.settled_order.pop_front() {
                self.settled.remove(&oldest);
            }
        }
        true
    }

    /// Cancel an active call; returns `true` if it was in flight.
    pub fn abort(&mut self, origin: Option<u64>, call_id: u64) -> bool {
        let key = (origin.unwrap_or(0), call_id);
        let Some(token) = self.active.remove(&key) else {
            return false;
        };
        token.cancel();
        true
    }

    /// Cancel every in-flight call on session teardown.
    pub fn cancel_all(&mut self) {
        for (_, token) in self.active.drain() {
            token.cancel();
        }
    }
}

/// Collect a [`CallReply`] (single value, error, or multi-chunk stream) into a settled wire outcome.
pub async fn resolve_reply(reply: CallReply, cancel: &CallCancelToken) -> Option<SettledCallOutcome> {
    match reply {
        CallReply::Value(val) => (!cancel.is_cancelled()).then_some(SettledCallOutcome::Result(val)),
        CallReply::ValueWithSegments { value, segments } => {
            (!cancel.is_cancelled()).then_some(SettledCallOutcome::ResultWithSegments { value, segments })
        }
        CallReply::Error(err) => (!cancel.is_cancelled()).then_some(SettledCallOutcome::Error(err)),
        CallReply::Stream(mut rx) => {
            let mut chunks = Vec::new();
            loop {
                tokio::select! {
                    biased;
                    () = cancel.cancelled() => return None,
                    maybe_chunk = rx.recv() => match maybe_chunk {
                        Some(chunk) => {
                            let is_final = chunk.is_final;
                            chunks.push(chunk.data);
                            if is_final {
                                break;
                            }
                        }
                        None => break,
                    }
                }
            }
            Some(SettledCallOutcome::Result(Some(Value::Array(chunks))))
        }
    }
}

/// Build a coded `WireError` with valid `(code, reason)` pairing for wire transmission.
pub fn chord_wire_error(
    code: ChordErrorCode,
    reason: Option<ChordErrorReason>,
    message: impl Into<String>,
) -> WireError {
    WireError::Chord {
        error: ChordError {
            code,
            reason,
            message: message.into(),
            details: None,
        },
    }
}
