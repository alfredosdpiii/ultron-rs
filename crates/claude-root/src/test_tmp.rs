//! Shared RAII temp-directory guard for unit tests (replaces `tempfile`).

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

static NEXT_ID: AtomicUsize = AtomicUsize::new(0);

pub(crate) struct TempDir(PathBuf);

impl TempDir {
    pub(crate) fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub(crate) fn tempdir() -> std::io::Result<TempDir> {
    tempdir_in(std::env::temp_dir(), "claude-root-unit-")
}

#[allow(dead_code)]
pub(crate) fn tempdir_in(base: impl AsRef<Path>, prefix: &str) -> std::io::Result<TempDir> {
    let base = base.as_ref();
    std::fs::create_dir_all(base)?;
    let pid = std::process::id();
    for _ in 0..1024 {
        let id = NEXT_ID.fetch_add(1, Ordering::SeqCst);
        let path = base.join(format!("{prefix}{pid}-{id}"));
        match std::fs::create_dir(&path) {
            Ok(()) => return Ok(TempDir(path)),
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err),
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        "failed to create unique temporary directory",
    ))
}
