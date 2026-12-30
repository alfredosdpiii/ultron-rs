//! Local POSIX [`SyncFileSystem`] using `rustix::fs::openat(O_NOFOLLOW)`, `renameat`, and `flush_dir`.

use super::{
    DEFAULT_MAX_READ_BYTES, FileError, FileErrorKind, LocalFileReader, SyncFileInfo, SyncFileKind, SyncFileReader,
    SyncFileSystem,
};
use rustix::fd::OwnedFd;
use rustix::fs::{AtFlags, CWD, Dir, FileType, Mode, OFlags, fstat, mkdirat, openat, renameat, statat, unlinkat};
use rustix::io::Errno;
use std::ffi::OsString;
use std::fs::File;
use std::io::{Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

const FILE_MODE: Mode = Mode::from_bits_truncate(0o600);
const DIR_MODE: Mode = Mode::from_bits_truncate(0o700);

/// Flush a directory descriptor's metadata to disk so creates and renames inside it survive crashes.
pub fn flush_dir_fd(dir_fd: OwnedFd, path: &Path) -> Result<(), FileError> {
    let dir_file = File::from(dir_fd);
    dir_file.sync_all().map_err(|err| {
        FileError::new(
            FileErrorKind::Io,
            Some(path.to_path_buf()),
            format!("flush_dir sync_all failed: {err}"),
        )
    })
}

/// Root-confined POSIX filesystem enforcing component-wise `O_NOFOLLOW` containment and atomic renames.
pub struct LocalSyncFileSystem {
    root: PathBuf,
    max_read_bytes: usize,
}

impl LocalSyncFileSystem {
    /// Open an existing directory as the containment root (rejecting missing or non-directory roots).
    pub fn open(root: impl AsRef<Path>) -> Result<Self, FileError> {
        let root_path = root.as_ref();
        let canonical = std::fs::canonicalize(root_path).map_err(|err| map_io_err(err, root_path))?;
        let fd = openat(
            CWD,
            &canonical,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(|err| map_errno(err, &canonical))?;
        drop(fd);
        Ok(Self {
            root: canonical,
            max_read_bytes: DEFAULT_MAX_READ_BYTES,
        })
    }

    pub fn with_max_read_bytes(mut self, max_read_bytes: usize) -> Self {
        self.max_read_bytes = max_read_bytes.max(1);
        self
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Atomically write `content` to `rel` using a sibling temp file, `sync_data`, `renameat`, and `flush_dir`.
    pub fn atomic_write_file(&self, rel: &Path, content: &[u8]) -> Result<(), FileError> {
        let (parent_fd, leaf, parent_rel) = self.open_parent_and_leaf(rel)?;
        let tmp_name = format!(
            ".roam-tmp-{}-{}.tmp",
            std::process::id(),
            TEMP_SEQ.fetch_add(1, Ordering::Relaxed)
        );
        let tmp_fd = openat(
            &parent_fd,
            &tmp_name,
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            FILE_MODE,
        )
        .map_err(|err| map_errno(err, rel))?;

        let write_result = (|| -> Result<(), FileError> {
            let mut file = File::from(tmp_fd);
            file.write_all(content).map_err(|err| map_io_err(err, rel))?;
            file.sync_data().map_err(|err| map_io_err(err, rel))?;
            drop(file);
            renameat(&parent_fd, &tmp_name, &parent_fd, &leaf).map_err(|err| map_errno(err, rel))?;
            Ok(())
        })();

        if let Err(err) = write_result {
            let _ = unlinkat(&parent_fd, &tmp_name, AtFlags::empty());
            return Err(err);
        }

        flush_dir_fd(parent_fd, &parent_rel)
    }

    fn open_root_fd(&self) -> Result<OwnedFd, FileError> {
        openat(
            CWD,
            &self.root,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(|err| map_errno(err, &self.root))
    }

    fn parse_rel_components(rel: &Path) -> Result<Vec<OsString>, FileError> {
        let mut out = Vec::new();
        for comp in rel.components() {
            match comp {
                Component::CurDir => {}
                Component::Normal(seg) => {
                    if seg.as_bytes().contains(&0) {
                        return Err(FileError::new(
                            FileErrorKind::PathEscape,
                            Some(rel.to_path_buf()),
                            "path component contains NUL byte",
                        ));
                    }
                    out.push(seg.to_os_string());
                }
                Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                    return Err(FileError::new(
                        FileErrorKind::PathEscape,
                        Some(rel.to_path_buf()),
                        "path escapes root containment",
                    ));
                }
            }
        }
        Ok(out)
    }

    fn open_dir_components(&self, comps: &[OsString], orig: &Path) -> Result<OwnedFd, FileError> {
        let mut cur = self.open_root_fd()?;
        for comp in comps {
            match openat(
                &cur,
                comp.as_os_str(),
                OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::empty(),
            ) {
                Ok(next) => cur = next,
                Err(Errno::LOOP) => {
                    return Err(FileError::new(
                        FileErrorKind::SymlinkEscape,
                        Some(orig.to_path_buf()),
                        "symlink encountered during directory containment walk",
                    ));
                }
                Err(Errno::NOTDIR) => {
                    if is_symlink_at(&cur, comp.as_os_str()) {
                        return Err(FileError::new(
                            FileErrorKind::SymlinkEscape,
                            Some(orig.to_path_buf()),
                            "symlink encountered during directory containment walk",
                        ));
                    }
                    return Err(FileError::new(
                        FileErrorKind::NotADirectory,
                        Some(orig.to_path_buf()),
                        "path component is not a directory",
                    ));
                }
                Err(err) => return Err(map_errno(err, orig)),
            }
        }
        Ok(cur)
    }

    fn open_parent_and_leaf(&self, rel: &Path) -> Result<(OwnedFd, OsString, PathBuf), FileError> {
        let comps = Self::parse_rel_components(rel)?;
        let Some((leaf, parent_comps)) = comps.split_last() else {
            return Err(FileError::new(
                FileErrorKind::PathEscape,
                Some(rel.to_path_buf()),
                "relative file path must name a leaf entry",
            ));
        };
        let parent_fd = self.open_dir_components(parent_comps, rel)?;
        let mut parent_rel = PathBuf::new();
        for comp in parent_comps {
            parent_rel.push(comp);
        }
        Ok((parent_fd, leaf.clone(), parent_rel))
    }

    fn open_regular_file_at(
        &self,
        parent_fd: &OwnedFd,
        leaf: &OsString,
        flags: OFlags,
        mode: Mode,
        orig: &Path,
    ) -> Result<(File, u64), FileError> {
        let fd = match openat(
            parent_fd,
            leaf.as_os_str(),
            flags | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            mode,
        ) {
            Ok(fd) => fd,
            Err(Errno::LOOP) => {
                return Err(FileError::new(
                    FileErrorKind::SymlinkEscape,
                    Some(orig.to_path_buf()),
                    "refused to follow symlink leaf",
                ));
            }
            Err(err) => return Err(map_errno(err, orig)),
        };

        let st = fstat(&fd).map_err(|err| map_errno(err, orig))?;
        let ftype = FileType::from_raw_mode(st.st_mode);
        if ftype != FileType::RegularFile {
            return Err(FileError::new(
                FileErrorKind::NotAFile,
                Some(orig.to_path_buf()),
                "target is not a regular file",
            ));
        }
        let size = u64::try_from(st.st_size).unwrap_or(0);
        Ok((File::from(fd), size))
    }

    fn remove_dir_recursive(&self, dir_fd: &OwnedFd, orig: &Path) -> Result<(), FileError> {
        let dup_fd = openat(
            dir_fd,
            ".",
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(|err| map_errno(err, orig))?;
        let mut dir = Dir::new(dup_fd).map_err(|err| map_errno(err, orig))?;
        let mut children: Vec<OsString> = Vec::new();
        for entry_res in dir.by_ref() {
            let entry = entry_res.map_err(|err| map_errno(err, orig))?;
            let bytes = entry.file_name().to_bytes();
            if bytes == b"." || bytes == b".." {
                continue;
            }
            children.push(OsString::from(std::ffi::OsStr::from_bytes(bytes)));
        }
        drop(dir);

        for name in children {
            let st = statat(dir_fd, name.as_os_str(), AtFlags::SYMLINK_NOFOLLOW).map_err(|err| map_errno(err, orig))?;
            if FileType::from_raw_mode(st.st_mode) == FileType::Directory {
                let child_fd = openat(
                    dir_fd,
                    name.as_os_str(),
                    OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                    Mode::empty(),
                )
                .map_err(|err| map_errno(err, orig))?;
                self.remove_dir_recursive(&child_fd, orig)?;
                drop(child_fd);
                unlinkat(dir_fd, name.as_os_str(), AtFlags::REMOVEDIR).map_err(|err| map_errno(err, orig))?;
            } else {
                unlinkat(dir_fd, name.as_os_str(), AtFlags::empty()).map_err(|err| map_errno(err, orig))?;
            }
        }
        Ok(())
    }
}

impl SyncFileSystem for LocalSyncFileSystem {
    fn join_path(&self, parts: &[&str]) -> Result<PathBuf, FileError> {
        let mut out = PathBuf::new();
        for &part in parts {
            if part.is_empty()
                || part.contains(' ')
                || part.contains('/')
                || part.contains('\\')
                || part == "."
                || part == ".."
            {
                return Err(FileError::new(
                    FileErrorKind::PathEscape,
                    Some(PathBuf::from(part)),
                    "invalid path segment for join_path",
                ));
            }
            out.push(part);
        }
        Ok(out)
    }

    fn read_text_file(&self, rel: &Path) -> Result<String, FileError> {
        let bytes = self.read_binary_file(rel)?;
        String::from_utf8(bytes).map_err(|err| {
            FileError::new(
                FileErrorKind::Io,
                Some(rel.to_path_buf()),
                format!("invalid UTF-8: {err}"),
            )
        })
    }

    fn read_binary_file(&self, rel: &Path) -> Result<Vec<u8>, FileError> {
        let (parent_fd, leaf, _) = self.open_parent_and_leaf(rel)?;
        let (mut file, size) =
            self.open_regular_file_at(&parent_fd, &leaf, OFlags::RDONLY | OFlags::NONBLOCK, Mode::empty(), rel)?;
        let cap = usize::try_from(size).unwrap_or(0).min(self.max_read_bytes);
        let mut buf = Vec::with_capacity(cap);
        file.read_to_end(&mut buf).map_err(|err| map_io_err(err, rel))?;
        Ok(buf)
    }

    fn open_binary_reader(&self, rel: &Path, _no_follow: bool) -> Result<Box<dyn SyncFileReader>, FileError> {
        // Containment always enforces O_NOFOLLOW regardless of caller preference.
        let (parent_fd, leaf, _) = self.open_parent_and_leaf(rel)?;
        let (file, size) =
            self.open_regular_file_at(&parent_fd, &leaf, OFlags::RDONLY | OFlags::NONBLOCK, Mode::empty(), rel)?;
        Ok(Box::new(LocalFileReader::new(
            file,
            rel.to_path_buf(),
            size,
            self.max_read_bytes,
        )))
    }

    fn write_file(&self, rel: &Path, content: &[u8]) -> Result<(), FileError> {
        self.atomic_write_file(rel, content)
    }

    fn append_file(&self, rel: &Path, content: &[u8]) -> Result<(), FileError> {
        let (parent_fd, leaf, _) = self.open_parent_and_leaf(rel)?;
        let (mut file, _) = self.open_regular_file_at(
            &parent_fd,
            &leaf,
            OFlags::WRONLY | OFlags::CREATE | OFlags::APPEND,
            FILE_MODE,
            rel,
        )?;
        file.write_all(content).map_err(|err| map_io_err(err, rel))
    }

    fn flush_file(&self, rel: &Path) -> Result<(), FileError> {
        let (parent_fd, leaf, _) = self.open_parent_and_leaf(rel)?;
        let (file, _) =
            self.open_regular_file_at(&parent_fd, &leaf, OFlags::RDONLY | OFlags::NONBLOCK, Mode::empty(), rel)?;
        file.sync_data().map_err(|err| map_io_err(err, rel))
    }

    fn flush_dir(&self, rel: &Path) -> Result<(), FileError> {
        let comps = Self::parse_rel_components(rel)?;
        let dir_fd = self.open_dir_components(&comps, rel)?;
        flush_dir_fd(dir_fd, rel)
    }

    fn rename_file(&self, src: &Path, dst: &Path) -> Result<(), FileError> {
        let (src_parent, src_leaf, _) = self.open_parent_and_leaf(src)?;
        let (dst_parent, dst_leaf, dst_parent_rel) = self.open_parent_and_leaf(dst)?;

        if is_symlink_at(&src_parent, src_leaf.as_os_str()) {
            return Err(FileError::new(
                FileErrorKind::SymlinkEscape,
                Some(src.to_path_buf()),
                "refused to rename symlink source",
            ));
        }
        if is_symlink_at(&dst_parent, dst_leaf.as_os_str()) {
            return Err(FileError::new(
                FileErrorKind::SymlinkEscape,
                Some(dst.to_path_buf()),
                "refused to overwrite symlink destination",
            ));
        }

        renameat(&src_parent, src_leaf.as_os_str(), &dst_parent, dst_leaf.as_os_str())
            .map_err(|err| map_errno(err, dst))?;
        flush_dir_fd(dst_parent, &dst_parent_rel)
    }

    fn list_dir(&self, rel: &Path) -> Result<Vec<SyncFileInfo>, FileError> {
        let comps = Self::parse_rel_components(rel)?;
        let dir_fd = self.open_dir_components(&comps, rel)?;
        let stat_fd = openat(
            &dir_fd,
            ".",
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(|err| map_errno(err, rel))?;
        let mut dir = Dir::new(dir_fd).map_err(|err| map_errno(err, rel))?;
        let mut entries = Vec::new();
        for item in dir.by_ref() {
            let entry = item.map_err(|err| map_errno(err, rel))?;
            let bytes = entry.file_name().to_bytes();
            if bytes == b"." || bytes == b".." {
                continue;
            }
            let name = String::from_utf8_lossy(bytes).into_owned();
            let kind = match entry.file_type() {
                FileType::RegularFile => SyncFileKind::File,
                FileType::Directory => SyncFileKind::Directory,
                FileType::Symlink => SyncFileKind::Symlink,
                _ => match statat(&stat_fd, entry.file_name(), AtFlags::SYMLINK_NOFOLLOW) {
                    Ok(st) => match FileType::from_raw_mode(st.st_mode) {
                        FileType::Directory => SyncFileKind::Directory,
                        FileType::Symlink => SyncFileKind::Symlink,
                        _ => SyncFileKind::File,
                    },
                    Err(_) => SyncFileKind::File,
                },
            };
            entries.push(SyncFileInfo { name, kind });
        }
        entries.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(entries)
    }

    fn create_dir(&self, rel: &Path, recursive: bool) -> Result<(), FileError> {
        let comps = Self::parse_rel_components(rel)?;
        if comps.is_empty() {
            return Ok(());
        }
        if !recursive {
            let (parent_fd, leaf, parent_rel) = self.open_parent_and_leaf(rel)?;
            mkdirat(&parent_fd, leaf.as_os_str(), DIR_MODE).map_err(|err| map_errno(err, rel))?;
            return flush_dir_fd(parent_fd, &parent_rel);
        }

        let mut cur = self.open_root_fd()?;
        let mut walked = PathBuf::new();
        for comp in &comps {
            let mut created = false;
            match mkdirat(&cur, comp.as_os_str(), DIR_MODE) {
                Ok(()) => created = true,
                Err(Errno::EXIST) => {}
                Err(err) => return Err(map_errno(err, rel)),
            }
            if created {
                let flush_dup = openat(
                    &cur,
                    ".",
                    OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
                    Mode::empty(),
                )
                .map_err(|err| map_errno(err, &walked))?;
                flush_dir_fd(flush_dup, &walked)?;
            }
            cur = match openat(
                &cur,
                comp.as_os_str(),
                OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::empty(),
            ) {
                Ok(fd) => fd,
                Err(Errno::LOOP) => {
                    return Err(FileError::new(
                        FileErrorKind::SymlinkEscape,
                        Some(rel.to_path_buf()),
                        "symlink encountered during recursive create_dir",
                    ));
                }
                Err(Errno::NOTDIR) if is_symlink_at(&cur, comp.as_os_str()) => {
                    return Err(FileError::new(
                        FileErrorKind::SymlinkEscape,
                        Some(rel.to_path_buf()),
                        "symlink encountered during recursive create_dir",
                    ));
                }
                Err(err) => return Err(map_errno(err, rel)),
            };
            walked.push(comp);
        }
        Ok(())
    }

    fn remove(&self, rel: &Path, recursive: bool, force: bool) -> Result<(), FileError> {
        let (parent_fd, leaf, parent_rel) = match self.open_parent_and_leaf(rel) {
            Ok(tuple) => tuple,
            Err(err) if force && err.is_not_found() => return Ok(()),
            Err(err) => return Err(err),
        };

        let st = match statat(&parent_fd, leaf.as_os_str(), AtFlags::SYMLINK_NOFOLLOW) {
            Ok(st) => st,
            Err(Errno::NOENT) if force => return Ok(()),
            Err(err) => return Err(map_errno(err, rel)),
        };

        if FileType::from_raw_mode(st.st_mode) == FileType::Directory {
            if recursive {
                let child_fd = openat(
                    &parent_fd,
                    leaf.as_os_str(),
                    OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                    Mode::empty(),
                )
                .map_err(|err| map_errno(err, rel))?;
                self.remove_dir_recursive(&child_fd, rel)?;
                drop(child_fd);
            }
            unlinkat(&parent_fd, leaf.as_os_str(), AtFlags::REMOVEDIR).map_err(|err| map_errno(err, rel))?;
        } else {
            unlinkat(&parent_fd, leaf.as_os_str(), AtFlags::empty()).map_err(|err| map_errno(err, rel))?;
        }
        flush_dir_fd(parent_fd, &parent_rel)
    }
}

fn is_symlink_at(dir_fd: &OwnedFd, name: &std::ffi::OsStr) -> bool {
    statat(dir_fd, name, AtFlags::SYMLINK_NOFOLLOW)
        .is_ok_and(|st| FileType::from_raw_mode(st.st_mode) == FileType::Symlink)
}

fn map_errno(err: Errno, path: &Path) -> FileError {
    let kind = match err {
        Errno::NOENT => FileErrorKind::NotFound,
        Errno::ACCESS | Errno::PERM => FileErrorKind::PermissionDenied,
        Errno::LOOP => FileErrorKind::SymlinkEscape,
        Errno::NOTDIR => FileErrorKind::NotADirectory,
        Errno::ISDIR => FileErrorKind::NotAFile,
        Errno::EXIST => FileErrorKind::AlreadyExists,
        _ => FileErrorKind::Io,
    };
    FileError::new(kind, Some(path.to_path_buf()), format!("posix error: {err}"))
}

fn map_io_err(err: std::io::Error, path: &Path) -> FileError {
    let kind = match err.kind() {
        std::io::ErrorKind::NotFound => FileErrorKind::NotFound,
        std::io::ErrorKind::PermissionDenied => FileErrorKind::PermissionDenied,
        std::io::ErrorKind::AlreadyExists => FileErrorKind::AlreadyExists,
        _ => FileErrorKind::Io,
    };
    FileError::new(kind, Some(path.to_path_buf()), err.to_string())
}
