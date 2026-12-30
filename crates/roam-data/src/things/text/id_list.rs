//! Persistent O(log n) `articulated` 1.4.0 `IdList` CRDT with run compression, tombstones, and `CompactSavedIdList`.

use super::avl::{AvlMap, Summary, UnitSummary};
use serde::{Deserialize, Serialize};
use std::fmt;
use std::sync::Arc;

/// Stable character identifier `(bunchId, counter)` matching `articulated` 1.4.0 `ElementId`.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ElementId {
    pub bunch_id: String,
    pub counter: u64,
}

impl ElementId {
    pub fn new(bunch_id: impl Into<String>, counter: u64) -> Self {
        Self {
            bunch_id: bunch_id.into(),
            counter,
        }
    }
}

/// Bias when resolving the index of a deleted (tombstone) id via [`IdList::index_of`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IndexBias {
    None,
    Left,
    Right,
}

/// Binding side for [`IdList::cursor_at`] and [`IdList::cursor_index`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CursorBind {
    Left,
    Right,
}

/// One run in [`IdList::save`] / [`IdList::load`], matching `articulated` `SavedIdListItem`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SavedIdListItem {
    pub bunch_id: String,
    pub start_counter: u64,
    pub count: u64,
    pub is_deleted: bool,
}

/// Compact wire encoding matching `articulated` 1.4.0 `CompactSavedIdList`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompactSavedIdList {
    pub bunch_ids: Vec<String>,
    pub signed_counts: Vec<i64>,
    pub start_counter_deltas: Vec<i64>,
    pub start_counter_values: Vec<i64>,
}

/// Errors returned by [`IdList`] operations.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IdListError {
    UnknownAfter,
    AlreadyKnown,
    CounterOverflow,
    InvalidSavedFormat(String),
}

impl fmt::Display for IdListError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownAfter => f.write_str("insert anchor id is unknown"),
            Self::AlreadyKnown => f.write_str("one or more inserted ids are already known"),
            Self::CounterOverflow => f.write_str("element counter overflow"),
            Self::InvalidSavedFormat(msg) => write!(f, "invalid saved id list: {msg}"),
        }
    }
}

impl std::error::Error for IdListError {}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Run {
    bunch_id: Arc<str>,
    start: u64,
    count: u64,
    deleted: bool,
}

impl Run {
    #[inline]
    fn present_len(&self) -> u64 {
        if self.deleted { 0 } else { self.count }
    }

    #[inline]
    fn end(&self) -> u64 {
        self.start + self.count
    }

    fn can_merge_with(&self, next: &Self) -> bool {
        self.deleted == next.deleted && self.bunch_id == next.bunch_id && self.end() == next.start
    }

    fn with_slice(&self, start: u64, count: u64, deleted: bool) -> Self {
        Self {
            bunch_id: Arc::clone(&self.bunch_id),
            start,
            count,
            deleted,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct RunSummary {
    present: u64,
    total: u64,
    present_runs: usize,
    deleted_runs: usize,
}

impl Summary<Run> for RunSummary {
    fn of(val: &Run) -> Self {
        if val.deleted {
            Self {
                present: 0,
                total: val.count,
                present_runs: 0,
                deleted_runs: 1,
            }
        } else {
            Self {
                present: val.count,
                total: val.count,
                present_runs: 1,
                deleted_runs: 0,
            }
        }
    }

    fn combine(left: &Self, val: &Run, right: &Self) -> Self {
        let own = Self::of(val);
        Self {
            present: left.present + own.present + right.present,
            total: left.total + own.total + right.total,
            present_runs: left.present_runs + own.present_runs + right.present_runs,
            deleted_runs: left.deleted_runs + own.deleted_runs + right.deleted_runs,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct BunchPiece {
    count: u64,
    order_key: u128,
    deleted: bool,
}

type OrderTree = AvlMap<u128, Run, RunSummary>;
type PieceTree = AvlMap<u64, BunchPiece, UnitSummary>;
type BunchTree = AvlMap<Arc<str>, PieceTree, UnitSummary>;

const OPEN_EDGE_STRIDE: u128 = 1u128 << 64;

fn split_step(lk: u128, rk: u128, slots: u128) -> u128 {
    let raw = (rk - lk) / slots;
    if rk == u128::MAX && lk > 0 {
        raw.min(OPEN_EDGE_STRIDE)
    } else {
        raw
    }
}

/// Persistent O(log n) `IdList` (`Clone` is O(1)), matching `articulated` 1.4.0 semantics.
#[derive(Clone, Default, Debug)]
pub struct IdList {
    runs: OrderTree,
    bunches: BunchTree,
}

impl IdList {
    pub fn new() -> Self {
        Self::default()
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.runs.summary().present as usize
    }

    #[inline]
    pub fn total_len(&self) -> usize {
        self.runs.summary().total as usize
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Returns `(present_runs, deleted_runs)` in O(1).
    pub fn run_counts(&self) -> (usize, usize) {
        let s = self.runs.summary();
        (s.present_runs, s.deleted_runs)
    }

    fn find_piece(&self, bunch_id: &str, counter: u64) -> Option<(u64, &BunchPiece)> {
        let pieces = self.bunches.get(bunch_id)?;
        let (&start, piece) = pieces.floor(&counter)?;
        (counter < start + piece.count).then_some((start, piece))
    }

    /// True if `id` is known (either present or a deleted tombstone).
    pub fn is_known(&self, id: &ElementId) -> bool {
        self.find_piece(&id.bunch_id, id.counter).is_some()
    }

    /// True if `id` is currently present (known and not deleted).
    pub fn has(&self, id: &ElementId) -> bool {
        self.find_piece(&id.bunch_id, id.counter)
            .is_some_and(|(_, p)| !p.deleted)
    }

    /// Highest known counter (present or deleted) in `bunch_id`.
    pub fn max_counter(&self, bunch_id: &str) -> Option<u64> {
        let pieces = self.bunches.get(bunch_id)?;
        let (&start, piece) = pieces.max_entry()?;
        Some(start + piece.count - 1)
    }

    /// Returns the present `ElementId` at 0-based UTF-16 `index`.
    pub fn at(&self, index: usize) -> Option<ElementId> {
        let target = index as u64;
        if target >= self.runs.summary().present {
            return None;
        }
        let (_, run, offset) = self.runs.find_by_weight(target, |s| s.present, Run::present_len)?;
        Some(ElementId {
            bunch_id: run.bunch_id.to_string(),
            counter: run.start + offset,
        })
    }

    /// Index of `id` among present elements, applying `bias` when `id` is deleted.
    /// Returns `None` if `id` is unknown.
    pub fn index_of(&self, id: &ElementId, bias: IndexBias) -> Option<isize> {
        let (start, piece) = self.find_piece(&id.bunch_id, id.counter)?;
        let prefix = self
            .runs
            .prefix_sum(&piece.order_key, |s| s.present, Run::present_len)?;
        if !piece.deleted {
            return Some((prefix + (id.counter - start)) as isize);
        }
        match bias {
            IndexBias::None => Some(-1),
            IndexBias::Left => Some(prefix as isize - 1),
            IndexBias::Right => Some(prefix as isize),
        }
    }

    /// Cursor id at gap `index` (`0..=len()`), matching `articulated` `cursorAt(index, bind)`.
    pub fn cursor_at(&self, index: usize, bind: CursorBind) -> Option<Option<ElementId>> {
        let len = self.len();
        if index > len {
            return None;
        }
        match bind {
            CursorBind::Left => Some((index > 0).then(|| self.at(index - 1)).flatten()),
            CursorBind::Right => Some((index < len).then(|| self.at(index)).flatten()),
        }
    }

    /// Resolves `cursor` back to a UTF-16 gap index (`0..=len()`), matching `articulated` `cursorIndex`.
    pub fn cursor_index(&self, cursor: Option<&ElementId>, bind: CursorBind) -> Option<usize> {
        match (cursor, bind) {
            (None, CursorBind::Left) => Some(0),
            (None, CursorBind::Right) => Some(self.len()),
            (Some(id), CursorBind::Left) => Some((self.index_of(id, IndexBias::Left)? + 1) as usize),
            (Some(id), CursorBind::Right) => Some(self.index_of(id, IndexBias::Right)? as usize),
        }
    }

    fn has_overlap(&self, bunch: &Arc<str>, start: u64, end: u64) -> bool {
        let Some(pieces) = self.bunches.get(bunch) else {
            return false;
        };
        if let Some((&p_start, p)) = pieces.floor(&start)
            && p_start + p.count > start
        {
            return true;
        }
        pieces.strict_next(&start).is_some_and(|(&n_start, _)| n_start < end)
    }

    fn put_run_mut(&mut self, key: u128, run: Run) {
        let piece = BunchPiece {
            count: run.count,
            order_key: key,
            deleted: run.deleted,
        };
        let start = run.start;
        let bunch_id = Arc::clone(&run.bunch_id);
        self.runs.insert_mut(key, run);
        self.bunches.upsert_with_mut(bunch_id, PieceTree::default, |pieces| {
            pieces.insert_mut(start, piece);
        });
    }

    fn put_split_pair_mut(&mut self, keys: (u128, u128), left: Run, right: Run) {
        let bunch = Arc::clone(&left.bunch_id);
        let entries = [
            (
                left.start,
                BunchPiece {
                    count: left.count,
                    order_key: keys.0,
                    deleted: left.deleted,
                },
            ),
            (
                right.start,
                BunchPiece {
                    count: right.count,
                    order_key: keys.1,
                    deleted: right.deleted,
                },
            ),
        ];
        self.runs.insert_mut(keys.0, left);
        self.runs.insert_mut(keys.1, right);
        self.bunches.upsert_with_mut(bunch, PieceTree::default, |pieces| {
            for (start, piece) in entries {
                pieces.insert_mut(start, piece);
            }
        });
    }

    fn remove_run_mut(&mut self, key: u128, run: &Run) {
        self.runs.remove_mut(&key);
        let mut became_empty = false;
        if self.bunches.get(&run.bunch_id).is_some() {
            self.bunches
                .upsert_with_mut(Arc::clone(&run.bunch_id), PieceTree::default, |pieces| {
                    pieces.remove_mut(&run.start);
                    became_empty = pieces.is_empty();
                });
            if became_empty {
                self.bunches.remove_mut(&run.bunch_id);
            }
        }
    }

    fn relabel_window_mut(&mut self, anchor_key: u128) {
        let (lo_bound, hi_bound, window_runs) = self.pick_relabel_window(anchor_key);
        let count = window_runs.len() as u128;
        if count == 0 {
            return;
        }
        let mut step = ((hi_bound - lo_bound) / (count + 1)).max(1);
        if hi_bound == u128::MAX && lo_bound > 0 {
            step = step.min(OPEN_EDGE_STRIDE);
        }
        for (old_key, _) in &window_runs {
            self.runs.remove_mut(old_key);
        }
        for (idx, (_, run)) in window_runs.into_iter().enumerate() {
            self.put_run_mut(lo_bound + step * (idx as u128 + 1), run);
        }
    }

    fn pick_relabel_window(&self, anchor_key: u128) -> (u128, u128, Vec<(u128, Run)>) {
        let mut bits = 16u32;
        while bits < 128 {
            let mask = (1u128 << bits) - 1;
            let lo = anchor_key & !mask;
            let hi = anchor_key | mask;
            let n = self.runs.count_range(&lo, &hi) as u128;
            if n.saturating_mul(1u128 << 32) < hi - lo {
                let lo_bound = self.runs.strict_prev(&lo).map_or(0, |(&k, _)| k);
                let hi_bound = self.runs.strict_next(&hi).map_or(u128::MAX, |(&k, _)| k);
                return (lo_bound, hi_bound, self.runs.range_vec(&lo, &hi));
            }
            bits += 8;
        }
        (0, u128::MAX, self.runs.to_vec())
    }

    fn alloc_keys_between_mut(&mut self, left_key: u128, right_key: u128, needed: u128) -> (u128, u128) {
        if right_key.saturating_sub(left_key) > needed {
            return (left_key, right_key);
        }
        let left_ref = (left_key != 0)
            .then(|| self.runs.get(&left_key).map(|r| (Arc::clone(&r.bunch_id), r.start)))
            .flatten();
        self.relabel_window_mut(left_key);
        let new_left = left_ref
            .and_then(|(b, s)| self.find_piece(&b, s).map(|(_, p)| p.order_key))
            .unwrap_or(0);
        let new_right = self.runs.strict_next(&new_left).map_or(u128::MAX, |(&k, _)| k);
        (new_left, new_right)
    }

    fn coalesce_left_mut(&mut self, key: u128) -> u128 {
        let Some((prev_key, merged, run_owned)) = self.runs.get(&key).and_then(|run| {
            let (&pk, prev_run) = self.runs.strict_prev(&key)?;
            prev_run.can_merge_with(run).then(|| {
                (
                    pk,
                    prev_run.with_slice(prev_run.start, prev_run.count + run.count, prev_run.deleted),
                    run.clone(),
                )
            })
        }) else {
            return key;
        };
        self.remove_run_mut(key, &run_owned);
        self.put_run_mut(prev_key, merged);
        prev_key
    }

    fn coalesce_right_mut(&mut self, key: u128) {
        let Some((next_key, merged, next_owned)) = self.runs.get(&key).and_then(|run| {
            let (&nk, next_run) = self.runs.strict_next(&key)?;
            run.can_merge_with(next_run).then(|| {
                (
                    nk,
                    run.with_slice(run.start, run.count + next_run.count, run.deleted),
                    next_run.clone(),
                )
            })
        }) else {
            return;
        };
        self.remove_run_mut(next_key, &next_owned);
        self.put_run_mut(key, merged);
    }

    fn coalesce_at_mut(&mut self, key: u128) {
        let cur_key = self.coalesce_left_mut(key);
        self.coalesce_right_mut(cur_key);
    }

    fn resolve_after(&self, after: Option<&ElementId>, require_present: bool) -> Option<(usize, Option<(u128, u64)>)> {
        let Some(a) = after else {
            return Some((0, None));
        };
        let (start, piece) = self.find_piece(&a.bunch_id, a.counter)?;
        if require_present && piece.deleted {
            return None;
        }
        let prefix = self
            .runs
            .prefix_sum(&piece.order_key, |s| s.present, Run::present_len)?;
        let at = if piece.deleted {
            prefix as usize
        } else {
            (prefix + (a.counter - start) + 1) as usize
        };
        Some((at, Some((piece.order_key, a.counter + 1))))
    }

    fn build_new_run(&self, new_id: ElementId, count: usize) -> Result<Run, IdListError> {
        let count_u64 = count as u64;
        let new_end = new_id
            .counter
            .checked_add(count_u64)
            .ok_or(IdListError::CounterOverflow)?;
        let bunch: Arc<str> = Arc::from(new_id.bunch_id.as_str());
        if self.has_overlap(&bunch, new_id.counter, new_end) {
            return Err(IdListError::AlreadyKnown);
        }
        Ok(Run {
            bunch_id: bunch,
            start: new_id.counter,
            count: count_u64,
            deleted: false,
        })
    }

    /// Validates and inserts `count` ids after `after` in one pass, checking `can_insert_at(at)` before mutating.
    pub fn insert_after_indexed_mut(
        &mut self,
        after: Option<&ElementId>,
        new_id: ElementId,
        count: usize,
        require_present_after: bool,
        can_insert_at: impl FnOnce(usize) -> bool,
    ) -> Option<usize> {
        if count == 0 {
            return None;
        }
        let (at, after_key) = self.resolve_after(after, require_present_after)?;
        if !can_insert_at(at) {
            return None;
        }
        let new_run = self.build_new_run(new_id, count).ok()?;
        match after_key {
            None => self.insert_between_mut(0, new_run),
            Some((run_key, split_at)) => self.insert_after_key_mut(run_key, split_at, new_run),
        }
        Some(at)
    }

    /// Inserts `count` consecutive ids starting at `new_id` immediately after `after` (`None` = list start).
    pub fn insert_after(
        &self,
        after: Option<&ElementId>,
        new_id: ElementId,
        count: usize,
    ) -> Result<Self, IdListError> {
        if count == 0 {
            if let Some(a) = after
                && !self.is_known(a)
            {
                return Err(IdListError::UnknownAfter);
            }
            return Ok(self.clone());
        }
        let new_run = self.build_new_run(new_id, count)?;
        let mut next = self.clone();
        match after {
            None => next.insert_between_mut(0, new_run),
            Some(a) => {
                let run_key = next
                    .find_piece(&a.bunch_id, a.counter)
                    .ok_or(IdListError::UnknownAfter)?
                    .1
                    .order_key;
                next.insert_after_key_mut(run_key, a.counter + 1, new_run);
            }
        }
        Ok(next)
    }

    fn insert_between_mut(&mut self, left_key: u128, new_run: Run) {
        let right_key = if left_key == 0 {
            self.runs.min_entry().map_or(u128::MAX, |(&k, _)| k)
        } else {
            self.runs.strict_next(&left_key).map_or(u128::MAX, |(&k, _)| k)
        };
        let (lk, rk) = self.alloc_keys_between_mut(left_key, right_key, 1);
        let mid_key = if lk == 0 && rk < u128::MAX && rk > OPEN_EDGE_STRIDE.saturating_mul(2) {
            rk - OPEN_EDGE_STRIDE
        } else {
            lk + split_step(lk, rk, 2)
        };
        self.put_run_mut(mid_key, new_run);
        self.coalesce_at_mut(mid_key);
    }

    fn insert_after_key_mut(&mut self, run_key: u128, split_at: u64, new_run: Run) {
        let Some(run) = self.runs.get(&run_key).cloned() else {
            return;
        };
        if split_at == run.end() {
            self.insert_between_mut(run_key, new_run);
            return;
        }
        let right_key = self.runs.strict_next(&run_key).map_or(u128::MAX, |(&k, _)| k);
        let (lk, rk) = self.alloc_keys_between_mut(run_key, right_key, 2);
        let step = split_step(lk, rk, 3);
        let left = run.with_slice(run.start, split_at - run.start, run.deleted);
        let right = run.with_slice(split_at, run.end() - split_at, run.deleted);
        self.put_split_pair_mut((lk, lk + step * 2), left, right);
        self.put_run_mut(lk + step, new_run);
    }

    fn split_deleted_parts(run: &Run, offset: u64, take: u64, deleted: bool) -> (Vec<Run>, usize) {
        let mut parts: Vec<Run> = Vec::with_capacity(3);
        let mut mid_idx = 0usize;
        if offset > 0 {
            parts.push(run.with_slice(run.start, offset, run.deleted));
            mid_idx = 1;
        }
        parts.push(run.with_slice(run.start + offset, take, deleted));
        if offset + take < run.count {
            parts.push(run.with_slice(run.start + offset + take, run.count - offset - take, run.deleted));
        }
        (parts, mid_idx)
    }

    fn set_run_subrange_deleted_mut(&mut self, run_key: u128, offset: u64, take: u64, deleted: bool) {
        let Some(run) = self.runs.get(&run_key).cloned() else {
            return;
        };
        if run.deleted == deleted || take == 0 {
            return;
        }
        let (parts, mid_idx) = Self::split_deleted_parts(&run, offset, take, deleted);
        let right_key = self.runs.strict_next(&run_key).map_or(u128::MAX, |(&k, _)| k);
        let (lk, rk) = self.alloc_keys_between_mut(run_key, right_key, (parts.len() - 1) as u128);
        let step = split_step(lk, rk, parts.len() as u128);
        self.remove_run_mut(lk, &run);
        for (i, part) in parts.into_iter().enumerate() {
            self.put_run_mut(lk + step * (i as u128), part);
        }
        self.coalesce_at_mut(lk + step * (mid_idx as u128));
    }

    /// Marks `id` as deleted (tombstone), coalescing adjacent deleted runs. No-op if unknown or already deleted.
    pub fn delete(&self, id: &ElementId) -> Self {
        let Some((start, piece)) = self.find_piece(&id.bunch_id, id.counter) else {
            return self.clone();
        };
        if piece.deleted {
            return self.clone();
        }
        let mut next = self.clone();
        next.set_run_subrange_deleted_mut(piece.order_key, id.counter - start, 1, true);
        next
    }

    /// Restores a deleted tombstone `id` to present, coalescing adjacent present runs. No-op if unknown or already present.
    pub fn undelete(&self, id: &ElementId) -> Self {
        let Some((start, piece)) = self.find_piece(&id.bunch_id, id.counter) else {
            return self.clone();
        };
        if !piece.deleted {
            return self.clone();
        }
        let mut next = self.clone();
        next.set_run_subrange_deleted_mut(piece.order_key, id.counter - start, 1, false);
        next
    }

    /// Deletes all present elements in UTF-16 index range `[from, to)` in place (copy-on-write).
    pub fn delete_present_range_mut(&mut self, from: usize, to: usize) {
        if from >= to || to > self.len() {
            return;
        }
        let mut rem = (to - from) as u64;
        let target = from as u64;
        while rem > 0 {
            let Some((&run_key, run, offset)) = self.runs.find_by_weight(target, |s| s.present, Run::present_len)
            else {
                break;
            };
            let take = rem.min(run.count - offset);
            self.set_run_subrange_deleted_mut(run_key, offset, take, true);
            rem -= take;
        }
    }

    /// Deletes all present elements in UTF-16 index range `[from, to)` in O(runs_touched * log n).
    pub fn delete_present_range(&self, from: usize, to: usize) -> Self {
        let mut next = self.clone();
        next.delete_present_range_mut(from, to);
        next
    }

    /// Serializes runs in list order (canonical run-compressed form).
    pub fn save(&self) -> Vec<SavedIdListItem> {
        self.runs
            .to_vec()
            .into_iter()
            .map(|(_, r)| SavedIdListItem {
                bunch_id: r.bunch_id.to_string(),
                start_counter: r.start,
                count: r.count,
                is_deleted: r.deleted,
            })
            .collect()
    }

    /// Loads an `IdList` from run items, coalescing adjacent compatible runs and rejecting overlapping ids.
    pub fn load(items: &[SavedIdListItem]) -> Result<Self, IdListError> {
        let mut coalesced: Vec<Run> = Vec::with_capacity(items.len());
        for item in items {
            if item.bunch_id.is_empty() {
                return Err(IdListError::InvalidSavedFormat("empty bunchId".into()));
            }
            if item.count == 0 {
                return Err(IdListError::InvalidSavedFormat("zero run count".into()));
            }
            item.start_counter
                .checked_add(item.count)
                .ok_or(IdListError::CounterOverflow)?;
            let run = Run {
                bunch_id: Arc::from(item.bunch_id.as_str()),
                start: item.start_counter,
                count: item.count,
                deleted: item.is_deleted,
            };
            if let Some(prev) = coalesced.last_mut()
                && prev.can_merge_with(&run)
            {
                prev.count += run.count;
            } else {
                coalesced.push(run);
            }
        }
        let n = coalesced.len() as u128;
        if n == 0 {
            return Ok(Self::new());
        }
        let step = u128::MAX / (n + 1);
        let mut list = Self::new();
        for (idx, run) in coalesced.into_iter().enumerate() {
            if list.has_overlap(&run.bunch_id, run.start, run.end()) {
                return Err(IdListError::AlreadyKnown);
            }
            list.put_run_mut(step * (idx as u128 + 1), run);
        }
        Ok(list)
    }

    /// Encodes this `IdList` into `articulated` 1.4.0 `CompactSavedIdList` JSON format.
    pub fn save_compact(&self) -> CompactSavedIdList {
        let runs = self.runs.to_vec();
        let mut out = CompactSavedIdList {
            bunch_ids: Vec::with_capacity(runs.len()),
            signed_counts: Vec::with_capacity(runs.len()),
            start_counter_deltas: Vec::new(),
            start_counter_values: Vec::new(),
        };
        let mut last_idx = 0usize;
        for (i, (_, run)) in runs.into_iter().enumerate() {
            out.bunch_ids.push(run.bunch_id.to_string());
            out.signed_counts.push(if run.deleted {
                -(run.count as i64)
            } else {
                run.count as i64
            });
            if run.start != 0 {
                out.start_counter_deltas.push((i - last_idx) as i64);
                out.start_counter_values.push(run.start as i64);
                last_idx = i;
            }
        }
        out
    }

    /// Decodes an `articulated` 1.4.0 `CompactSavedIdList`.
    pub fn load_compact(saved: &CompactSavedIdList) -> Result<Self, IdListError> {
        let n = saved.bunch_ids.len();
        if saved.signed_counts.len() != n {
            return Err(IdListError::InvalidSavedFormat(
                "bunchIds and signedCounts length mismatch".into(),
            ));
        }
        if saved.start_counter_deltas.len() != saved.start_counter_values.len() {
            return Err(IdListError::InvalidSavedFormat(
                "startCounterDeltas and startCounterValues length mismatch".into(),
            ));
        }
        let mut starts = vec![0u64; n];
        let mut idx = 0usize;
        for (&delta, &val) in saved.start_counter_deltas.iter().zip(saved.start_counter_values.iter()) {
            if delta < 0 || val < 0 {
                return Err(IdListError::InvalidSavedFormat(
                    "negative start counter delta or value".into(),
                ));
            }
            idx = idx
                .checked_add(delta as usize)
                .filter(|&i| i < n)
                .ok_or_else(|| IdListError::InvalidSavedFormat("startCounter delta out of range".into()))?;
            starts[idx] = val as u64;
        }
        let mut items = Vec::with_capacity(n);
        for i in 0..n {
            let signed = saved.signed_counts[i];
            if signed == 0 || signed == i64::MIN {
                return Err(IdListError::InvalidSavedFormat("invalid signedCount".into()));
            }
            items.push(SavedIdListItem {
                bunch_id: saved.bunch_ids[i].clone(),
                start_counter: starts[i],
                count: signed.unsigned_abs(),
                is_deleted: signed < 0,
            });
        }
        Self::load(&items)
    }
}

impl PartialEq for IdList {
    fn eq(&self, other: &Self) -> bool {
        self.save() == other.save()
    }
}

impl Eq for IdList {}
