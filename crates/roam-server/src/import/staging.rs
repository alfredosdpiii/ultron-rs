//! Staging lifecycle, dry-run cleanup, interrupted-swap resume, and atomic activation.

use super::convert::convert_staged_store;
use super::copy::{
    collect_store_paths, copy_directory_for_migration, init_private_dir, preflight_safety_checks, sibling_with_suffix,
};
use super::detect::inspect_source_readonly;
use super::types::{MigrateError, MigrateOptions, RoamMigrationReport, SourceVersionClass};
use rusqlite::Connection;
use std::fs;
use std::path::{Path, PathBuf};

const COMPLETE_MARKER: &str = ".migrated";
const PRE_RESET_PREFIX: &str = ".pre-reset-";

pub(crate) enum StagingDir {
    Sibling(PathBuf),
    Temp(tempfile::TempDir),
}

impl StagingDir {
    fn path(&self) -> &Path {
        match self {
            Self::Sibling(p) => p.as_path(),
            Self::Temp(t) => t.path(),
        }
    }

    fn cleanup(self) {
        if let Self::Sibling(p) = self
            && p.exists()
        {
            let _ = fs::remove_dir_all(&p);
        }
    }
}

/// Runs versioned migration from `options.from_dir` (or `target_dir` in-place via sibling staging).
pub fn execute_migration(target_dir: &Path, options: &MigrateOptions) -> Result<RoamMigrationReport, MigrateError> {
    let source_dir = options.from_dir.as_deref().unwrap_or(target_dir);
    let sibling = sibling_with_suffix(target_dir, ".migrating");

    if !options.dry_run && sibling.join(COMPLETE_MARKER).exists() {
        return finish_interrupted_swap(source_dir, target_dir, &sibling);
    }

    preflight_safety_checks(source_dir, target_dir)?;

    let source_class = inspect_source_readonly(source_dir)?;
    let mut report = RoamMigrationReport::base(source_class.clone(), source_dir, target_dir, options.dry_run);
    match source_class {
        SourceVersionClass::AlreadyV1 => {
            report.already_migrated = true;
            return Ok(report);
        }
        SourceVersionClass::BehindPreReset { reasons }
        | SourceVersionClass::UnknownSchema { reasons }
        | SourceVersionClass::Invalid { reasons } => {
            return Err(MigrateError::Refusal(reasons));
        }
        SourceVersionClass::SupportedPreReset { .. } => {}
    }

    let staging = open_staging_dir(&sibling, options.dry_run)?;
    if let Err(err) = run_staged_conversion(source_dir, staging.path(), &mut report) {
        staging.cleanup();
        return Err(err);
    }

    if options.dry_run {
        staging.cleanup();
        return Ok(report);
    }

    match activate_staged_copy(staging.path(), target_dir, options) {
        Ok(backup) => {
            report.backup_dir = backup.map(|p| p.display().to_string());
            Ok(report)
        }
        Err(err) => {
            staging.cleanup();
            Err(err)
        }
    }
}

pub(crate) fn finish_interrupted_swap(
    source_dir: &Path,
    target_dir: &Path,
    sibling_staging: &Path,
) -> Result<RoamMigrationReport, MigrateError> {
    if target_dir.exists() {
        return Err(MigrateError::Refusal(vec![format!(
            "{} is a converted copy marked complete beside {}: remove the one you do not want",
            sibling_staging.display(),
            target_dir.display()
        )]));
    }
    rustix::fs::rename(sibling_staging, target_dir)
        .map_err(|err| MigrateError::Io(format!("resume swap rename failed: {err}")))?;
    remove_marker_if_present(target_dir)?;
    let mut report = RoamMigrationReport::base(SourceVersionClass::AlreadyV1, source_dir, target_dir, false);
    report.resumed_interrupted_swap = true;
    report.backup_dir = find_latest_pre_reset_backup(target_dir).map(|p| p.display().to_string());
    Ok(report)
}

pub(crate) fn open_staging_dir(sibling_staging: &Path, dry_run: bool) -> Result<StagingDir, MigrateError> {
    if dry_run {
        let can_use_sibling = !sibling_staging.exists() && init_private_dir(sibling_staging).is_ok();
        if can_use_sibling {
            return Ok(StagingDir::Sibling(sibling_staging.to_path_buf()));
        }
        let parent = sibling_staging.parent().unwrap_or_else(|| Path::new("."));
        let temp = tempfile::Builder::new()
            .prefix("roam-migrate-dryrun-")
            .tempdir_in(parent)
            .map_err(|err| MigrateError::Io(format!("create dry-run temp dir failed: {err}")))?;
        return Ok(StagingDir::Temp(temp));
    }
    if sibling_staging.exists() {
        fs::remove_dir_all(sibling_staging)
            .map_err(|err| MigrateError::Io(format!("remove stale staging dir failed: {err}")))?;
    }
    init_private_dir(sibling_staging)?;
    Ok(StagingDir::Sibling(sibling_staging.to_path_buf()))
}

pub(crate) fn run_staged_conversion(
    source_dir: &Path,
    staging_dir: &Path,
    report: &mut RoamMigrationReport,
) -> Result<(), MigrateError> {
    copy_directory_for_migration(source_dir, staging_dir, &[])?;
    for rel in collect_store_paths(staging_dir)? {
        let conn = Connection::open(staging_dir.join(&rel))
            .map_err(|err| MigrateError::Sqlite(format!("open staged store {rel} failed: {err}")))?;
        let (summary, gaps) = convert_staged_store(&conn, &rel)?;
        report.stores.push(summary);
        report.owner_gaps.extend(gaps);
    }
    Ok(())
}

pub(crate) fn activate_staged_copy(
    staging_path: &Path,
    target_dir: &Path,
    options: &MigrateOptions,
) -> Result<Option<PathBuf>, MigrateError> {
    fs::write(staging_path.join(COMPLETE_MARKER), b"")
        .map_err(|err| MigrateError::Io(format!("write .migrated marker failed: {err}")))?;

    if !target_dir.exists() {
        if options.simulate_swap_failure {
            return Err(MigrateError::SwapFailed {
                message: "simulated atomic swap failure".to_owned(),
                rolled_back: true,
            });
        }
        if let Some(parent) = target_dir.parent() {
            fs::create_dir_all(parent).map_err(|err| MigrateError::Io(err.to_string()))?;
        }
        rustix::fs::rename(staging_path, target_dir).map_err(|err| MigrateError::SwapFailed {
            message: format!("rename staging into fresh target failed: {err}"),
            rolled_back: true,
        })?;
        remove_marker_if_present(target_dir)?;
        return Ok(None);
    }

    let backup_dir = unique_pre_reset_backup_path(target_dir, options.now_ms);
    rustix::fs::rename(target_dir, &backup_dir).map_err(|err| MigrateError::SwapFailed {
        message: format!("move original target aside failed: {err}"),
        rolled_back: true,
    })?;

    let swap_res = if options.simulate_swap_failure {
        Err("simulated atomic swap failure".to_owned())
    } else {
        rustix::fs::rename(staging_path, target_dir).map_err(|err| err.to_string())
    };
    if let Err(msg) = swap_res {
        let rolled_back = rustix::fs::rename(&backup_dir, target_dir).is_ok();
        return Err(MigrateError::SwapFailed {
            message: msg,
            rolled_back,
        });
    }

    remove_marker_if_present(target_dir)?;
    Ok(Some(backup_dir))
}

fn remove_marker_if_present(dir: &Path) -> Result<(), MigrateError> {
    let marker = dir.join(COMPLETE_MARKER);
    if marker.exists() {
        fs::remove_file(&marker).map_err(|err| MigrateError::Io(err.to_string()))?;
    }
    Ok(())
}

fn unique_pre_reset_backup_path(target_dir: &Path, now_ms: u64) -> PathBuf {
    let stamp = format_utc_stamp(now_ms);
    let base = sibling_with_suffix(target_dir, &format!("{PRE_RESET_PREFIX}{stamp}"));
    if !base.exists() {
        return base;
    }
    for n in 1..=10_000usize {
        let candidate = sibling_with_suffix(target_dir, &format!("{PRE_RESET_PREFIX}{stamp}-{n}"));
        if !candidate.exists() {
            return candidate;
        }
    }
    sibling_with_suffix(target_dir, &format!("{PRE_RESET_PREFIX}{now_ms}"))
}

fn find_latest_pre_reset_backup(target_dir: &Path) -> Option<PathBuf> {
    let parent = target_dir.parent()?;
    let base_name = target_dir.file_name()?.to_str()?;
    let prefix = format!("{base_name}{PRE_RESET_PREFIX}");
    let mut matches: Vec<PathBuf> = fs::read_dir(parent)
        .ok()?
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|name| name.starts_with(&prefix))
        })
        .collect();
    matches.sort();
    matches.pop()
}

fn format_utc_stamp(now_ms: u64) -> String {
    let total_secs = now_ms / 1000;
    let secs_of_day = total_secs % 86_400;
    let (year, month, day) = civil_from_days((total_secs / 86_400) as i64);
    let hour = secs_of_day / 3600;
    let minute = (secs_of_day % 3600) / 60;
    let second = secs_of_day % 60;
    format!("{year:04}{month:02}{day:02}-{hour:02}{minute:02}{second:02}")
}

fn civil_from_days(days_since_epoch: i64) -> (i64, u32, u32) {
    let z = days_since_epoch + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (y + i64::from(m <= 2), m as u32, d as u32)
}
