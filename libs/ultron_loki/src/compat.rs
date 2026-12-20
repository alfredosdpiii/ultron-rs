//! Small standalone helpers backed by `ultron_hash` and `std`.

use std::cmp::Ordering;
use std::path::{Path, PathBuf};
use proc_shim::command::{Command, Stdio};

pub const WORKTREE_ENV: &str = "ULTRON_WORKTREE";
pub const WORKTREES_DIR: &str = "worktrees";

pub fn sha256(bytes: &[u8]) -> [u8; 32] {
    ultron_hash::sha256(bytes)
}

pub fn hex(bytes: &[u8]) -> String {
    ultron_hash::hex(bytes)
}

pub fn sha256_hex(bytes: impl AsRef<[u8]>) -> String {
    ultron_hash::sha256_hex(bytes.as_ref())
}

pub fn utf16_cmp(left: &str, right: &str) -> Ordering {
    left.encode_utf16().cmp(right.encode_utf16())
}

pub fn which_in(command: &str, path: &str) -> Option<PathBuf> {
    if command.contains('/') {
        let candidate = PathBuf::from(command);
        return candidate.is_file().then_some(candidate);
    }

    for dir in std::env::split_paths(path) {
        let candidate = dir.join(command);
        if candidate.is_file() {
            return Some(candidate);
        }
    }

    None
}

pub fn python_interpreter() -> String {
    for key in ["LOKI_PYTHON", "ULTRON_LOKI_PYTHON", "ULTRON_PYTHON"] {
        if let Ok(value) = std::env::var(key) {
            let trimmed = value.trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
    }

    for candidate in ["python3", "python"] {
        if let Some(found) = crate::proc::which(candidate) {
            return found;
        }
    }

    "python3".to_string()
}

pub(crate) fn git_output(root: &Path, args: &[&str]) -> Option<Vec<u8>> {
    let output = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    output.status.success().then_some(output.stdout)
}

pub(crate) fn git_text(root: &Path, args: &[&str]) -> Option<String> {
    let bytes = git_output(root, args)?;
    let text = String::from_utf8_lossy(&bytes).trim().to_string();
    (!text.is_empty()).then_some(text)
}
