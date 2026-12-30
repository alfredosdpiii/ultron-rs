//! Private `0o700` directory verification/creation and POSIX user private-group detection.

use crate::config::trust_walk::{PosixConfigTrustWalker, TrustError, is_dir, stamp_of, user_trust_policy};
use roam_core::ports::security::{FileStamp, PRIVATE_DIR_MODE, TrustRole};
use rustix::fs::{CWD, Mode, OFlags, Stat, fchmod, fstat, lstat, openat, stat};
use std::fs::DirBuilder;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};

/// Verifies an existing private directory is owned by `expected_uid`, has exact private mode
/// (`(mode & 0o077) == 0`), is not a symlink itself, has trusted ancestors, and sits in a protected parent.
pub fn verify_private_dir_0700(
    path: &Path,
    expected_uid: u32,
    private_group: Option<u32>,
) -> Result<FileStamp, TrustError> {
    if !path.is_absolute() {
        return Err(TrustError::NotAbsolute(path.to_path_buf()));
    }
    let walked = PosixConfigTrustWalker::for_user(private_group).walk_required(
        path,
        &user_trust_policy(expected_uid),
        TrustRole::Listing,
    )?;
    let leaf_st = lstat(&walked.resolved_path).map_err(|err| TrustError::Io {
        path: walked.resolved_path.clone(),
        message: format!("lstat failed ({err})"),
    })?;
    verify_private_leaf_stat(&walked.resolved_path, &leaf_st, expected_uid)?;
    check_private_parent(&walked.resolved_path, expected_uid)?;
    Ok(stamp_of(&leaf_st))
}

fn verify_private_leaf_stat(path: &Path, st: &Stat, expected_uid: u32) -> Result<(), TrustError> {
    if !is_dir(st) {
        return Err(TrustError::NotADirectory(path.to_path_buf()));
    }
    if st.st_uid != expected_uid {
        return Err(TrustError::Untrusted {
            path: path.to_path_buf(),
            reason: format!("belongs to uid {}, expected uid {expected_uid}", st.st_uid),
        });
    }
    let perm = st.st_mode & 0o7777;
    if (perm & 0o077) != 0 {
        return Err(TrustError::Untrusted {
            path: path.to_path_buf(),
            reason: format!("not private 0700 (mode {perm:o})"),
        });
    }
    Ok(())
}

/// Creates a private `0o700` directory (for data/state/cache/runtime — NEVER call on user config)
/// after verifying that all existing ancestors are trusted and that `path` is neither `/` nor `home`.
pub fn ensure_private_dir(
    path: &Path,
    home: &Path,
    expected_uid: u32,
    private_group: Option<u32>,
) -> Result<PathBuf, TrustError> {
    if !path.is_absolute() {
        return Err(TrustError::NotAbsolute(path.to_path_buf()));
    }
    check_own_place(path, home)?;
    let walker = PosixConfigTrustWalker::for_user(private_group);
    let policy = user_trust_policy(expected_uid);
    let walked = walker.walk_existing_ancestors(path, &policy, TrustRole::Listing)?;
    check_own_place(&walked.resolved_path, home)?;
    if !walked.exists {
        DirBuilder::new()
            .recursive(true)
            .mode(PRIVATE_DIR_MODE)
            .create(path)
            .map_err(|err| TrustError::Io {
                path: path.to_path_buf(),
                message: format!("create private dir failed ({err})"),
            })?;
    }
    let post = walker.walk_required(path, &policy, TrustRole::Listing)?;
    check_own_place(&post.resolved_path, home)?;
    enforce_private_dir_fd(&post.resolved_path, expected_uid)?;
    check_private_parent(&post.resolved_path, expected_uid)?;
    Ok(post.resolved_path)
}

fn enforce_private_dir_fd(path: &Path, expected_uid: u32) -> Result<(), TrustError> {
    let fd = openat(
        CWD,
        path,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW,
        Mode::empty(),
    )
    .map_err(|err| TrustError::Io {
        path: path.to_path_buf(),
        message: format!("open private dir failed ({err})"),
    })?;
    let st = fstat(&fd).map_err(|err| TrustError::Io {
        path: path.to_path_buf(),
        message: format!("fstat private dir failed ({err})"),
    })?;
    if st.st_uid != expected_uid {
        return Err(TrustError::Untrusted {
            path: path.to_path_buf(),
            reason: format!("belongs to uid {}, expected uid {expected_uid}", st.st_uid),
        });
    }
    if (st.st_mode & 0o077) != 0 {
        fchmod(&fd, Mode::from_raw_mode(PRIVATE_DIR_MODE)).map_err(|err| TrustError::Io {
            path: path.to_path_buf(),
            message: format!("fchmod 0700 failed ({err})"),
        })?;
    }
    Ok(())
}

/// Refuses `/` or the user's `home` directory as an Ultron Roam owned directory.
pub fn check_own_place(path: &Path, home: &Path) -> Result<(), TrustError> {
    if path == Path::new("/") || path == home {
        return Err(TrustError::ForbiddenOwnPlace(path.to_path_buf()));
    }
    if let (Ok(real_dir), Ok(real_home)) = (std::fs::canonicalize(path), std::fs::canonicalize(home))
        && (real_dir == Path::new("/") || real_dir == real_home)
    {
        return Err(TrustError::ForbiddenOwnPlace(real_dir));
    }
    Ok(())
}

/// Determines whether the user's primary `gid` is a private group by parsing `/etc/passwd` and `/etc/group`.
pub fn detect_user_private_group(uid: u32, gid: u32) -> Option<u32> {
    let passwd = std::fs::read_to_string("/etc/passwd").ok()?;
    let group = std::fs::read_to_string("/etc/group").ok()?;
    parse_private_group(uid, gid, &passwd, &group)
}

/// Pure parser for user private group detection (matching upstream `config/places.ts:privateGroup`).
pub fn parse_private_group(uid: u32, gid: u32, passwd: &str, group: &str) -> Option<u32> {
    let user = exclusive_primary_user(uid, gid, passwd)?;
    group_has_no_other_member(user, gid, group).then_some(gid)
}

fn parse_passwd_record(line: &str) -> Option<(&str, u32, u32)> {
    let mut fields = line.split(':');
    let name = fields.next()?;
    let _pw = fields.next()?;
    let uid = fields.next()?.parse().ok()?;
    let gid = fields.next()?.parse().ok()?;
    Some((name, uid, gid))
}

fn exclusive_primary_user(uid: u32, gid: u32, passwd: &str) -> Option<&str> {
    let mut username = None;
    let mut count = 0usize;
    for line in passwd.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let rec = parse_passwd_record(trimmed)?;
        if rec.1 == uid {
            username = Some(rec.0);
        }
        count += usize::from(rec.2 == gid);
    }
    (count == 1).then_some(username?)
}

fn group_has_no_other_member(user: &str, gid: u32, group: &str) -> bool {
    for line in group
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
    {
        let mut fields = line.split(':');
        let Some(_name) = fields.next() else { continue };
        let Some(_pw) = fields.next() else { continue };
        let Ok(entry_gid) = fields.next().unwrap_or("").parse::<u32>() else {
            continue;
        };
        if entry_gid == gid {
            let members = fields.next().unwrap_or("");
            return !members.split(',').filter(|m| !m.is_empty()).any(|m| m != user);
        }
    }
    false
}

fn check_private_parent(dir: &Path, expected_uid: u32) -> Result<(), TrustError> {
    let parent = dir
        .parent()
        .ok_or_else(|| TrustError::ForbiddenOwnPlace(dir.to_path_buf()))?;
    let st = stat(parent).map_err(|err| TrustError::Io {
        path: parent.to_path_buf(),
        message: format!("stat parent failed ({err})"),
    })?;
    let others_write_unsticky = (st.st_mode & 0o002) != 0 && (st.st_mode & 0o1000) == 0;
    if (st.st_uid == expected_uid || st.st_uid == 0) && !others_write_unsticky {
        return Ok(());
    }
    Err(TrustError::Untrusted {
        path: parent.to_path_buf(),
        reason: format!(
            "parent owned by uid {}, mode {:o}: other users may rename or replace {}",
            st.st_uid,
            st.st_mode & 0o7777,
            dir.display()
        ),
    })
}
