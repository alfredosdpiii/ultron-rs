//! World change pulse subscriptions (`pulses.ts`) and coalesced pulsed reads (`pulse-reads.ts`).

use roam_core::id::WorkspaceId;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

/// Move target tracked by a move-preview pulse subscription.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct MovePulseSource {
    pub workspace: WorkspaceId,
    pub to: WorkspaceId,
}

/// Workspace line change emitted by a World commit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkspaceLineChange {
    pub before_kind: Option<String>,
    pub after_kind: Option<String>,
}

/// Summary of one World commit used to decide which held pulses should advance.
#[derive(Clone, Debug, Default)]
pub struct PulseChanges {
    pub lines: Vec<WorkspaceLineChange>,
    pub placed_workspaces: BTreeSet<WorkspaceId>,
    pub anywhere: bool,
    pub workspaces: BTreeSet<WorkspaceId>,
    pub invites: BTreeSet<WorkspaceId>,
}

/// Opaque subscription handle returned by `PulseHub`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PulseSubscriptionId(pub u64);

/// Event delivered to a pulse observer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PulseEvent {
    Advance(u64),
    Closed(String),
}

/// Synchronous observer sink for World pulses.
pub trait PulseObserver: Send {
    fn on_event(&mut self, event: PulseEvent);
}

struct HeldPulse {
    asks: u64,
    observer: Box<dyn PulseObserver>,
}

impl HeldPulse {
    fn tell(&mut self) {
        self.asks += 1;
        self.observer.on_event(PulseEvent::Advance(self.asks));
    }

    fn close(&mut self, reason: &str) {
        self.observer.on_event(PulseEvent::Closed(reason.to_owned()));
    }
}

/// Tracks live move-preview and workspace-kind pulses (`pulses.ts`).
#[derive(Default)]
pub struct PulseHub {
    next_id: u64,
    moves: BTreeMap<PulseSubscriptionId, (MovePulseSource, HeldPulse)>,
    kinds: BTreeMap<String, BTreeMap<PulseSubscriptionId, HeldPulse>>,
}

impl PulseHub {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_empty(&self) -> bool {
        self.moves.is_empty() && self.kinds.is_empty()
    }

    pub fn attach_move(&mut self, source: MovePulseSource, observer: Box<dyn PulseObserver>) -> PulseSubscriptionId {
        self.next_id += 1;
        let id = PulseSubscriptionId(self.next_id);
        self.moves.insert(id, (source, HeldPulse { asks: 0, observer }));
        id
    }

    pub fn attach_kind(&mut self, kind: impl Into<String>, observer: Box<dyn PulseObserver>) -> PulseSubscriptionId {
        self.next_id += 1;
        let id = PulseSubscriptionId(self.next_id);
        self.kinds
            .entry(kind.into())
            .or_default()
            .insert(id, HeldPulse { asks: 0, observer });
        id
    }

    pub fn detach(&mut self, id: PulseSubscriptionId) -> bool {
        if self.moves.remove(&id).is_some() {
            return true;
        }
        let mut empty_kind = None;
        for (kind, entries) in &mut self.kinds {
            if entries.remove(&id).is_some() {
                if entries.is_empty() {
                    empty_kind = Some(kind.clone());
                }
                if let Some(k) = empty_kind {
                    self.kinds.remove(&k);
                }
                return true;
            }
        }
        false
    }

    /// Tells every pulse reached by `changes`, once per commit.
    pub fn apply<F>(&mut self, changes: &PulseChanges, path_of: F)
    where
        F: Fn(&WorkspaceId) -> Vec<WorkspaceId>,
    {
        for (src, pulse) in self.moves.values_mut() {
            if move_pulse_reached(src, changes, &path_of) {
                pulse.tell();
            }
        }
        self.apply_kind_pulses(&changes.lines);
    }

    fn apply_kind_pulses(&mut self, lines: &[WorkspaceLineChange]) {
        if self.kinds.is_empty() {
            return;
        }
        let (touched, any_gone) = touched_line_kinds(lines);
        for (kind, pulses) in &mut self.kinds {
            if !any_gone && !touched.contains(kind) {
                continue;
            }
            for pulse in pulses.values_mut() {
                pulse.tell();
            }
        }
    }

    /// Tells move pulses at or above `under` and every kind pulse after archived removals.
    pub fn archived_removed<F>(&mut self, under: &BTreeSet<WorkspaceId>, path_of: F)
    where
        F: Fn(&WorkspaceId) -> Vec<WorkspaceId>,
    {
        for (src, pulse) in self.moves.values_mut() {
            if any_under(under, &src.workspace, &path_of) {
                pulse.tell();
            }
        }
        for pulses in self.kinds.values_mut() {
            for pulse in pulses.values_mut() {
                pulse.tell();
            }
        }
    }

    pub fn archived_swept(&mut self) {
        for (_, pulse) in self.moves.values_mut() {
            pulse.tell();
        }
    }

    pub fn ask_all(&mut self) {
        for (_, pulse) in self.moves.values_mut() {
            pulse.tell();
        }
    }

    pub fn close(&mut self, reason: &str) {
        let mut moves = std::mem::take(&mut self.moves);
        for (_, pulse) in moves.values_mut() {
            pulse.close(reason);
        }
        moves.clear();
        let mut kinds = std::mem::take(&mut self.kinds);
        for pulses in kinds.values_mut() {
            for pulse in pulses.values_mut() {
                pulse.close(reason);
            }
        }
    }
}

fn touched_line_kinds(lines: &[WorkspaceLineChange]) -> (BTreeSet<String>, bool) {
    let mut touched = BTreeSet::new();
    let mut any_gone = false;
    for line in lines {
        if line.before_kind.is_some() && line.after_kind.is_some() {
            continue;
        }
        if let Some(kind) = line.after_kind.as_ref().or(line.before_kind.as_ref()) {
            touched.insert(kind.clone());
        }
        any_gone |= line.after_kind.is_none();
    }
    (touched, any_gone)
}

fn move_pulse_reached<F>(src: &MovePulseSource, changes: &PulseChanges, path_of: &F) -> bool
where
    F: Fn(&WorkspaceId) -> Vec<WorkspaceId>,
{
    changes.anywhere
        || on_path(&src.workspace, &changes.workspaces, path_of)
        || on_path(&src.to, &changes.workspaces, path_of)
        || any_under(&changes.invites, &src.workspace, path_of)
        || any_under(&changes.placed_workspaces, &src.workspace, path_of)
}

fn on_path<F>(workspace: &WorkspaceId, changed: &BTreeSet<WorkspaceId>, path_of: &F) -> bool
where
    F: Fn(&WorkspaceId) -> Vec<WorkspaceId>,
{
    !changed.is_empty() && path_of(workspace).iter().any(|at| changed.contains(at))
}

fn any_under<F>(workspaces: &BTreeSet<WorkspaceId>, above: &WorkspaceId, path_of: &F) -> bool
where
    F: Fn(&WorkspaceId) -> Vec<WorkspaceId>,
{
    workspaces.iter().any(|ws| path_of(ws).iter().any(|at| at == above))
}

/// Outcome delivered by `PulsedReader` when a non-overtaken read completes (`pulse-reads.ts`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PulsedOutcome {
    Value(Value),
    Failed(String),
}

/// Deterministic state machine for `pulse-reads.ts`:
/// - At most one read in flight at a time.
/// - A pulse arriving during an in-flight read marks it overtaken so its result/error is discarded and a fresh read runs.
/// - Identical consecutive values are deduplicated; the first value after a failure is always emitted even if unchanged.
/// - Detaching cancels any pending follow-up reads immediately.
#[derive(Clone, Debug)]
pub struct PulsedReader {
    reading: bool,
    overtaken: bool,
    pending_read: bool,
    stopped: bool,
    told: Option<Value>,
}

impl Default for PulsedReader {
    fn default() -> Self {
        Self::new()
    }
}

impl PulsedReader {
    pub fn new() -> Self {
        Self {
            reading: true,
            overtaken: false,
            pending_read: false,
            stopped: false,
            told: None,
        }
    }

    pub fn is_reading(&self) -> bool {
        self.reading
    }

    pub fn is_stopped(&self) -> bool {
        self.stopped
    }

    /// Consumes whether a new read should be launched now.
    pub fn take_pending_read(&mut self) -> bool {
        if self.stopped || !self.pending_read {
            return false;
        }
        self.pending_read = false;
        self.reading = true;
        self.overtaken = false;
        true
    }

    /// Records a pulse from the World. Returns `true` if a new read should be scheduled immediately.
    pub fn on_pulse(&mut self) -> bool {
        if self.stopped {
            return false;
        }
        if self.reading {
            self.overtaken = true;
            return false;
        }
        self.pending_read = true;
        true
    }

    /// Detaches the reader so no further reads start and no further emissions occur.
    pub fn detach(&mut self) {
        self.stopped = true;
        self.pending_read = false;
    }

    /// Completes the initial read. Returns `Ok(Some(val))` when settled, `Ok(None)` if overtaken (must re-read),
    /// or `Err(err)` if failed without being overtaken.
    pub fn finish_first(&mut self, result: Result<Value, String>) -> Result<Option<Value>, String> {
        if self.stopped {
            self.reading = false;
            return Ok(None);
        }
        if self.overtaken {
            self.overtaken = false;
            return Ok(None);
        }
        self.reading = false;
        match result {
            Ok(val) => {
                self.told = Some(val.clone());
                Ok(Some(val))
            }
            Err(err) => Err(err),
        }
    }

    /// Completes a subsequent read. Returns `(emitted_outcome, must_reread)`.
    pub fn finish_refresh(&mut self, result: Result<Value, String>) -> (Option<PulsedOutcome>, bool) {
        if self.stopped {
            self.reading = false;
            return (None, false);
        }
        if self.overtaken {
            self.overtaken = false;
            return (None, true);
        }
        self.reading = false;
        match result {
            Err(err) => {
                self.told = None;
                (Some(PulsedOutcome::Failed(err)), false)
            }
            Ok(val) => {
                if self.told.as_ref() == Some(&val) {
                    (None, false)
                } else {
                    self.told = Some(val.clone());
                    (Some(PulsedOutcome::Value(val)), false)
                }
            }
        }
    }
}
