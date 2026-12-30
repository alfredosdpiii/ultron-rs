//! Monotone revision cursors and bounded retention ring buffer for reactive Chord views.

use chord_delta::Op;
use std::collections::VecDeque;

/// Bounds for retaining historical delta batches before slow consumers must resnapshot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RetentionPolicy {
    pub max_entries: usize,
    pub max_bytes: usize,
}

impl RetentionPolicy {
    pub const fn standard() -> Self {
        Self {
            max_entries: 256,
            max_bytes: 4 * 1024 * 1024,
        }
    }

    pub const fn with_limits(max_entries: usize, max_bytes: usize) -> Self {
        Self { max_entries, max_bytes }
    }
}

/// One retained revision delta in a view's history window.
#[derive(Clone, Debug, PartialEq)]
pub struct RetentionEntry {
    pub revision: u64,
    pub ops: Vec<Op>,
    pub approx_bytes: usize,
}

/// Result of resolving a subscriber's cursor against a view's [`RetentionWindow`].
#[derive(Clone, Debug, PartialEq)]
pub enum DeltaLookup {
    UpToDate {
        current_rev: u64,
    },
    Contiguous {
        from_rev: u64,
        to_rev: u64,
        batches: Vec<(u64, Vec<Op>)>,
    },
    RetentionGap {
        requested_rev: u64,
        oldest_retained_rev: Option<u64>,
        current_rev: u64,
    },
}

/// Bounded ring buffer of `(revision, ops)` deltas guaranteeing contiguous replay or explicit gap signaling.
#[derive(Clone, Debug)]
pub struct RetentionWindow {
    policy: RetentionPolicy,
    entries: VecDeque<RetentionEntry>,
    total_bytes: usize,
}

impl RetentionWindow {
    pub fn new(policy: RetentionPolicy) -> Self {
        Self {
            policy,
            entries: VecDeque::new(),
            total_bytes: 0,
        }
    }

    pub fn policy(&self) -> RetentionPolicy {
        self.policy
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn total_bytes(&self) -> usize {
        self.total_bytes
    }

    pub fn oldest_retained_rev(&self) -> Option<u64> {
        self.entries.front().map(|e| e.revision)
    }

    pub fn newest_retained_rev(&self) -> Option<u64> {
        self.entries.back().map(|e| e.revision)
    }

    /// Record a new revision's ops and evict oldest entries to remain strictly within [`RetentionPolicy`].
    pub fn record(&mut self, revision: u64, ops: Vec<Op>) {
        let approx_bytes = ops
            .iter()
            .map(|op| op.to_json().to_string().len().saturating_add(16))
            .sum();
        if self.policy.max_entries == 0 || approx_bytes > self.policy.max_bytes {
            self.entries.clear();
            self.total_bytes = 0;
            return;
        }
        self.entries.push_back(RetentionEntry {
            revision,
            ops,
            approx_bytes,
        });
        self.total_bytes = self.total_bytes.saturating_add(approx_bytes);
        while self.entries.len() > self.policy.max_entries || self.total_bytes > self.policy.max_bytes {
            let Some(evicted) = self.entries.pop_front() else {
                break;
            };
            self.total_bytes = self.total_bytes.saturating_sub(evicted.approx_bytes);
        }
    }

    /// Resolve every delta after `client_rev` up to `current_rev`, or report a [`DeltaLookup::RetentionGap`].
    pub fn lookup_since(&self, client_rev: u64, current_rev: u64) -> DeltaLookup {
        if client_rev == current_rev {
            return DeltaLookup::UpToDate { current_rev };
        }
        let gap = || DeltaLookup::RetentionGap {
            requested_rev: client_rev,
            oldest_retained_rev: self.oldest_retained_rev(),
            current_rev,
        };
        if client_rev > current_rev {
            return gap();
        }
        let Some(first_idx) = self.entries.iter().position(|e| e.revision == client_rev + 1) else {
            return gap();
        };
        let mut expected = client_rev + 1;
        let mut batches = Vec::with_capacity(self.entries.len() - first_idx);
        for entry in self.entries.iter().skip(first_idx) {
            if entry.revision != expected {
                return gap();
            }
            batches.push((entry.revision, entry.ops.clone()));
            expected += 1;
        }
        if expected - 1 != current_rev {
            return gap();
        }
        DeltaLookup::Contiguous {
            from_rev: client_rev,
            to_rev: current_rev,
            batches,
        }
    }
}
