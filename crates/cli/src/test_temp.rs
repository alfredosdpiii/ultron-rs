//! RAII temporary directory helper for unit tests without `tempfile`.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static COUNTER: AtomicU64 = AtomicU64::new(0);

/// A temporary directory removed automatically on drop.
pub(crate) struct TempDir {
    path: PathBuf,
}

impl TempDir {
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

pub(crate) fn tempdir() -> std::io::Result<TempDir> {
    tempdir_in(jsrt::fs::temp_dir())
}

pub(crate) fn tempdir_in(parent: impl AsRef<Path>) -> std::io::Result<TempDir> {
    let parent = parent.as_ref();
    std::fs::create_dir_all(parent)?;
    let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let path = parent.join(format!(".u{pid:x}-{seq:x}"));
    std::fs::create_dir_all(&path)?;
    Ok(TempDir { path })
}
