//! Safe POSIX file storage with `O_NOFOLLOW` containment walks, atomic `renameat` + `flush_dir`, and bounded reads.

pub mod reader;
pub mod store;

pub use reader::{DEFAULT_MAX_READ_BYTES, LocalFileReader, SyncFileReader};
pub use store::{LocalSyncFileSystem, flush_dir_fd};

use std::fmt;
use std::path::{Path, PathBuf};

/// Coarse file entry classification matching Chord `SyncFileInfo.kind`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SyncFileKind {
    File,
    Directory,
    Symlink,
}

/// Directory entry metadata returned by [`SyncFileSystem::list_dir`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SyncFileInfo {
    pub name: String,
    pub kind: SyncFileKind,
}

/// Error category returned by [`SyncFileSystem`] and [`SyncFileReader`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileErrorKind {
    NotFound,
    PermissionDenied,
    SymlinkEscape,
    PathEscape,
    NotADirectory,
    NotAFile,
    InvalidRange,
    AlreadyExists,
    Io,
}

/// Error returned by safe file storage and bounded reader operations.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileError {
    pub kind: FileErrorKind,
    pub path: Option<PathBuf>,
    pub message: String,
}

impl FileError {
    pub fn new(kind: FileErrorKind, path: Option<PathBuf>, message: impl Into<String>) -> Self {
        Self {
            kind,
            path,
            message: message.into(),
        }
    }

    pub fn is_not_found(&self) -> bool {
        self.kind == FileErrorKind::NotFound
    }
}

impl fmt::Display for FileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.path {
            Some(path) => write!(f, "{:?} ({}): {}", self.kind, path.display(), self.message),
            None => write!(f, "{:?}: {}", self.kind, self.message),
        }
    }
}

impl std::error::Error for FileError {}

/// Directory-rooted file operations matching `@earendil-works/chord` `sync/files.ts`.
pub trait SyncFileSystem: Send + Sync {
    fn join_path(&self, parts: &[&str]) -> Result<PathBuf, FileError>;
    fn read_text_file(&self, rel: &Path) -> Result<String, FileError>;
    fn read_binary_file(&self, rel: &Path) -> Result<Vec<u8>, FileError>;
    fn open_binary_reader(&self, rel: &Path, no_follow: bool) -> Result<Box<dyn SyncFileReader>, FileError>;
    fn write_file(&self, rel: &Path, content: &[u8]) -> Result<(), FileError>;
    fn append_file(&self, rel: &Path, content: &[u8]) -> Result<(), FileError>;
    fn flush_file(&self, rel: &Path) -> Result<(), FileError>;
    fn flush_dir(&self, rel: &Path) -> Result<(), FileError>;
    fn rename_file(&self, src: &Path, dst: &Path) -> Result<(), FileError>;
    fn list_dir(&self, rel: &Path) -> Result<Vec<SyncFileInfo>, FileError>;
    fn create_dir(&self, rel: &Path, recursive: bool) -> Result<(), FileError>;
    fn remove(&self, rel: &Path, recursive: bool, force: bool) -> Result<(), FileError>;
}
