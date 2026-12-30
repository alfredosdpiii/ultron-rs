//! Zero-`unsafe` POSIX symlink-ancestor config trust walker and private `0o700` directory enforcement.
//!
//! Uses safe `rustix::fs` syscalls (`lstat`, `readlink`, `openat(O_RDONLY | O_NOFOLLOW | O_NONBLOCK)`,
//! `fstat`, `fchmod`) to verify every traversed parent directory, symlink, and target leaf before reading.

use roam_core::ports::security::{ConfigTrustPolicy, ConfigTrustWalker, FileStamp, TrustRole, VerifiedFileRead};
use roam_core::wire::codec_error::{ChordError, ChordErrorCode, ChordErrorReason};
use rustix::fs::{CWD, Mode, OFlags, Stat, fstat, lstat, openat, readlink};
use std::collections::VecDeque;
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::fs::File;
use std::io::Read;
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};

const FILE_TYPE_MASK: u32 = 0o170000;
const S_IFDIR: u32 = 0o040000;
const S_IFREG: u32 = 0o100000;
const S_IFLNK: u32 = 0o120000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TrustError {
    NotAbsolute(PathBuf),
    Missing(PathBuf),
    Untrusted { path: PathBuf, reason: String },
    SymlinkLoop { path: PathBuf, max_hops: usize },
    DanglingSymlink(PathBuf),
    NotADirectory(PathBuf),
    NotAFile(PathBuf),
    UnstableRead(PathBuf),
    ForbiddenOwnPlace(PathBuf),
    Io { path: PathBuf, message: String },
}

impl fmt::Display for TrustError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotAbsolute(path) => write!(f, "path must be absolute: {}", path.display()),
            Self::Missing(path) => write!(f, "path does not exist: {}", path.display()),
            Self::Untrusted { path, reason } => write!(f, "untrusted path {}: {reason}", path.display()),
            Self::SymlinkLoop { path, max_hops } => {
                write!(f, "too many symlink hops (>{max_hops}) at {}", path.display())
            }
            Self::DanglingSymlink(path) => {
                write!(f, "dangling symlink at {}: the link leads nowhere", path.display())
            }
            Self::NotADirectory(path) => write!(f, "expected directory at {}", path.display()),
            Self::NotAFile(path) => write!(f, "expected regular file at {}", path.display()),
            Self::UnstableRead(path) => write!(f, "file changed during verified read: {}", path.display()),
            Self::ForbiddenOwnPlace(path) => {
                write!(
                    f,
                    "directory {} must be an Ultron Roam directory of its own",
                    path.display()
                )
            }
            Self::Io { path, message } => write!(f, "i/o error at {}: {message}", path.display()),
        }
    }
}

impl std::error::Error for TrustError {}

impl TrustError {
    pub fn into_chord_error(self) -> ChordError {
        let code = match &self {
            Self::Untrusted { .. } | Self::ForbiddenOwnPlace(_) => ChordErrorCode::Forbidden,
            Self::Missing(_) => ChordErrorCode::Gone,
            Self::NotAbsolute(_) | Self::NotADirectory(_) | Self::NotAFile(_) => ChordErrorCode::Invalid,
            Self::SymlinkLoop { .. } | Self::DanglingSymlink(_) | Self::UnstableRead(_) | Self::Io { .. } => {
                ChordErrorCode::Unavailable
            }
        };
        let reason = match code {
            ChordErrorCode::Invalid => Some(ChordErrorReason::Args),
            _ => None,
        };
        ChordError {
            code,
            reason,
            message: self.to_string(),
            details: None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ownership {
    pub uid: u32,
    pub gid: u32,
    pub mode: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AncestorWalk {
    pub exists: bool,
    pub resolved_path: PathBuf,
    pub leaf_stamp: Option<FileStamp>,
    pub deepest_existing_dir: PathBuf,
    pub symlink_hops: usize,
}

#[derive(Clone, Debug)]
struct WalkComponent {
    name: OsString,
    from_link: bool,
}

#[derive(Clone, Debug)]
pub struct PosixConfigTrustWalker {
    trusted_groups: Vec<u32>,
}

impl PosixConfigTrustWalker {
    pub fn new(trusted_groups: Vec<u32>) -> Self {
        Self { trusted_groups }
    }

    /// Standard user config trust walker: trusts `root` group (`0`) plus the user's private group if exclusive.
    pub fn for_user(private_group: Option<u32>) -> Self {
        let mut groups = vec![0];
        if let Some(gid) = private_group
            && gid != 0
        {
            groups.push(gid);
        }
        Self { trusted_groups: groups }
    }

    /// Strict device policy trust walker (`root` group `0`, plus macOS `admin` group `80`).
    pub fn for_device_policy() -> Self {
        let groups = if cfg!(target_os = "macos") {
            vec![0, 80]
        } else {
            vec![0]
        };
        Self { trusted_groups: groups }
    }

    pub fn trusted_groups(&self) -> &[u32] {
        &self.trusted_groups
    }

    /// Walks all existing ancestors (and the leaf if present) of `path` without creating or modifying anything.
    pub fn walk_existing_ancestors(
        &self,
        path: &Path,
        policy: &ConfigTrustPolicy,
        leaf_role: TrustRole,
    ) -> Result<AncestorWalk, TrustError> {
        walk_path(path, policy, &self.trusted_groups, leaf_role, true)
    }

    /// Walks `path` requiring that the leaf exists and matches `leaf_role`.
    pub fn walk_required(
        &self,
        path: &Path,
        policy: &ConfigTrustPolicy,
        leaf_role: TrustRole,
    ) -> Result<AncestorWalk, TrustError> {
        walk_path(path, policy, &self.trusted_groups, leaf_role, false)
    }

    /// Verifies every ancestor and symlink along `path`, opens the resolved leaf with `O_NOFOLLOW`,
    /// verifies the open descriptor's `fstat` stamp before and after reading, and returns its bytes.
    pub fn read_trusted_file_checked(
        &self,
        path: &Path,
        policy: &ConfigTrustPolicy,
    ) -> Result<VerifiedFileRead, TrustError> {
        let walked = self.walk_required(path, policy, TrustRole::File)?;
        let walk_stamp = walked
            .leaf_stamp
            .ok_or_else(|| TrustError::Missing(path.to_path_buf()))?;
        let fd = open_leaf_nofollow(&walked.resolved_path)?;
        let before = fstat_verified(&fd, &walked.resolved_path, &walk_stamp, policy, &self.trusted_groups)?;
        let mut file = File::from(fd);
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes).map_err(|err| TrustError::Io {
            path: walked.resolved_path.clone(),
            message: format!("read failed ({err})"),
        })?;
        let after = fstat(&file).map_err(|err| TrustError::Io {
            path: walked.resolved_path.clone(),
            message: format!("fstat after read failed ({err})"),
        })?;
        if !same_fd_stamp(&before, &after) {
            return Err(TrustError::UnstableRead(walked.resolved_path));
        }
        Ok(VerifiedFileRead {
            resolved_path: walked.resolved_path,
            stamp: stamp_of(&before),
            bytes,
        })
    }

    /// Verifies `dir` for trusted listing and returns its sorted child filenames, or `Ok(None)` when absent.
    pub fn list_trusted_dir(&self, dir: &Path, policy: &ConfigTrustPolicy) -> Result<Option<Vec<String>>, TrustError> {
        let walked = self.walk_existing_ancestors(dir, policy, TrustRole::Listing)?;
        if !walked.exists {
            return Ok(None);
        }
        let entries = std::fs::read_dir(&walked.resolved_path).map_err(|err| TrustError::Io {
            path: walked.resolved_path.clone(),
            message: format!("read_dir failed ({err})"),
        })?;
        let mut names = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|err| TrustError::Io {
                path: walked.resolved_path.clone(),
                message: format!("read_dir entry failed ({err})"),
            })?;
            if let Some(name) = entry.file_name().to_str() {
                names.push(name.to_owned());
            }
        }
        names.sort();
        Ok(Some(names))
    }
}

impl ConfigTrustWalker for PosixConfigTrustWalker {
    fn read_trusted_file(
        &self,
        path: &Path,
        role: TrustRole,
        policy: &ConfigTrustPolicy,
    ) -> Result<VerifiedFileRead, ChordError> {
        if role != TrustRole::File {
            return Err(ChordError {
                code: ChordErrorCode::Invalid,
                reason: Some(ChordErrorReason::Args),
                message: format!("read_trusted_file requires TrustRole::File, got {role:?}"),
                details: None,
            });
        }
        self.read_trusted_file_checked(path, policy)
            .map_err(TrustError::into_chord_error)
    }

    fn verify_directory_listing(&self, dir: &Path, policy: &ConfigTrustPolicy) -> Result<FileStamp, ChordError> {
        let walked = self
            .walk_required(dir, policy, TrustRole::Listing)
            .map_err(TrustError::into_chord_error)?;
        walked
            .leaf_stamp
            .ok_or_else(|| TrustError::Missing(dir.to_path_buf()).into_chord_error())
    }
}

fn open_leaf_nofollow(path: &Path) -> Result<rustix::fd::OwnedFd, TrustError> {
    openat(
        CWD,
        path,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK,
        Mode::empty(),
    )
    .map_err(|err| match err {
        rustix::io::Errno::LOOP | rustix::io::Errno::NOENT | rustix::io::Errno::NOTDIR => {
            TrustError::UnstableRead(path.to_path_buf())
        }
        other => TrustError::Io {
            path: path.to_path_buf(),
            message: format!("openat failed ({other})"),
        },
    })
}

fn fstat_verified(
    fd: &rustix::fd::OwnedFd,
    path: &Path,
    walk_stamp: &FileStamp,
    policy: &ConfigTrustPolicy,
    trusted_groups: &[u32],
) -> Result<Stat, TrustError> {
    let before = fstat(fd).map_err(|err| TrustError::Io {
        path: path.to_path_buf(),
        message: format!("fstat before read failed ({err})"),
    })?;
    if !is_regular_file(&before) || before.st_dev != walk_stamp.dev || before.st_ino != walk_stamp.ino {
        return Err(TrustError::UnstableRead(path.to_path_buf()));
    }
    if let Some(reason) = distrust(TrustRole::File, ownership_of(&before), policy, trusted_groups, None) {
        return Err(TrustError::Untrusted {
            path: path.to_path_buf(),
            reason,
        });
    }
    Ok(before)
}

/// Evaluates POSIX ownership and mode rules for a single walked element.
pub fn distrust(
    role: TrustRole,
    element: Ownership,
    policy: &ConfigTrustPolicy,
    trusted_groups: &[u32],
    next: Option<Ownership>,
) -> Option<String> {
    let shown = format!("owned by uid {}, mode {:o}", element.uid, element.mode & 0o7777);
    if !policy.trusted_owners.contains(&element.uid) {
        return Some(format!(
            "{shown}: not owned by trusted uids {:?}",
            policy.trusted_owners
        ));
    }
    if role == TrustRole::Link {
        return None;
    }
    let others_write = (element.mode & 0o002) != 0;
    let group_write = (element.mode & 0o020) != 0 && !trusted_groups.contains(&element.gid);
    if !others_write && !group_write {
        return None;
    }
    if sticky_exemption(role, element.mode, policy, next) {
        return None;
    }
    let who = if others_write {
        "others".to_owned()
    } else {
        format!("group {}", element.gid)
    };
    Some(format!("{shown}: {who} may write it"))
}

fn sticky_exemption(role: TrustRole, mode: u32, policy: &ConfigTrustPolicy, next: Option<Ownership>) -> bool {
    if (mode & 0o1000) == 0 {
        return false;
    }
    if role == TrustRole::Traversed && policy.allow_sticky_traversed {
        return next.is_some_and(|child| policy.trusted_owners.contains(&child.uid));
    }
    role == TrustRole::Listing && policy.allow_sticky_listing
}

/// Default trust policy for a user's own config/data ancestors: user `uid` plus `root` (`0`).
pub fn user_trust_policy(uid: u32) -> ConfigTrustPolicy {
    let mut owners = vec![uid];
    if uid != 0 {
        owners.push(0);
    }
    ConfigTrustPolicy::for_owners(owners)
}

/// Device policy trust policy: `root` (`0`) only.
pub fn device_policy_trust_policy() -> ConfigTrustPolicy {
    ConfigTrustPolicy::for_owners(vec![0])
}

/// Device policy trust policy with explicitly configured trusted owners (production default is `[0]`).
pub fn device_policy_trust_policy_with_owners(mut owners: Vec<u32>) -> ConfigTrustPolicy {
    if owners.is_empty() {
        owners.push(0);
    }
    ConfigTrustPolicy::for_owners(owners)
}

struct WalkCursor<'a> {
    policy: &'a ConfigTrustPolicy,
    trusted_groups: &'a [u32],
    leaf_role: TrustRole,
    allow_missing_tail: bool,
    current: PathBuf,
    current_stat: Stat,
    queue: VecDeque<WalkComponent>,
    hops: usize,
}

impl<'a> WalkCursor<'a> {
    fn new(
        path: &Path,
        policy: &'a ConfigTrustPolicy,
        trusted_groups: &'a [u32],
        leaf_role: TrustRole,
        allow_missing_tail: bool,
    ) -> Result<Self, TrustError> {
        let root = PathBuf::from("/");
        let root_stat = lstat_checked(&root, "lstat root")?;
        Ok(Self {
            policy,
            trusted_groups,
            leaf_role,
            allow_missing_tail,
            current: root,
            current_stat: root_stat,
            queue: components_of(path, false),
            hops: 0,
        })
    }

    fn step_parent(&mut self) -> Result<(), TrustError> {
        let parent = self
            .current
            .parent()
            .map_or_else(|| PathBuf::from("/"), Path::to_path_buf);
        let parent_stat = lstat_checked(&parent, "lstat parent")?;
        check_element(
            &self.current,
            TrustRole::Traversed,
            ownership_of(&self.current_stat),
            self.policy,
            self.trusted_groups,
            Some(ownership_of(&parent_stat)),
        )?;
        self.current = parent;
        self.current_stat = parent_stat;
        Ok(())
    }

    fn step_symlink(&mut self, next_path: &Path, next_own: Ownership) -> Result<(), TrustError> {
        check_element(
            next_path,
            TrustRole::Link,
            next_own,
            self.policy,
            self.trusted_groups,
            None,
        )?;
        self.hops += 1;
        if self.hops > self.policy.max_symlink_hops {
            return Err(TrustError::SymlinkLoop {
                path: next_path.to_path_buf(),
                max_hops: self.policy.max_symlink_hops,
            });
        }
        let raw_target = readlink(next_path, Vec::new()).map_err(|err| TrustError::Io {
            path: next_path.to_path_buf(),
            message: format!("readlink failed ({err})"),
        })?;
        let target_path = PathBuf::from(OsStr::from_bytes(raw_target.as_bytes()));
        for comp in components_of(&target_path, true).into_iter().rev() {
            self.queue.push_front(comp);
        }
        if target_path.is_absolute() {
            self.current = PathBuf::from("/");
            self.current_stat = lstat_checked(&self.current, "lstat root")?;
        }
        Ok(())
    }

    fn finish_missing(&mut self, item: WalkComponent, next_path: PathBuf) -> Result<AncestorWalk, TrustError> {
        if item.from_link {
            return Err(TrustError::DanglingSymlink(next_path));
        }
        if !self.allow_missing_tail {
            return Err(TrustError::Missing(next_path));
        }
        check_element(
            &self.current,
            TrustRole::Listing,
            ownership_of(&self.current_stat),
            self.policy,
            self.trusted_groups,
            None,
        )?;
        let mut remaining = self.current.clone();
        remaining.push(&item.name);
        for rest in self.queue.drain(..) {
            if rest.name == ".." {
                remaining.pop();
            } else if rest.name != "." {
                remaining.push(rest.name);
            }
        }
        Ok(AncestorWalk {
            exists: false,
            resolved_path: remaining,
            leaf_stamp: None,
            deepest_existing_dir: self.current.clone(),
            symlink_hops: self.hops,
        })
    }

    fn finish_leaf(&self, path: PathBuf, st: &Stat) -> Result<AncestorWalk, TrustError> {
        validate_leaf_kind(self.leaf_role, &path, st)?;
        check_element(
            &path,
            self.leaf_role,
            ownership_of(st),
            self.policy,
            self.trusted_groups,
            None,
        )?;
        let deepest_dir = if is_dir(st) { path.clone() } else { self.current.clone() };
        Ok(AncestorWalk {
            exists: true,
            resolved_path: path,
            leaf_stamp: Some(stamp_of(st)),
            deepest_existing_dir: deepest_dir,
            symlink_hops: self.hops,
        })
    }
}

fn walk_path(
    path: &Path,
    policy: &ConfigTrustPolicy,
    trusted_groups: &[u32],
    leaf_role: TrustRole,
    allow_missing_tail: bool,
) -> Result<AncestorWalk, TrustError> {
    if !path.is_absolute() {
        return Err(TrustError::NotAbsolute(path.to_path_buf()));
    }
    let mut cursor = WalkCursor::new(path, policy, trusted_groups, leaf_role, allow_missing_tail)?;
    while let Some(item) = cursor.queue.pop_front() {
        if item.name == "." {
            continue;
        }
        if item.name == ".." {
            cursor.step_parent()?;
            continue;
        }
        let next_path = cursor.current.join(&item.name);
        let st = match lstat(&next_path) {
            Ok(st) => st,
            Err(rustix::io::Errno::NOENT | rustix::io::Errno::NOTDIR) => {
                return cursor.finish_missing(item, next_path);
            }
            Err(err) => {
                return Err(TrustError::Io {
                    path: next_path,
                    message: format!("lstat failed ({err})"),
                });
            }
        };
        let next_own = ownership_of(&st);
        check_element(
            &cursor.current,
            TrustRole::Traversed,
            ownership_of(&cursor.current_stat),
            policy,
            trusted_groups,
            Some(next_own),
        )?;
        if is_symlink(&st) {
            cursor.step_symlink(&next_path, next_own)?;
        } else if !cursor.queue.is_empty() {
            if !is_dir(&st) {
                return Err(TrustError::NotADirectory(next_path));
            }
            cursor.current = next_path;
            cursor.current_stat = st;
        } else {
            return cursor.finish_leaf(next_path, &st);
        }
    }
    cursor.finish_leaf(cursor.current.clone(), &cursor.current_stat)
}

fn validate_leaf_kind(role: TrustRole, path: &Path, st: &Stat) -> Result<(), TrustError> {
    match role {
        TrustRole::File if !is_regular_file(st) => Err(TrustError::NotAFile(path.to_path_buf())),
        TrustRole::Listing | TrustRole::Traversed if !is_dir(st) => Err(TrustError::NotADirectory(path.to_path_buf())),
        _ => Ok(()),
    }
}

fn check_element(
    path: &Path,
    role: TrustRole,
    own: Ownership,
    policy: &ConfigTrustPolicy,
    trusted_groups: &[u32],
    next: Option<Ownership>,
) -> Result<(), TrustError> {
    if let Some(reason) = distrust(role, own, policy, trusted_groups, next) {
        return Err(TrustError::Untrusted {
            path: path.to_path_buf(),
            reason,
        });
    }
    Ok(())
}

fn lstat_checked(path: &Path, op: &str) -> Result<Stat, TrustError> {
    lstat(path).map_err(|err| TrustError::Io {
        path: path.to_path_buf(),
        message: format!("{op} failed ({err})"),
    })
}

fn components_of(path: &Path, from_link: bool) -> VecDeque<WalkComponent> {
    let mut out = VecDeque::new();
    for comp in path.components() {
        match comp {
            Component::Normal(name) => out.push_back(WalkComponent {
                name: name.to_os_string(),
                from_link,
            }),
            Component::ParentDir => out.push_back(WalkComponent {
                name: OsString::from(".."),
                from_link,
            }),
            Component::CurDir | Component::RootDir | Component::Prefix(_) => {}
        }
    }
    out
}

fn ownership_of(st: &Stat) -> Ownership {
    Ownership {
        uid: st.st_uid,
        gid: st.st_gid,
        mode: st.st_mode,
    }
}

pub(crate) fn stamp_of(st: &Stat) -> FileStamp {
    FileStamp {
        dev: st.st_dev,
        ino: st.st_ino,
        uid: st.st_uid,
        mode: st.st_mode,
        size: u64::try_from(st.st_size).unwrap_or(0),
    }
}

fn same_fd_stamp(a: &Stat, b: &Stat) -> bool {
    a.st_size == b.st_size
        && a.st_mtime == b.st_mtime
        && a.st_mtime_nsec == b.st_mtime_nsec
        && a.st_ctime == b.st_ctime
        && a.st_ctime_nsec == b.st_ctime_nsec
}

pub(crate) fn is_dir(st: &Stat) -> bool {
    (st.st_mode & FILE_TYPE_MASK) == S_IFDIR
}

fn is_regular_file(st: &Stat) -> bool {
    (st.st_mode & FILE_TYPE_MASK) == S_IFREG
}

fn is_symlink(st: &Stat) -> bool {
    (st.st_mode & FILE_TYPE_MASK) == S_IFLNK
}
