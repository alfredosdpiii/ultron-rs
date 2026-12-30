//! Dependency-tracked reactive views, monotone revision cursors, and bounded retention windows.

pub mod cursor;
pub mod tracker;

pub use cursor::{DeltaLookup, RetentionEntry, RetentionPolicy, RetentionWindow};
pub use tracker::{
    DependencyKey, ViewComputeFn, ViewDiffMode, ViewEngine, ViewUpdate, snapshot_store_document, snapshot_store_table,
};
