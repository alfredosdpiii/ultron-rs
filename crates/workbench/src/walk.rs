//! Recursive directory walker replacing `walkdir` with standard-library `std::fs::read_dir`.

use std::fs;
use std::path::{Path, PathBuf};

/// A single regular file or directory entry visited during traversal.
#[derive(Clone, Debug)]
pub struct WalkEntry {
    pub path: PathBuf,
    pub is_file: bool,
}

impl WalkEntry {
    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn is_file(&self) -> bool {
        self.is_file
    }

    pub fn metadata(&self) -> std::io::Result<fs::Metadata> {
        fs::symlink_metadata(&self.path)
    }
}

/// Recursively collects entries under `root` without following symlinks.
/// `should_enter` is called for each entry (both dirs and files); returning `false`
/// skips that entry and (if a directory) its entire subtree.
pub fn walk_dir<F>(root: &Path, mut should_enter: F) -> Vec<WalkEntry>
where
    F: FnMut(&Path, bool) -> bool,
{
    let mut results = Vec::new();
    let mut stack = vec![root.to_path_buf()];

    while let Some(current) = stack.pop() {
        let Ok(meta) = fs::symlink_metadata(&current) else {
            continue;
        };
        let is_symlink = meta.file_type().is_symlink();
        if is_symlink {
            continue;
        }
        let is_dir = meta.is_dir();
        let is_file = meta.is_file();

        if current != root && !should_enter(&current, is_dir) {
            continue;
        }

        results.push(WalkEntry {
            path: current.clone(),
            is_file,
        });

        if !is_dir {
            continue;
        }

        let Ok(read_dir) = fs::read_dir(&current) else {
            continue;
        };
        let mut children: Vec<PathBuf> = read_dir
            .flatten()
            .map(|entry| entry.path())
            .collect();
        children.sort();
        for child in children.into_iter().rev() {
            stack.push(child);
        }
    }

    results
}
