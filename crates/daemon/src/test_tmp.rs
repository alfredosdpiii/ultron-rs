//! RAII temporary directory guard for unit tests.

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

pub(crate) fn tempdir_in(base: impl AsRef<Path>) -> std::io::Result<TempDir> {
    tempdir_with_prefix(base, "daemon-unit-")
}

pub(crate) fn tempdir_with_prefix(
    base: impl AsRef<Path>,
    prefix: &str,
) -> std::io::Result<TempDir> {
    let id = NEXT_ID.fetch_add(1, Ordering::SeqCst);
    let path = base
        .as_ref()
        .join(format!("{prefix}{}-{id}", std::process::id()));
    std::fs::create_dir_all(&path)?;
    Ok(TempDir(path))
}
