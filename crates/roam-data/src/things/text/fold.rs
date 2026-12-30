//! Lineage-changing folds matching `text-fold.ts` (`FOLD_IDS_BEYOND`, `MEASURE_EVERY`, `FoldWatch`).

use super::id_list::{CompactSavedIdList, ElementId, IdList};
use super::log::{LogState, LogStep, OwnerState, TextRow};
use super::mutations::TextState;

/// Saved id-list byte allowance above `text.utf16_len() / 4` before a fold becomes due.
pub const FOLD_IDS_BEYOND: usize = 16 * 1024;

/// Minimum mutations between two `measure_ids` walks on a small text.
pub const MEASURE_EVERY: usize = 256;

/// Per-owner fold measurement throttle state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FoldWatch {
    pub since: usize,
    pub runs: usize,
}

/// Initializes a fold watch that measures on its first opportunity.
pub fn fold_watch() -> FoldWatch {
    FoldWatch {
        since: MEASURE_EVERY,
        runs: 0,
    }
}

/// Shape of an `IdList` as measured by [`measure_ids`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IdsMeasure {
    pub present: usize,
    pub deleted: usize,
    pub bytes: usize,
}

/// Measures present/deleted run counts and estimated compact JSON byte size.
pub fn measure_ids(state: &LogState) -> IdsMeasure {
    let (present, deleted) = state.text.ids.run_counts();
    let bytes = saved_bytes(&state.text.ids.save_compact());
    IdsMeasure {
        present,
        deleted,
        bytes,
    }
}

/// Estimates compact JSON byte size of `saved`, matching `savedBytes` in `text-fold.ts`.
pub fn saved_bytes(saved: &CompactSavedIdList) -> usize {
    let mut bytes = 0usize;
    for bunch in &saved.bunch_ids {
        bytes += bunch.len() + 3;
    }
    for slice in [
        &saved.signed_counts,
        &saved.start_counter_deltas,
        &saved.start_counter_values,
    ] {
        for &n in slice {
            let sign = if n < 0 { 2 } else { 1 };
            let digits = if n == 0 {
                1
            } else {
                (n.unsigned_abs().ilog10() as usize) + 1
            };
            bytes += sign + digits;
        }
    }
    bytes
}

/// Whether `state` is due a fold after `mutations` more mutations were applied.
pub fn fold_due(state: &LogState, mutations: usize, watch: &mut FoldWatch) -> bool {
    watch.since = watch.since.saturating_add(mutations);
    let threshold_x8 = (MEASURE_EVERY * 8).max(watch.runs);
    if watch.since.saturating_mul(8) < threshold_x8 {
        return false;
    }
    watch.since = 0;
    let measure = measure_ids(state);
    watch.runs = measure.present + measure.deleted;
    measure.deleted > measure.present
        || measure.bytes.saturating_mul(4) > state.text.text.utf16_len().saturating_add(FOLD_IDS_BEYOND * 4)
}

/// Builds a fresh single-run `TextState` (zero tombstones, bunch `"0.0"`) sharing the same rope.
pub fn folded_text_state(text: &TextState) -> TextState {
    let len = text.text.utf16_len();
    let ids = if len == 0 {
        IdList::new()
    } else {
        IdList::new()
            .insert_after(None, ElementId::new("0.0", 0), len)
            .unwrap_or_default()
    };
    TextState {
        ids,
        text: text.text.clone(),
    }
}

/// Returns `state` folded into `lineage`: identical text rope, one fresh id run, zero tombstones.
pub fn folded(state: &LogState, lineage: impl Into<String>) -> LogState {
    LogState {
        lineage: lineage.into(),
        counter: state.counter,
        clients: state.clients,
        text: folded_text_state(&state.text),
        members: state.members.clone(),
    }
}

/// Produces the owner's fold step (`FoldRow` at `counter + 1`) into `lineage`.
pub fn fold_step(state: &OwnerState, lineage: impl Into<String>) -> LogStep {
    let lineage = lineage.into();
    let counter = state.counter + 1;
    let next = OwnerState {
        lineage: lineage.clone(),
        counter,
        clients: state.clients,
        text: folded_text_state(&state.text),
        members: state.members.clone(),
    };
    LogStep {
        state: next,
        row: TextRow::Fold { counter, lineage },
    }
}
