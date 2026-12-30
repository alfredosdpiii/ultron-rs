//! Client-side server reconciliation, pending-edit replay, fold bridges, and resync matching `text-client.ts`.

use super::anchor::{AcrossFold, AnchorPlace, AnchorRange, FoldBridge, TextAnchor, across_fold, anchor_of, place_of};
use super::change_set::{ChangeSet, change_of, sequential_changes, trimmed_changes};
use super::id_list::{CursorBind, ElementId, IdList, IndexBias};
use super::log::{LogState, TextLog, TextLogError, TextOpened, TextRow, apply_row, apply_row_mut, state_of_snapshot};
use super::mutations::{Mutation, TextChange, TextState, apply_mutation_mut, base36, delete_of};
use super::rope::{RopeText, is_high_surrogate, slice_str_utf16, utf16_code_unit_at, utf16_len_of};
use serde::{Deserialize, Serialize};

/// Maximum UTF-16 code units inserted per batch (`256 KiB` code units, keeping wire frames < 1 MiB).
pub const BATCH_TEXT_MAX: usize = 256 * 1024;

/// A pending batch ready to send to the owner (`textEdit` payload).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutgoingBatch {
    pub lineage: String,
    pub client: u64,
    pub seq: u64,
    pub mutations: Vec<Mutation>,
}

/// Result of applying an incoming [`TextLog`] window on a [`TextClient`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Received {
    Changes { changes: Option<ChangeSet>, own: bool },
    Resync,
}

/// A cursor anchored to the id to its left (`bunch = None` at start of text).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CursorIds(pub Option<String>, pub u64);

/// Result of [`TextClient::resync`] after reading a fresh snapshot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Resynced {
    pub changes: Option<ChangeSet>,
    pub unconfirmed: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BatchState {
    Open,
    Ready,
    Out,
    Taken,
}

#[derive(Clone, Debug)]
struct PendingBatch {
    seq: u64,
    mutations: Vec<Mutation>,
    inserted: usize,
    uncertain: bool,
    state: BatchState,
}

#[derive(Clone, Debug)]
struct OwnRun {
    bunch: String,
    next: u64,
}

#[derive(Clone, Debug)]
struct ClientBridges {
    shown: FoldBridge,
    committed: FoldBridge,
}

struct EditorFrom {
    before: RopeText,
    undo: ChangeSet,
}

/// Shared text replica on a client: tracks owner state, replays pending batches, and bridges folds.
#[derive(Clone, Debug)]
pub struct TextClient {
    server: LogState,
    client: u64,
    shown: TextState,
    pending_changes: ChangeSet,
    pending: Vec<PendingBatch>,
    next_seq: u64,
    bunches: u64,
    run: Option<OwnRun>,
    bridge: Option<ClientBridges>,
}

impl TextClient {
    pub fn new(opened: &TextOpened) -> Result<Self, TextLogError> {
        let server = state_of_snapshot(&opened.snapshot)?;
        let shown = server.text.clone();
        let pending_changes = ChangeSet::empty(shown.text.utf16_len());
        Ok(Self {
            server,
            client: opened.client,
            shown,
            pending_changes,
            pending: Vec::new(),
            next_seq: 1,
            bunches: 0,
            run: None,
            bridge: None,
        })
    }

    pub fn text(&self) -> &RopeText {
        &self.shown.text
    }

    pub fn ids(&self) -> &IdList {
        &self.shown.ids
    }

    pub fn client(&self) -> u64 {
        self.client
    }

    pub fn lineage(&self) -> &str {
        &self.server.lineage
    }

    pub fn counter(&self) -> u64 {
        self.server.counter
    }

    pub fn sending(&self) -> bool {
        self.pending.iter().any(|b| b.state == BatchState::Out)
    }

    pub fn pending(&self) -> bool {
        !self.pending.is_empty()
    }

    pub fn committed_text(&self) -> &RopeText {
        &self.server.text.text
    }

    fn apply_one_edit_mutation(&mut self, mutation: Option<Mutation>, made: &mut ChangeSet) -> bool {
        let Some(m) = mutation else {
            return false;
        };
        let Some(change) = self.take_mutation(m) else {
            return false;
        };
        let Some(cs) = change_to_set(&change, made.new_len()) else {
            return false;
        };
        let Some(next) = made.compose(&cs) else {
            return false;
        };
        *made = next;
        true
    }

    fn apply_edit_stretch(&mut self, from_b: usize, del_len: usize, inserted: &str, made: &mut ChangeSet) -> bool {
        let mut all_ok = true;
        if del_len > 0 {
            let del = delete_of(&self.shown.ids, from_b, from_b + del_len);
            all_ok &= self.apply_one_edit_mutation(del, made);
        }
        let total_u16 = utf16_len_of(inserted);
        let mut at = 0usize;
        while at < total_u16 {
            let end = piece_end(inserted, at, total_u16);
            let piece = slice_str_utf16(inserted, at, end).unwrap_or("");
            let ins = self.insert_of(from_b + at, piece);
            all_ok &= self.apply_one_edit_mutation(ins, made);
            at = end;
        }
        all_ok
    }

    /// Takes local editor `changes` on the shown text into the open batch.
    /// Returns a corrective `ChangeSet` for the editor if any part had to be dropped (e.g. surrogate split).
    pub fn edit(&mut self, changes: &ChangeSet) -> Option<ChangeSet> {
        let before = self.shown.text.clone();
        let mut made = ChangeSet::empty(before.utf16_len());
        let mut dropped = false;
        changes.iter_changes(|from_a, to_a, from_b, _to_b, inserted| {
            if !self.apply_edit_stretch(from_b, to_a - from_a, inserted, &mut made) {
                dropped = true;
            }
        });
        if let Some(composed) = self.pending_changes.compose(&made) {
            self.pending_changes = composed;
        }
        if !dropped {
            return None;
        }
        let after_editor = changes.apply(&before)?;
        let correction = changes.invert(&before)?.compose(&made)?;
        trimmed_changes(&correction, &after_editor)
    }

    /// Marks and returns the oldest unsent batch as `Out`, unless one is already in flight.
    pub fn send(&mut self) -> Option<OutgoingBatch> {
        if self.sending() {
            return None;
        }
        let batch = self
            .pending
            .iter_mut()
            .find(|b| matches!(b.state, BatchState::Open | BatchState::Ready))?;
        batch.state = BatchState::Out;
        Some(OutgoingBatch {
            lineage: self.server.lineage.clone(),
            client: self.client,
            seq: batch.seq,
            mutations: batch.mutations.clone(),
        })
    }

    pub fn answered(&mut self, seq: u64) {
        if let Some(b) = self.pending.iter_mut().find(|b| b.seq == seq) {
            b.state = BatchState::Taken;
        }
    }

    pub fn declined(&mut self, seq: u64) {
        if let Some(b) = self.pending.iter_mut().find(|b| b.seq == seq) {
            b.state = BatchState::Ready;
        }
    }

    pub fn failed(&mut self, seq: u64) {
        if let Some(b) = self.pending.iter_mut().find(|b| b.seq == seq) {
            b.state = BatchState::Ready;
            b.uncertain = true;
        }
    }

    /// Drops permanently refused batch `seq` and replays remaining pending edits.
    pub fn refused(&mut self, seq: u64) -> Option<ChangeSet> {
        let pos = self.pending.iter().position(|b| b.seq == seq)?;
        self.pending.remove(pos);
        let server = self.server.clone();
        let empty = ChangeSet::empty(server.text.text.utf16_len());
        let from = self.editor_from();
        self.replayed(server, empty, from)
    }

    fn drop_acked_pending(&mut self, row: &TextRow) -> bool {
        let TextRow::Edit { client, seq, .. } = row else {
            return false;
        };
        if *client != self.client {
            return false;
        }
        if let Some(pos) = self.pending.iter().position(|b| b.seq == *seq) {
            self.pending.remove(pos);
        }
        true
    }

    fn apply_log_row(&mut self, state: &mut LogState, row: &TextRow) -> (Vec<TextChange>, bool) {
        let own = self.drop_acked_pending(row);
        if let TextRow::Fold { lineage, .. } = row {
            self.refold(state, row, lineage);
        }
        (apply_row_mut(state, row), own)
    }

    /// Applies new rows from `log` onto the owner mirror and replays pending batches over them.
    pub fn receive(&mut self, log: &TextLog) -> Received {
        let unchanged = Received::Changes {
            changes: None,
            own: false,
        };
        if log.lineage.is_empty() {
            return unchanged;
        }
        if log.first > self.server.counter || log.validate_monotonic().is_err() {
            return Received::Resync;
        }
        let start_idx = (self.server.counter - log.first) as usize;
        let Some(new_rows) = log.rows.get(start_idx..).filter(|s| !s.is_empty()) else {
            return if self.server.lineage == log.lineage {
                unchanged
            } else {
                Received::Resync
            };
        };
        let from = self.editor_from();
        let server_len = self.server.text.text.utf16_len();
        let mut state = self.server.clone();
        let mut changes = Vec::new();
        let mut own = false;
        for row in new_rows {
            let (row_changes, row_own) = self.apply_log_row(&mut state, row);
            changes.extend(row_changes);
            own |= row_own;
        }
        if state.lineage != log.lineage {
            return Received::Resync;
        }
        let row_cs = sequential_text_changes(&changes, server_len).unwrap_or_else(|| ChangeSet::empty(server_len));
        Received::Changes {
            changes: self.replayed(state, row_cs, from),
            own,
        }
    }

    fn refold(&mut self, state: &LogState, row: &TextRow, into_lineage: &str) {
        let replayed = replayed_over(&state.text, &self.pending);
        let before_shown = replayed.state.ids;
        let state_len = state.text.text.utf16_len();
        let positional =
            sequential_text_changes(&replayed.changes, state_len).unwrap_or_else(|| ChangeSet::empty(state_len));
        self.pending.clear();
        self.run = None;
        let folded_text = apply_row(state, row).state.text;
        self.shown = folded_text.clone();
        self.pending_changes = ChangeSet::empty(state_len);
        self.edit(&positional);
        self.bridge = Some(ClientBridges {
            shown: FoldBridge {
                from: state.lineage.clone(),
                into: into_lineage.to_owned(),
                before: before_shown,
                after: self.shown.ids.clone(),
            },
            committed: FoldBridge {
                from: state.lineage.clone(),
                into: into_lineage.to_owned(),
                before: state.text.ids.clone(),
                after: folded_text.ids,
            },
        });
    }

    /// Creates an anchor covering UTF-16 range `[from, to)` (`to > from`) in the shown text.
    pub fn anchor(&self, from: usize, to: usize) -> Option<TextAnchor> {
        anchor_of(&self.shown.ids, &self.server.lineage, from, to)
    }

    /// Resolves `anchor` in the shown text (bridging across the most recent fold if needed).
    pub fn range_of(&self, anchor: &TextAnchor) -> AnchorRange {
        self.range_in(&self.shown.ids, self.bridge.as_ref().map(|b| &b.shown), anchor)
    }

    /// Resolves `anchor` in the committed owner text (pending edits excluded).
    pub fn committed_range_of(&self, anchor: &TextAnchor) -> AnchorRange {
        self.range_in(
            &self.server.text.ids,
            self.bridge.as_ref().map(|b| &b.committed),
            anchor,
        )
    }

    fn range_in(&self, ids: &IdList, bridge: Option<&FoldBridge>, anchor: &TextAnchor) -> AnchorRange {
        let resolved = if anchor.lineage == self.server.lineage {
            anchor.clone()
        } else if let Some(br) = bridge
            && anchor.lineage == br.from
            && br.into == self.server.lineage
        {
            match across_fold(br, anchor) {
                AcrossFold::Anchor(a) => a,
                AcrossFold::Deleted => return AnchorRange::Deleted,
                AcrossFold::Unknown => return AnchorRange::Lost,
            }
        } else {
            return AnchorRange::Lost;
        };
        match place_of(ids, &resolved) {
            AnchorPlace::Range { from, to } => AnchorRange::Range {
                from,
                to,
                anchor: resolved,
            },
            AnchorPlace::Deleted => AnchorRange::Deleted,
            AnchorPlace::Unknown => AnchorRange::Lost,
        }
    }

    fn resync_forgotten(&mut self, server: LogState, new_client: u64) -> Resynced {
        let base: Vec<PendingBatch> = self
            .pending
            .iter()
            .filter(|b| b.state == BatchState::Taken)
            .cloned()
            .collect();
        let unconfirmed = self
            .pending
            .iter()
            .filter(|b| b.uncertain && b.state != BatchState::Taken)
            .count();
        self.client = new_client;
        self.bunches = 0;
        let changes = self.remapped(server, &base, |b| b.uncertain && b.state != BatchState::Taken);
        Resynced { changes, unconfirmed }
    }

    /// Resyncs against a fresh snapshot from `textOpen` (in-lineage replay or cross-lineage/new-client position remap).
    pub fn resync(&mut self, opened: &TextOpened) -> Result<Resynced, TextLogError> {
        let server = state_of_snapshot(&opened.snapshot)?;
        self.run = None;
        if opened.client != self.client {
            return Ok(self.resync_forgotten(server, opened.client));
        }
        let taken_seq = opened.taken;
        if server.lineage != self.server.lineage {
            let base: Vec<PendingBatch> = self.pending.iter().filter(|b| b.seq <= taken_seq).cloned().collect();
            let changes = self.remapped(server, &base, |_| false);
            return Ok(Resynced {
                changes,
                unconfirmed: 0,
            });
        }
        let before = self.server.text.text.as_string();
        self.pending.retain(|b| b.seq > taken_seq);
        let diff = change_of(&before, &server.text.text.as_string());
        let from = self.editor_from();
        Ok(Resynced {
            changes: self.replayed(server, diff, from),
            unconfirmed: 0,
        })
    }

    fn remapped(
        &mut self,
        server: LogState,
        base: &[PendingBatch],
        given_up: impl Fn(&PendingBatch) -> bool,
    ) -> Option<ChangeSet> {
        let shown_before = self.shown.text.clone();
        let from_state = replayed_over(&self.server.text, base).state;
        let rest: Vec<PendingBatch> = self
            .pending
            .iter()
            .filter(|b| !base.iter().any(|x| x.seq == b.seq))
            .cloned()
            .collect();
        let (kept, all) = without_given_up(&from_state, &rest, given_up);
        let diff = change_of(&from_state.text.as_string(), &server.text.text.as_string());
        let server_len = server.text.text.utf16_len();
        self.server = server.clone();
        self.shown = server.text;
        self.pending.clear();
        self.pending_changes = ChangeSet::empty(server_len);
        if let Some(mapped_kept) = kept.map(&diff, false) {
            self.edit(&mapped_kept);
        }
        let total = all
            .invert(&from_state.text)?
            .compose(&diff)?
            .compose(&self.pending_changes)?;
        trimmed_changes(&total, &shown_before)
    }

    pub fn cursor_at(&self, position: usize) -> CursorIds {
        match self.shown.ids.cursor_at(position, CursorBind::Left).flatten() {
            None => CursorIds(None, 0),
            Some(id) => CursorIds(Some(id.bunch_id), id.counter),
        }
    }

    pub fn position_of(&self, cursor: &CursorIds) -> Option<usize> {
        let Some(ref bunch) = cursor.0 else {
            return Some(0);
        };
        let id = ElementId::new(bunch, cursor.1);
        self.shown
            .ids
            .is_known(&id)
            .then(|| self.shown.ids.cursor_index(Some(&id), CursorBind::Left).unwrap_or(0))
    }

    fn replayed(&mut self, server: LogState, rows: ChangeSet, from: EditorFrom) -> Option<ChangeSet> {
        let server_len = server.text.text.utf16_len();
        self.server = server;
        let replayed = replayed_over(&self.server.text, &self.pending);
        let redo =
            sequential_text_changes(&replayed.changes, server_len).unwrap_or_else(|| ChangeSet::empty(server_len));
        self.shown = replayed.state;
        self.pending_changes = redo.clone();
        if from.undo.is_empty() {
            return (!(rows.is_empty() && redo.is_empty()))
                .then(|| rows.compose(&redo))
                .flatten();
        }
        let combined = from.undo.compose(&rows)?.compose(&redo)?;
        trimmed_changes(&combined, &from.before)
    }

    fn editor_from(&self) -> EditorFrom {
        let undo = self
            .pending_changes
            .invert(&self.server.text.text)
            .unwrap_or_else(|| ChangeSet::empty(self.shown.text.utf16_len()));
        EditorFrom {
            before: self.shown.text.clone(),
            undo,
        }
    }

    fn take_mutation(&mut self, mutation: Mutation) -> Option<TextChange> {
        let delete_ids = matches!(mutation, Mutation::Delete { .. }).then(|| self.shown.ids.clone());
        let change = apply_mutation_mut(&mut self.shown, &mutation)?;
        let size = utf16_len_of(&change.insert);
        if let Some(open) = self.pending.last_mut()
            && open.state == BatchState::Open
            && open.inserted + size > BATCH_TEXT_MAX
        {
            open.state = BatchState::Ready;
        }
        let batch = self.open_batch();
        batch.inserted += size;
        let joined = batch
            .mutations
            .last()
            .and_then(|last| joined_of(last, &mutation, delete_ids.as_ref()));
        match joined {
            Some(merged) => {
                if let Some(slot) = batch.mutations.last_mut() {
                    *slot = merged;
                }
            }
            None => batch.mutations.push(mutation),
        }
        Some(change)
    }

    fn open_batch(&mut self) -> &mut PendingBatch {
        let needs_new = self.pending.last().is_none_or(|b| b.state != BatchState::Open);
        if needs_new {
            let seq = self.next_seq;
            self.next_seq += 1;
            self.pending.push(PendingBatch {
                seq,
                mutations: Vec::new(),
                inserted: 0,
                uncertain: false,
                state: BatchState::Open,
            });
        }
        let last_idx = self.pending.len() - 1;
        &mut self.pending[last_idx]
    }

    fn insert_of(&mut self, at: usize, content: &str) -> Option<Mutation> {
        if content.is_empty() || self.shown.text.splits_pair(at) {
            return None;
        }
        let after = if at == 0 { None } else { self.shown.ids.at(at - 1) };
        let in_word = is_in_word(&self.shown.text, at, content);
        let content_u16 = utf16_len_of(content) as u64;
        if let Some(ref a) = after
            && let Some(ref mut run) = self.run
            && a.bunch_id == run.bunch
            && a.counter + 1 == run.next
        {
            run.next += content_u16;
            return Some(Mutation::InsertNext {
                in_word,
                bunch: a.bunch_id.clone(),
                counter: a.counter,
                text: content.to_owned(),
            });
        }
        let bunch = format!("{}.{}", base36(self.client), base36(self.bunches));
        self.bunches += 1;
        self.run = Some(OwnRun {
            bunch: bunch.clone(),
            next: content_u16,
        });
        Some(Mutation::InsertNew {
            in_word,
            after_bunch: after.as_ref().map(|a| a.bunch_id.clone()),
            after_counter: after.map_or(0, |a| a.counter),
            bunch,
            counter: 0,
            text: content.to_owned(),
        })
    }
}

fn is_word_code_unit(code: u16) -> bool {
    char::from_u32(u32::from(code)).is_some_and(|ch| ch.is_alphanumeric() || ch == '_')
}

fn is_in_word(text: &RopeText, at: usize, content: &str) -> bool {
    let first_word = utf16_code_unit_at(content, 0).is_some_and(is_word_code_unit);
    if !first_word {
        return false;
    }
    let left_word = at > 0 && text.code_unit_at(at - 1).is_some_and(is_word_code_unit);
    let right_word = text.code_unit_at(at).is_some_and(is_word_code_unit);
    left_word || right_word
}

fn piece_end(text: &str, at: usize, total_u16: usize) -> usize {
    let end = at + BATCH_TEXT_MAX;
    if end >= total_u16 {
        return total_u16;
    }
    if utf16_code_unit_at(text, end - 1).is_some_and(is_high_surrogate) {
        end - 1
    } else {
        end
    }
}

struct ReplayedState {
    state: TextState,
    changes: Vec<TextChange>,
}

fn replayed_over(state: &TextState, batches: &[PendingBatch]) -> ReplayedState {
    let mut over = state.clone();
    let mut changes = Vec::new();
    for batch in batches {
        for mutation in &batch.mutations {
            if let Some(change) = apply_mutation_mut(&mut over, mutation) {
                changes.push(change);
            }
        }
    }
    ReplayedState { state: over, changes }
}

struct GivenUpFold {
    over: TextState,
    text: RopeText,
    kept: ChangeSet,
    to_kept: ChangeSet,
    all_changes: Vec<TextChange>,
}

impl GivenUpFold {
    fn new(from: &TextState) -> Self {
        let len = from.text.utf16_len();
        Self {
            over: from.clone(),
            text: from.text.clone(),
            kept: ChangeSet::empty(len),
            to_kept: ChangeSet::empty(len),
            all_changes: Vec::new(),
        }
    }

    fn apply_one(&mut self, mutation: &Mutation, drop_batch: bool) {
        let mut next = self.over.clone();
        let Some(change) = apply_mutation_mut(&mut next, mutation) else {
            return;
        };
        let Some(cs) = change_to_set(&change, self.text.utf16_len()) else {
            return;
        };
        self.over = next;
        self.all_changes.push(change);
        if drop_batch {
            if let Some(inv) = cs.invert(&self.text)
                && let Some(composed) = inv.compose(&self.to_kept)
            {
                self.to_kept = composed;
            }
        } else if let Some(mapped) = cs.map(&self.to_kept, false)
            && let Some(next_kept) = self.kept.compose(&mapped)
            && let Some(next_to_kept) = self.to_kept.map(&cs, false)
        {
            self.kept = next_kept;
            self.to_kept = next_to_kept;
        }
        if let Some(applied_text) = cs.apply(&self.text) {
            self.text = applied_text;
        }
    }
}

fn without_given_up(
    from: &TextState,
    batches: &[PendingBatch],
    given_up: impl Fn(&PendingBatch) -> bool,
) -> (ChangeSet, ChangeSet) {
    let base_len = from.text.utf16_len();
    let mut fold = GivenUpFold::new(from);
    for batch in batches {
        let drop_batch = given_up(batch);
        for mutation in &batch.mutations {
            fold.apply_one(mutation, drop_batch);
        }
    }
    let all = sequential_text_changes(&fold.all_changes, base_len).unwrap_or_else(|| ChangeSet::empty(base_len));
    (fold.kept, all)
}

fn change_to_set(change: &TextChange, length: usize) -> Option<ChangeSet> {
    ChangeSet::from_single(change.from, change.to, &change.insert, length)
}

fn sequential_text_changes(changes: &[TextChange], length: usize) -> Option<ChangeSet> {
    let tuples: Vec<(usize, usize, &str)> = changes.iter().map(|c| (c.from, c.to, c.insert.as_str())).collect();
    sequential_changes(&tuples, length)
}

struct DeleteSpan {
    start: ElementId,
    end: ElementId,
    length: usize,
}

fn as_delete_span(m: &Mutation) -> Option<DeleteSpan> {
    match m {
        Mutation::Delete {
            start_bunch,
            start_counter,
            end_bunch,
            end_counter,
            length,
        } => Some(DeleteSpan {
            start: ElementId::new(start_bunch, *start_counter),
            end: ElementId::new(end_bunch, *end_counter),
            length: *length,
        }),
        _ => None,
    }
}

fn joined_insert(last: &Mutation, next_bunch: &str, next_counter: u64, next_text: &str) -> Option<Mutation> {
    match last {
        Mutation::InsertNext {
            in_word,
            bunch,
            counter,
            text,
        } if bunch == next_bunch && *counter + utf16_len_of(text) as u64 == next_counter => {
            Some(Mutation::InsertNext {
                in_word: *in_word,
                bunch: bunch.clone(),
                counter: *counter,
                text: format!("{text}{next_text}"),
            })
        }
        Mutation::InsertNew {
            in_word,
            after_bunch,
            after_counter,
            bunch,
            counter,
            text,
        } if bunch == next_bunch && *counter + utf16_len_of(text) as u64 - 1 == next_counter => {
            Some(Mutation::InsertNew {
                in_word: *in_word,
                after_bunch: after_bunch.clone(),
                after_counter: *after_counter,
                bunch: bunch.clone(),
                counter: *counter,
                text: format!("{text}{next_text}"),
            })
        }
        _ => None,
    }
}

fn joined_delete(last: &Mutation, next: &Mutation, ids: &IdList) -> Option<Mutation> {
    let (a, b) = (as_delete_span(last)?, as_delete_span(next)?);
    if !ids.is_known(&a.start) || !ids.is_known(&a.end) || ids.has(&a.start) || ids.has(&a.end) {
        return None;
    }
    let place = ids.index_of(&a.start, IndexBias::Right)?;
    if ids.index_of(&b.end, IndexBias::Left)? + 1 == place {
        return Some(Mutation::Delete {
            start_bunch: b.start.bunch_id,
            start_counter: b.start.counter,
            end_bunch: a.end.bunch_id,
            end_counter: a.end.counter,
            length: a.length + b.length,
        });
    }
    if ids.index_of(&b.start, IndexBias::Right)? == place {
        return Some(Mutation::Delete {
            start_bunch: a.start.bunch_id,
            start_counter: a.start.counter,
            end_bunch: b.end.bunch_id,
            end_counter: b.end.counter,
            length: a.length + b.length,
        });
    }
    None
}

fn joined_of(last: &Mutation, next: &Mutation, ids: Option<&IdList>) -> Option<Mutation> {
    match next {
        Mutation::InsertNext {
            bunch, counter, text, ..
        } => joined_insert(last, bunch, *counter, text),
        Mutation::Delete { .. } => joined_delete(last, next, ids?),
        Mutation::InsertNew { .. } => None,
    }
}
