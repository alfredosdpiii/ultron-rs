//! Core data types and errors for versioned Ultron Roam data import and migration.

use serde::{Deserialize, Serialize};
use std::fmt;
use std::path::PathBuf;

/// Classification of a source data directory from read-only inspection.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SourceVersionClass {
    /// Already on the reset v1 schema (`chord_store_schema.version == 4`).
    AlreadyV1,
    /// Matches the supported pre-reset build (`4b44326bab`, schema v3) and allowlisted definitions.
    SupportedPreReset { build_pin: String },
    /// Pre-reset store whose table definitions are older than the supported pre-reset build.
    BehindPreReset { reasons: Vec<String> },
    /// Future store schema or unrecognized built-in plugin schema outside the explicit allowlist.
    UnknownSchema { reasons: Vec<String> },
    /// Missing `server/store.sqlite`, unreadable, or corrupted SQLite database.
    Invalid { reasons: Vec<String> },
}

/// Category of a redacted per-owner migration gap.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OwnerGapKind {
    LockedSecret,
    DroppedObsoletePlugin,
    IdCollisionResolved,
    LegacyMigrated,
}

/// Redacted per-owner gap recorded in `RoamMigrationReport`.
///
/// Raw secret values, bearer tokens, and private keys are never included.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OwnerGap {
    pub owner: String,
    pub kind: OwnerGapKind,
    pub count: usize,
    pub redacted_reason: String,
}

/// Conversion summary for a single SQLite store (`server/store.sqlite` or `workers/<id>/store.sqlite`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoreMigrationSummary {
    pub store: String,
    pub lines: Vec<String>,
    pub migrated_tables: usize,
    pub dropped_tables: usize,
    pub outbox_rows_cleared: usize,
    pub id_collisions_resolved: usize,
    pub user_plugin_items_preserved: usize,
}

/// Structured report returned by `migrate_data_dir` for both `--dry-run` and real activation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoamMigrationReport {
    pub source_class: SourceVersionClass,
    pub dry_run: bool,
    pub source_dir: String,
    pub target_dir: String,
    pub backup_dir: Option<String>,
    pub stores: Vec<StoreMigrationSummary>,
    pub owner_gaps: Vec<OwnerGap>,
    pub already_migrated: bool,
    pub resumed_interrupted_swap: bool,
    pub branding_migrated: bool,
}

impl RoamMigrationReport {
    pub fn base(
        source_class: SourceVersionClass,
        source_dir: &std::path::Path,
        target_dir: &std::path::Path,
        dry_run: bool,
    ) -> Self {
        Self {
            source_class,
            dry_run,
            source_dir: source_dir.display().to_string(),
            target_dir: target_dir.display().to_string(),
            backup_dir: None,
            stores: Vec::new(),
            owner_gaps: Vec::new(),
            already_migrated: false,
            resumed_interrupted_swap: false,
            branding_migrated: false,
        }
    }
}

/// Options controlling `migrate_data_dir`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MigrateOptions {
    pub dry_run: bool,
    pub from_dir: Option<PathBuf>,
    pub now_ms: u64,
    pub simulate_swap_failure: bool,
}

impl MigrateOptions {
    pub fn dry_run_now(now_ms: u64) -> Self {
        Self {
            dry_run: true,
            from_dir: None,
            now_ms,
            simulate_swap_failure: false,
        }
    }

    pub fn real_now(now_ms: u64) -> Self {
        Self {
            dry_run: false,
            from_dir: None,
            now_ms,
            simulate_swap_failure: false,
        }
    }
}

/// Errors returned by pre-reset detection, preflight checks, conversion, or atomic swap.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MigrateError {
    /// Refused at server boot because `data_dir` holds pre-reset data.
    PreResetData { data_dir: String, message: String },
    /// Preflight or schema-allowlist refusal (zero writes performed).
    Refusal(Vec<String>),
    /// Post-conversion validation failed on the staged copy (source and target untouched).
    ValidationFailed(Vec<String>),
    /// Atomic swap failed; indicates whether rollback restored the original target.
    SwapFailed { message: String, rolled_back: bool },
    /// Filesystem I/O failure.
    Io(String),
    /// SQLite failure.
    Sqlite(String),
}

impl fmt::Display for MigrateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::PreResetData { message, .. } => write!(f, "{message}"),
            Self::Refusal(reasons) => write!(f, "migration refused: {}", reasons.join("; ")),
            Self::ValidationFailed(problems) => {
                write!(f, "converted copy failed validation: {}", problems.join("; "))
            }
            Self::SwapFailed { message, rolled_back } => {
                write!(f, "atomic swap failed (rolled_back={rolled_back}): {message}")
            }
            Self::Io(msg) => write!(f, "import io error: {msg}"),
            Self::Sqlite(msg) => write!(f, "import sqlite error: {msg}"),
        }
    }
}

impl std::error::Error for MigrateError {}
