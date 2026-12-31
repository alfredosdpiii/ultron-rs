//! Opt-in Ultron branding migration kept strictly separate from upstream Ultron Roam migration.

use super::types::MigrateError;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::Path;

/// Report returned by opt-in Ultron branding migration.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrandingMigrationReport {
    pub dry_run: bool,
    pub migrated_files: Vec<String>,
    pub skipped_files: Vec<String>,
}

/// Optional Ultron branding helper: migrates legacy `legacy-roam.json` metadata to `ultron-roam.json`
/// only when explicitly opted in by the caller (never invoked by default upstream migration).
pub fn migrate_ultron_branding(data_dir: &Path, dry_run: bool) -> Result<BrandingMigrationReport, MigrateError> {
    let legacy = data_dir.join("legacy-roam.json");
    let target = data_dir.join("ultron-roam.json");
    let mut report = BrandingMigrationReport {
        dry_run,
        migrated_files: Vec::new(),
        skipped_files: Vec::new(),
    };

    if !legacy.exists() {
        return Ok(report);
    }
    if target.exists() {
        report.skipped_files.push("legacy-roam.json".to_owned());
        return Ok(report);
    }

    if !dry_run {
        let raw = fs::read_to_string(&legacy).map_err(|err| MigrateError::Io(err.to_string()))?;
        let updated = raw.replace("legacy-roam", "ultron-roam");
        fs::write(&target, updated).map_err(|err| MigrateError::Io(err.to_string()))?;
    }
    report
        .migrated_files
        .push("legacy-roam.json -> ultron-roam.json".to_owned());
    Ok(report)
}
