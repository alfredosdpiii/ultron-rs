//! Bounded transactional `BridgeTxId` state machine mirroring `specs/roam_bridge/Bridge.tla`.

use crate::js::protocol::{BridgeError, BridgeTxId, RefusalCode};
use serde_json::Value;
use std::collections::BTreeMap;

pub const DEFAULT_MAX_OPEN_TX: usize = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BridgeTxState {
    Open,
    Cancelled,
    Committed,
    Aborted,
}

#[derive(Clone, Debug)]
struct TxEntry {
    generation: u64,
    state: BridgeTxState,
    staged: BTreeMap<String, Value>,
    wrote: bool,
}

#[derive(Clone, Debug)]
pub struct BridgeTxTable {
    active_generation: u64,
    disposed: bool,
    max_open_tx: usize,
    next_tx_id: u64,
    in_callback: bool,
    txs: BTreeMap<BridgeTxId, TxEntry>,
    committed_store: BTreeMap<String, Value>,
    revision: u64,
}

impl BridgeTxTable {
    pub fn new(generation: u64, max_open_tx: usize) -> Self {
        Self {
            active_generation: generation.max(1),
            disposed: false,
            max_open_tx: max_open_tx.max(1),
            next_tx_id: 1,
            in_callback: false,
            txs: BTreeMap::new(),
            committed_store: BTreeMap::new(),
            revision: 0,
        }
    }

    pub const fn active_generation(&self) -> u64 {
        self.active_generation
    }

    pub const fn is_disposed(&self) -> bool {
        self.disposed
    }

    pub const fn max_open_tx(&self) -> usize {
        self.max_open_tx
    }

    pub const fn revision(&self) -> u64 {
        self.revision
    }

    pub fn open_count(&self) -> usize {
        self.txs
            .values()
            .filter(|entry| matches!(entry.state, BridgeTxState::Open | BridgeTxState::Cancelled))
            .count()
    }

    pub fn tx_state(&self, tx_id: BridgeTxId) -> Option<BridgeTxState> {
        self.txs.get(&tx_id).map(|e| e.state)
    }

    pub fn snapshot_state(&self) -> (u64, BTreeMap<String, Value>) {
        (self.revision, self.committed_store.clone())
    }

    pub fn begin_tx(&mut self, generation: u64) -> Result<BridgeTxId, BridgeError> {
        self.assert_live_generation(generation)?;
        if self.in_callback {
            return Err(BridgeError::new(
                RefusalCode::Reentrant,
                "cannot begin a new transaction while a guest callback is active",
            ));
        }
        if self.open_count() >= self.max_open_tx {
            return Err(BridgeError::new(
                RefusalCode::TxBoundExceeded,
                format!("open transaction limit {} reached", self.max_open_tx),
            ));
        }
        let tx_id = BridgeTxId(self.next_tx_id);
        self.next_tx_id = self.next_tx_id.saturating_add(1);
        self.txs.insert(
            tx_id,
            TxEntry {
                generation,
                state: BridgeTxState::Open,
                staged: BTreeMap::new(),
                wrote: false,
            },
        );
        Ok(tx_id)
    }

    pub fn enter_callback(&mut self) -> Result<(), BridgeError> {
        if self.disposed {
            return Err(BridgeError::new(RefusalCode::Disposed, "guest host is disposed"));
        }
        if self.in_callback {
            return Err(BridgeError::new(
                RefusalCode::Reentrant,
                "reentrant callback invocation is forbidden",
            ));
        }
        self.in_callback = true;
        Ok(())
    }

    pub fn leave_callback(&mut self) {
        self.in_callback = false;
    }

    pub fn read(&self, tx_id: BridgeTxId, generation: u64, key: &str) -> Result<Value, BridgeError> {
        self.assert_live_generation(generation)?;
        let entry = self.require_open_tx(tx_id, generation)?;
        if let Some(val) = entry.staged.get(key) {
            return Ok(val.clone());
        }
        Ok(self.committed_store.get(key).cloned().unwrap_or(Value::Null))
    }

    pub fn stage_write(
        &mut self,
        tx_id: BridgeTxId,
        generation: u64,
        key: String,
        value: Value,
    ) -> Result<(), BridgeError> {
        self.assert_live_generation(generation)?;
        let entry = self.require_open_tx_mut(tx_id, generation)?;
        entry.staged.insert(key, value);
        entry.wrote = true;
        Ok(())
    }

    pub fn cancel_tx(&mut self, tx_id: BridgeTxId) -> Result<(), BridgeError> {
        let Some(entry) = self.txs.get_mut(&tx_id) else {
            return Err(BridgeError::new(
                RefusalCode::MalformedFrame,
                format!("unknown transaction {tx_id}"),
            ));
        };
        if entry.state == BridgeTxState::Open {
            entry.state = BridgeTxState::Cancelled;
        }
        Ok(())
    }

    pub fn commit_tx(&mut self, tx_id: BridgeTxId, generation: u64) -> Result<u64, BridgeError> {
        self.assert_live_generation(generation)?;
        let (staged, wrote) = {
            let entry = self.require_open_tx_mut(tx_id, generation)?;
            entry.state = BridgeTxState::Committed;
            (std::mem::take(&mut entry.staged), entry.wrote)
        };
        if wrote {
            for (k, v) in staged {
                self.committed_store.insert(k, v);
            }
            self.revision = self.revision.saturating_add(1);
        }
        Ok(self.revision)
    }

    pub fn abort_tx(&mut self, tx_id: BridgeTxId) -> Result<(), BridgeError> {
        let Some(entry) = self.txs.get_mut(&tx_id) else {
            return Err(BridgeError::new(
                RefusalCode::MalformedFrame,
                format!("unknown transaction {tx_id}"),
            ));
        };
        if matches!(entry.state, BridgeTxState::Open | BridgeTxState::Cancelled) {
            entry.state = BridgeTxState::Aborted;
            entry.staged.clear();
            entry.wrote = false;
        }
        Ok(())
    }

    pub fn rotate_generation(&mut self) -> Result<u64, BridgeError> {
        if self.disposed {
            return Err(BridgeError::new(
                RefusalCode::Disposed,
                "cannot rotate generation after disposal",
            ));
        }
        self.active_generation = self.active_generation.saturating_add(1);
        Ok(self.active_generation)
    }

    pub fn dispose(&mut self) {
        self.disposed = true;
        self.in_callback = false;
        for entry in self.txs.values_mut() {
            if matches!(entry.state, BridgeTxState::Open | BridgeTxState::Cancelled) {
                entry.state = BridgeTxState::Aborted;
                entry.staged.clear();
                entry.wrote = false;
            }
        }
    }

    fn assert_live_generation(&self, generation: u64) -> Result<(), BridgeError> {
        if self.disposed {
            return Err(BridgeError::new(
                RefusalCode::Disposed,
                "guest host has been disposed; writes and commits are forbidden",
            ));
        }
        if generation != self.active_generation {
            return Err(BridgeError::new(
                RefusalCode::GenerationFenced,
                format!(
                    "stale generation {generation} fenced against active generation {}",
                    self.active_generation
                ),
            ));
        }
        Ok(())
    }

    fn require_open_tx(&self, tx_id: BridgeTxId, generation: u64) -> Result<&TxEntry, BridgeError> {
        let Some(entry) = self.txs.get(&tx_id) else {
            return Err(BridgeError::new(
                RefusalCode::MalformedFrame,
                format!("unknown transaction {tx_id}"),
            ));
        };
        validate_entry_live(entry, tx_id, generation)?;
        Ok(entry)
    }

    fn require_open_tx_mut(&mut self, tx_id: BridgeTxId, generation: u64) -> Result<&mut TxEntry, BridgeError> {
        let Some(entry) = self.txs.get_mut(&tx_id) else {
            return Err(BridgeError::new(
                RefusalCode::MalformedFrame,
                format!("unknown transaction {tx_id}"),
            ));
        };
        validate_entry_live(entry, tx_id, generation)?;
        Ok(entry)
    }
}

fn validate_entry_live(entry: &TxEntry, tx_id: BridgeTxId, generation: u64) -> Result<(), BridgeError> {
    if entry.generation != generation {
        return Err(BridgeError::new(
            RefusalCode::GenerationFenced,
            format!(
                "transaction {tx_id} belongs to generation {}, not {generation}",
                entry.generation
            ),
        ));
    }
    match entry.state {
        BridgeTxState::Open => Ok(()),
        BridgeTxState::Cancelled => Err(BridgeError::new(
            RefusalCode::Cancelled,
            format!("transaction {tx_id} was cancelled and cannot write or commit"),
        )),
        BridgeTxState::Committed | BridgeTxState::Aborted => Err(BridgeError::new(
            RefusalCode::Disposed,
            format!("transaction {tx_id} is already closed"),
        )),
    }
}
