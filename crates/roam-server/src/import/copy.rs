//! Preflight safety checks and read-only SQLite-backup directory copying for staged migration.

use super::detect::open_readonly_sqlite;
use super::types::MigrateError;
use rusqlite::{Connection, backup::Backup};
use std::ffi::OsString;
use std::fs;
use std::os::unix::fs::{FileTypeExt, PermissionsExt};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Builds a sibling path by appending `suffix` to `path`'s file name.
pub fn sibling_with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut os = OsString::from(path.as_os_str());
    os.push(suffix);
    PathBuf::from(os)
}

/// Creates `dir` and sets mode `0o700`.
pub fn init_private_dir(dir: &Path) -> Result<(), MigrateError> {
    fs::create_dir_all(dir).map_err(|err| MigrateError::Io(format!("create dir failed: {err}")))?;
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700))
        .map_err(|err| MigrateError::Io(format!("chmod dir failed: {err}")))
}

/// Refuses migration if an active server holds either directory or a restore is pending.
pub fn preflight_safety_checks(source_dir: &Path, target_dir: &Path) -> Result<(), MigrateError> {
    let mut reasons = Vec::new();
    for dir in [source_dir, target_dir] {
        let server_active = ["server.sock", "supervisor.sock"]
            .iter()
            .map(|name| dir.join(name))
            .any(|sock| sock.exists() && UnixStream::connect(&sock).is_ok());
        if server_active {
            reasons.push(format!(
                "a server holds {}: stop it first with `ultron roam stop` or `ultron-roam stop`",
                dir.display()
            ));
        }
        let sibling_staged = sibling_with_suffix(dir, ".staged");
        if sibling_staged.exists() || dir.join("restore.staged").exists() || dir.join("staged").exists() {
            reasons.push(format!(
                "{} has a restore pending: finish or clear the staged restore before migrating",
                dir.display()
            ));
        }
    }
    reasons.dedup();
    if reasons.is_empty() {
        Ok(())
    } else {
        Err(MigrateError::Refusal(reasons))
    }
}

/// Recursively copies `from` into `to` using SQLite's online backup API for `.sqlite` files,
/// skipping `cache/`, SQLite WAL/SHM/journal sidecars, sockets, and backup upload heads.
pub fn copy_directory_for_migration(from: &Path, to: &Path, rel_parts: &[String]) -> Result<(), MigrateError> {
    init_private_dir(to)?;
    let mut entries: Vec<PathBuf> = fs::read_dir(from)
        .map_err(|err| MigrateError::Io(format!("read_dir {} failed: {err}", from.display())))?
        .map(|entry| entry.map(|e| e.path()))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|err| MigrateError::Io(err.to_string()))?;
    entries.sort();

    for source_path in entries {
        let Some(name) = source_path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let mut parts = rel_parts.to_vec();
        parts.push(name.to_owned());
        if should_skip_entry(&parts) {
            continue;
        }
        copy_single_entry(&source_path, &to.join(name), &parts)?;
    }
    Ok(())
}

/// Lists `server/store.sqlite` plus any sorted `workers/<session>/store.sqlite` stores in `staging_dir`.
pub fn collect_store_paths(staging_dir: &Path) -> Result<Vec<String>, MigrateError> {
    let mut paths = vec!["server/store.sqlite".to_owned()];
    let workers_dir = staging_dir.join("workers");
    if !workers_dir.exists() {
        return Ok(paths);
    }
    let mut entries: Vec<String> = fs::read_dir(&workers_dir)
        .map_err(|err| MigrateError::Io(err.to_string()))?
        .filter_map(Result::ok)
        .filter_map(|e| e.file_name().into_string().ok())
        .collect();
    entries.sort();
    for session in entries {
        if workers_dir.join(&session).join("store.sqlite").exists() {
            paths.push(format!("workers/{session}/store.sqlite"));
        }
    }
    Ok(paths)
}

fn copy_single_entry(source: &Path, target: &Path, parts: &[String]) -> Result<(), MigrateError> {
    let meta = fs::symlink_metadata(source).map_err(|err| MigrateError::Io(err.to_string()))?;
    let ftype = meta.file_type();
    if ftype.is_socket() {
        return Ok(());
    }
    if ftype.is_dir() {
        return copy_directory_for_migration(source, target, parts);
    }
    if ftype.is_symlink() {
        let link_target = fs::read_link(source).map_err(|err| MigrateError::Io(err.to_string()))?;
        std::os::unix::fs::symlink(link_target, target).map_err(|err| MigrateError::Io(err.to_string()))?;
        return Ok(());
    }
    if source.extension().and_then(|e| e.to_str()) == Some("sqlite") {
        backup_sqlite_readonly(source, target)?;
    } else {
        fs::copy(source, target).map_err(|err| MigrateError::Io(err.to_string()))?;
        fs::set_permissions(target, fs::Permissions::from_mode(0o600))
            .map_err(|err| MigrateError::Io(err.to_string()))?;
    }
    Ok(())
}

fn should_skip_entry(parts: &[String]) -> bool {
    let Some(last) = parts.last() else {
        return false;
    };
    if parts.len() == 1 && last == "cache" {
        return true;
    }
    if last.ends_with(".sqlite-wal") || last.ends_with(".sqlite-shm") || last.ends_with(".sqlite-journal") {
        return true;
    }
    let backup_idx = parts.iter().position(|p| p == "backup");
    if let Some(at) = backup_idx
        && (at == 0 || (parts.first().map(String::as_str) == Some("workers") && at == 2))
        && parts.len() == at + 2
        && !last.ends_with(".json")
    {
        return true;
    }
    false
}

fn backup_sqlite_readonly(source: &Path, target: &Path) -> Result<(), MigrateError> {
    let src_conn = open_readonly_sqlite(source)?;
    let mut dst_conn = Connection::open(target)
        .map_err(|err| MigrateError::Sqlite(format!("open staged db {} failed: {err}", target.display())))?;
    let backup = Backup::new(&src_conn, &mut dst_conn)
        .map_err(|err| MigrateError::Sqlite(format!("init sqlite backup failed: {err}")))?;
    backup
        .run_to_completion(100, Duration::ZERO, None)
        .map_err(|err| MigrateError::Sqlite(format!("sqlite backup failed: {err}")))
}
