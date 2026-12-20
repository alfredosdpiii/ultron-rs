//! RAII temporary directory helper for integration tests without `tempfile`.
#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static COUNTER: AtomicU64 = AtomicU64::new(0);

/// A temporary directory removed automatically on drop.
pub struct TempDir {
    path: PathBuf,
}

impl TempDir {
    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn keep(self) -> PathBuf {
        let path = self.path.clone();
        std::mem::forget(self);
        path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// Drop-in replacement for `tempfile::Builder`.
pub struct Builder {
    prefix: String,
}

impl Builder {
    pub fn new() -> Self {
        Self {
            prefix: ".u".to_string(),
        }
    }

    pub fn prefix(&mut self, prefix: &str) -> &mut Self {
        self.prefix = prefix.to_string();
        self
    }

    pub fn rand_bytes(&mut self, _n: usize) -> &mut Self {
        self
    }

    pub fn tempdir(&self) -> std::io::Result<TempDir> {
        self.tempdir_in(std::env::temp_dir())
    }

    pub fn tempdir_in(&self, parent: impl AsRef<Path>) -> std::io::Result<TempDir> {
        create_dir_with_prefix(parent.as_ref(), &self.prefix)
    }
}

fn create_dir_with_prefix(parent: &Path, prefix: &str) -> std::io::Result<TempDir> {
    std::fs::create_dir_all(parent)?;
    let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let path = parent.join(format!("{prefix}{pid:x}-{seq:x}"));
    std::fs::create_dir_all(&path)?;
    Ok(TempDir { path })
}

pub fn tempdir() -> std::io::Result<TempDir> {
    create_dir_with_prefix(&std::env::temp_dir(), ".u")
}

pub fn tempdir_in(parent: impl AsRef<Path>) -> std::io::Result<TempDir> {
    create_dir_with_prefix(parent.as_ref(), ".u")
}
