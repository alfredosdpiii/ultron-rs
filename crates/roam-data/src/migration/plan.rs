//! Table migration definitions, history traversal, and pre-flight `plan_table` validation.

use crate::rows::{RowRecord, RowValue};
use crate::schema::{
    ChordStoreError, ColumnDefault, ColumnSpec, IndexSpec, RecordedTable, StoreTableSchema, TableState,
};
use std::fmt;
use std::sync::Arc;

pub type RowPatchFn = Arc<dyn Fn(&RowRecord) -> Result<RowRecord, ChordStoreError> + Send + Sync>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TableEdit {
    RenameColumn {
        from: String,
        to: String,
    },
    AddColumn {
        spec: ColumnSpec,
        default: Option<ColumnDefault>,
    },
    DropColumn {
        name: String,
    },
    ChangeJson {
        name: String,
        new_version: u32,
    },
    CreateIndex(IndexSpec),
    DropIndex {
        name: String,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub enum WhereCondition {
    Eq { column: String, value: RowValue },
    IsNull(String),
    IsNotNull(String),
    And(Vec<WhereCondition>),
}

#[derive(Clone)]
pub enum DataStep {
    Rows {
        intermediate_schema: StoreTableSchema,
        patch: RowPatchFn,
    },
    Update {
        intermediate_schema: StoreTableSchema,
        filter: Option<WhereCondition>,
        set_values: RowRecord,
    },
}

impl DataStep {
    pub fn intermediate_schema(&self) -> &StoreTableSchema {
        match self {
            Self::Rows {
                intermediate_schema, ..
            }
            | Self::Update {
                intermediate_schema, ..
            } => intermediate_schema,
        }
    }
}

impl fmt::Debug for DataStep {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Rows {
                intermediate_schema, ..
            } => f
                .debug_struct("Rows")
                .field("intermediate_schema", &intermediate_schema.sql_name)
                .finish(),
            Self::Update {
                intermediate_schema,
                filter,
                set_values,
            } => f
                .debug_struct("Update")
                .field("intermediate_schema", &intermediate_schema.sql_name)
                .field("filter", filter)
                .field("set_values", set_values)
                .finish(),
        }
    }
}

#[derive(Clone, Debug)]
pub struct TableMigration {
    pub before: Vec<TableEdit>,
    pub step: Option<DataStep>,
    pub after: Vec<TableEdit>,
}

#[derive(Clone, Debug)]
pub struct TableEvolution {
    pub previous: StoreTableSchema,
    pub migration: TableMigration,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MigrationStart {
    Begin,
    Resume,
}

#[derive(Clone, Debug)]
pub enum TablePlan {
    Create,
    Ready,
    Migrate {
        versions: Vec<StoreTableSchema>,
        first: MigrationStart,
    },
}

/// Returns every version in `target`'s evolution chain, oldest (base) first.
pub fn history_of(target: &StoreTableSchema) -> Vec<StoreTableSchema> {
    let mut versions = Vec::new();
    let mut cursor = Some(target);
    while let Some(schema) = cursor {
        versions.push(schema.clone());
        cursor = schema.evolution.as_deref().map(|e| &e.previous);
    }
    versions.reverse();
    versions
}

/// Computes the exact pre-flight action for `target` against its `recorded` catalog state.
/// Performs zero database writes; refuses downgrades, truncated history, edited-in-place
/// fingerprints, and unresumable `migrating` states.
pub fn plan_table(target: &StoreTableSchema, recorded: Option<&RecordedTable>) -> Result<TablePlan, ChordStoreError> {
    let Some(rec) = recorded else {
        return Ok(TablePlan::Create);
    };
    if rec.version > target.version {
        return Err(ChordStoreError::DowngradeRefused {
            target: target.sql_name.clone(),
            stored_version: rec.version,
            code_version: target.version,
        });
    }

    let versions = history_of(target);
    let Some(at) = versions.iter().find(|s| s.version == rec.version) else {
        return Err(ChordStoreError::VersionOlderThanHistory {
            table: target.sql_name.clone(),
            stored_version: rec.version,
            base_version: versions.first().map_or(target.version, |s| s.version),
        });
    };
    if at.fingerprint != rec.fingerprint {
        return Err(ChordStoreError::FingerprintMismatch {
            target: target.sql_name.clone(),
            version: rec.version,
            stored: rec.fingerprint.clone(),
            expected: at.fingerprint.clone(),
        });
    }
    if rec.state == TableState::Ready && rec.version == target.version {
        return Ok(TablePlan::Ready);
    }

    if rec.state == TableState::Migrating {
        if at
            .evolution
            .as_deref()
            .and_then(|e| e.migration.step.as_ref())
            .is_none()
        {
            return Err(ChordStoreError::MigratingWithoutDataStep {
                table: target.sql_name.clone(),
                version: rec.version,
            });
        }
        return Ok(TablePlan::Migrate {
            versions: versions.into_iter().filter(|s| s.version >= rec.version).collect(),
            first: MigrationStart::Resume,
        });
    }

    Ok(TablePlan::Migrate {
        versions: versions.into_iter().filter(|s| s.version > rec.version).collect(),
        first: MigrationStart::Begin,
    })
}
