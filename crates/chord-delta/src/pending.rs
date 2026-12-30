//! Slow-consumer op folding and overflow-to-replace queue (port of `packages/chord/src/delta/pending.ts` at `d5c6ac06`).

use crate::{Op, Path};
use serde_json::Value;
use std::collections::HashMap;

/// Maximum pending ops retained per consumer before folding collapses to a full replacement.
pub const MAX_PENDING_OPS: usize = 10_000;

/// Outcome of draining a [`PendingOps`] queue.
#[derive(Clone, Debug, PartialEq)]
pub enum PendingTake {
    Ops(Vec<Op>),
    Replace,
}

#[derive(Default)]
struct FoldingQueue {
    ops: Vec<Op>,
    leaves: HashMap<String, usize>,
}

impl FoldingQueue {
    fn push_batch(&mut self, batch: &[Op], max_ops: usize) -> bool {
        batch.iter().all(|op| self.push_op(op, max_ops))
    }

    fn push_op(&mut self, op: &Op, max_ops: usize) -> bool {
        if self.absorb(op) {
            return true;
        }
        self.ops.push(op.clone());
        self.ops.len() <= max_ops
    }

    fn absorb(&mut self, op: &Op) -> bool {
        match op {
            Op::Replace(_) => {
                self.ops.clear();
                self.leaves.clear();
                false
            }
            Op::Append(_, _) => self.merge_leaf(op),
            Op::Set(_, val) if !val.is_array() && !val.is_object() => self.merge_leaf(op),
            _ => {
                self.leaves.clear();
                false
            }
        }
    }

    fn merge_leaf(&mut self, op: &Op) -> bool {
        let Some(path) = op.path() else {
            return false;
        };
        let key = path_key(path);
        if let Some(&at) = self.leaves.get(&key)
            && let Some(merged) = try_merge(&self.ops[at], op)
        {
            self.ops[at] = merged;
            return true;
        }
        self.leaves.insert(key, self.ops.len());
        false
    }
}

#[derive(Default)]
enum State {
    #[default]
    Empty,
    Batch(Vec<Op>),
    Folding(FoldingQueue),
    Replace,
}

/// Pending ops of one state member for one slow consumer, folded in commit order.
///
/// A batch starting with `Op::Replace` drops all prior pending state (including overflow).
/// Consecutive leaf ops on the same path fold; any structural op clears the leaf index.
/// Past `max_ops` the queue collapses to `PendingTake::Replace`.
#[derive(Default)]
pub struct PendingOps {
    state: State,
    max_ops_override: Option<usize>,
}

impl PendingOps {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_limit(max_ops: usize) -> Self {
        Self {
            state: State::Empty,
            max_ops_override: Some(max_ops),
        }
    }

    fn limit(&self) -> usize {
        self.max_ops_override.unwrap_or(MAX_PENDING_OPS)
    }

    /// Queue the ops of one commit.
    pub fn push(&mut self, ops: &[Op]) {
        if ops.is_empty() {
            return;
        }
        if matches!(ops[0], Op::Replace(_)) {
            self.state = State::Batch(ops.to_vec());
            return;
        }
        let max_ops = self.limit();
        self.state = match std::mem::take(&mut self.state) {
            State::Empty => State::Batch(ops.to_vec()),
            State::Batch(prev) => {
                let mut q = FoldingQueue::default();
                if q.push_batch(&prev, max_ops) && q.push_batch(ops, max_ops) {
                    State::Folding(q)
                } else {
                    State::Replace
                }
            }
            State::Folding(mut q) => {
                if q.push_batch(ops, max_ops) {
                    State::Folding(q)
                } else {
                    State::Replace
                }
            }
            State::Replace => State::Replace,
        };
    }

    /// Number of pending ops after folding; `1` once overflowed into replacement.
    pub fn len(&self) -> usize {
        match &self.state {
            State::Empty => 0,
            State::Batch(ops) => ops.len(),
            State::Folding(q) => q.ops.len(),
            State::Replace => 1,
        }
    }

    pub fn is_empty(&self) -> bool {
        matches!(self.state, State::Empty)
    }

    pub fn is_overflowed(&self) -> bool {
        matches!(self.state, State::Replace)
    }

    /// Drain all pending ops and reset to empty.
    pub fn take(&mut self) -> PendingTake {
        match std::mem::take(&mut self.state) {
            State::Empty => PendingTake::Ops(Vec::new()),
            State::Batch(ops) => PendingTake::Ops(ops),
            State::Folding(q) => PendingTake::Ops(q.ops),
            State::Replace => PendingTake::Replace,
        }
    }
}

fn path_key(path: &Path) -> String {
    Value::Array(path.iter().map(crate::Seg::to_json).collect()).to_string()
}

fn try_merge(previous: &Op, next: &Op) -> Option<Op> {
    match (previous, next) {
        (_, Op::Set(path, val)) => Some(Op::Set(path.clone(), val.clone())),
        (Op::Append(path, prev_text), Op::Append(_, next_text)) => {
            Some(Op::Append(path.clone(), format!("{prev_text}{next_text}")))
        }
        (Op::Set(path, Value::String(prev_text)), Op::Append(_, next_text)) => {
            Some(Op::Set(path.clone(), Value::String(format!("{prev_text}{next_text}"))))
        }
        _ => None,
    }
}
