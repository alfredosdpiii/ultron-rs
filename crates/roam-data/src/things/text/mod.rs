//! Things collaborative text engine with `articulated` 1.4.0 parity (`d5c6ac06`).

pub mod anchor;
mod avl;
pub mod bench;
pub mod change_set;
pub mod client;
pub mod fold;
pub mod id_list;
pub mod log;
pub mod mutations;
pub mod rope;
pub mod session;
pub mod source;
pub mod thing_text;

pub use anchor::{
    AcrossFold, AnchorPlace, AnchorRange, FoldBridge, TextAnchor, TextQuote, across_fold, anchor_of, place_of,
};
pub use bench::{TextBenchConfig, TextBenchReport, run_text_bench};
pub use change_set::{ChangeSet, ChangeSpec, change_of, sequential_changes, trimmed_changes};
pub use client::{BATCH_TEXT_MAX, CursorIds, OutgoingBatch, Received, Resynced, TextClient};
pub use fold::{
    FOLD_IDS_BEYOND, FoldWatch, IdsMeasure, MEASURE_EVERY, fold_due, fold_step, fold_watch, folded, measure_ids,
    saved_bytes,
};
pub use id_list::{CompactSavedIdList, CursorBind, ElementId, IdList, IdListError, IndexBias, SavedIdListItem};
pub use log::{
    KEEP_MEMBERS, LogState, LogStep, Member, OrderedMembers, OwnerState, RowApplied, StoredMember, StoredSnapshot,
    TextLog, TextLogError, TextOpened, TextRow, TextSnapshot, apply_batch, apply_row, apply_row_checked,
    apply_row_owner, joined, left, snapshot_of, snapshot_of_owner, state_of_snapshot, state_of_stored, stored_of, take,
};
pub use mutations::{
    BUNCH_MAX, DELETE_SLACK, Mutation, MutationApplied, TextChange, TextState, apply_mutation, apply_raw_utf16_insert,
    base36, delete_of, state_of,
};
pub use rope::{
    RopeText, common_stretch_utf16, decode_well_formed_utf16, is_high_surrogate, is_low_surrogate,
    is_well_formed_utf16, slice_str_utf16, utf16_code_unit_at, utf16_len_of, utf16_to_utf8_offset,
};
pub use session::{
    AGENT_CURSOR_MS, CLOSE_DRAIN_MS, CURSOR_AGAIN_MS, CURSOR_GONE_MS, OwnerTextPort, ShownCursor, TextPort, TextSession,
};
pub use source::{
    CHECKPOINT_AT_LEAST, DocumentTextSource, KEPT_AFTER_CHECKPOINT, SqliteTextStore, TextStep, TextStoreError,
    appended, fresh_lineage, fresh_owner_state, init_text_store_schema, rebuild_kept, stored_as, weight_of,
};
pub use thing_text::{
    CursorOwner, TextCursor, TextEditArgs, TextEdited, TextEngineError, TextReplacement, TextSelection, TextWritten,
    ThingTextOptions, ThingTextOwner, last_written, mark_of,
};
