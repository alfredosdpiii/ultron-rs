//! Chord SQLite table schema evolution, pre-flight planning, and atomic/chunked eager migrations.

pub mod plan;
pub mod runner;

pub use plan::{
    DataStep, MigrationStart, RowPatchFn, TableEdit, TableEvolution, TableMigration, TablePlan, WhereCondition,
    history_of, plan_table,
};
pub use runner::{MigrationHook, NoopMigrationHook, load_recorded_table, load_recorded_tables, prepare_tables};
