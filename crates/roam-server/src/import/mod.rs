//! PR-56 versioned importer, read-only source detection, pre-reset boot guard, and atomic staging.

pub mod branding;
pub mod convert;
mod convert_sql;
pub mod copy;
pub mod detect;
pub mod manifest;
pub mod staging;
pub mod types;

pub use branding::{BrandingMigrationReport, migrate_ultron_branding};
pub use convert::{convert_staged_store, validate_converted_store};
pub use detect::{inspect_source_readonly, open_readonly_sqlite, refuse_pre_reset_data};
pub use manifest::{
    ALLOWLISTED_PRE_RESET_TABLES, PRERESET_SCHEMA_VERSION, RESET_SCHEMA_VERSION, SUPPORTED_PRE_RESET_COMMIT,
    is_allowlisted_pre_reset_table, is_user_plugin_table, redact_gap_reason,
};
pub use roam_data::import_fixtures as fixtures;
pub use staging::execute_migration;
pub use types::{
    MigrateError, MigrateOptions, OwnerGap, OwnerGapKind, RoamMigrationReport, SourceVersionClass,
    StoreMigrationSummary,
};

use std::path::Path;

/// Entry point for migrating a Ultron Roam data directory into v1 format with atomic activation
/// and `<target>.pre-reset-<time>` retention.
pub fn migrate_data_dir(target_dir: &Path, options: &MigrateOptions) -> Result<RoamMigrationReport, MigrateError> {
    execute_migration(target_dir, options)
}
