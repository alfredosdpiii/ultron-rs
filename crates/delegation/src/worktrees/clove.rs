//! Optional `clove` copy-on-write worktree backend for fitting repositories.

use std::path::{Path, PathBuf};
use proc_shim::command::{Command, Stdio};
use ultron_json::JsonValue as Value;

const JS_MONOREPO_MARKERS: [&str; 7] = [
    "pnpm-lock.yaml",
    "package-lock.json",
    "yarn.lock",
    "bun.lock",
    "bun.lockb",
    "pnpm-workspace.yaml",
    "turbo.json",
];

/// Whether subagent worktree creation may use `clove` CoW clones.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CloveMode {
    #[default]
    Auto,
    Always,
    Off,
}

impl CloveMode {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "auto" => Some(Self::Auto),
            "always" | "on" | "true" | "1" => Some(Self::Always),
            "off" | "never" | "false" | "0" => Some(Self::Off),
            _ => None,
        }
    }
}

/// True when a repository is a good fit for `clove` CoW clones: JS/TS lockfile or monorepo marker,
/// or many active worktrees (`>= 5`) on a non-Rust-only repository.
pub fn repo_fits_clove(repo_root: &Path, worktree_count: usize) -> bool {
    if JS_MONOREPO_MARKERS
        .iter()
        .any(|marker| repo_root.join(marker).exists())
    {
        return true;
    }
    let is_rust_only = repo_root.join("Cargo.toml").exists();
    worktree_count >= 5 && !is_rust_only
}

/// Locate an executable `clove` binary on `PATH`.
pub(crate) fn clove_on_path() -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join("clove");
        if is_executable(&candidate) {
            return Some(candidate);
        }
    }
    None
}

#[cfg(unix)]
fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path)
        .is_ok_and(|meta| meta.is_file() && (meta.permissions().mode() & 0o111) != 0)
}

#[cfg(not(unix))]
fn is_executable(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|meta| meta.is_file())
}

/// Parse the clone directory path from `clove new --json` stdout.
pub fn parse_clove_new_path(stdout: &str) -> Option<PathBuf> {
    let value: Value = ultron_json::parse(stdout.trim()).ok()?;
    let raw = value
        .get("path")
        .and_then(Value::as_str)
        .or_else(|| value.get("dir").and_then(Value::as_str))
        .or_else(|| {
            value
                .get("clone")
                .and_then(|c| c.get("path"))
                .and_then(Value::as_str)
        })?;
    let trimmed = raw.trim();
    (!trimmed.is_empty()).then(|| PathBuf::from(trimmed))
}

fn canonical_or_self(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// Check whether `repo_root` is already managed by `clove` without triggering `clove init`.
pub fn is_clove_managed(clove_bin: &Path, repo_root: &Path) -> bool {
    let target = canonical_or_self(repo_root);
    let Ok(output) = Command::new(clove_bin)
        .args(["repos", "--json"])
        .stdin(Stdio::null())
        .output()
    else {
        return false;
    };
    if !output.status.success() {
        return false;
    }
    let Ok(Value::Array(repos)) = std::str::from_utf8(&output.stdout)
        .map_err(|_| ())
        .and_then(|s| ultron_json::parse(s).map_err(|_| ()))
    else {
        return false;
    };
    repos.iter().any(|repo| {
        repo.get("root")
            .and_then(Value::as_str)
            .is_some_and(|root| canonical_or_self(Path::new(root)) == target)
    })
}

/// Parameters for attempting a `clove new` worktree creation.
pub struct CloveNewRequest<'a> {
    pub repo_root: &'a Path,
    pub id: &'a str,
    pub branch: &'a str,
    pub base: &'a str,
    pub mode: CloveMode,
    pub worktree_count: usize,
}

/// Attempt to create a `clove` CoW clone for an already clove-managed repo.
/// Returns `None` whenever `clove` is disabled, unmanaged, or fails, so callers fall back to `git worktree add`.
pub fn try_create_clove_worktree_with(
    clove_bin: &Path,
    req: &CloveNewRequest<'_>,
) -> Option<PathBuf> {
    if req.mode == CloveMode::Off {
        return None;
    }
    if req.mode == CloveMode::Auto && !repo_fits_clove(req.repo_root, req.worktree_count) {
        return None;
    }
    if !is_clove_managed(clove_bin, req.repo_root) {
        return None;
    }
    let output = Command::new(clove_bin)
        .args([
            "new",
            "--no-fetch",
            "--json",
            "-n",
            req.id,
            "-b",
            req.base,
            "-C",
        ])
        .arg(req.repo_root)
        .arg(req.branch)
        .stdin(Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    parse_clove_new_path(&String::from_utf8_lossy(&output.stdout))
}

pub(crate) fn try_create_clove_worktree(req: &CloveNewRequest<'_>) -> Option<PathBuf> {
    if req.mode == CloveMode::Off {
        return None;
    }
    if req.mode == CloveMode::Auto && !repo_fits_clove(req.repo_root, req.worktree_count) {
        return None;
    }
    let clove_bin = clove_on_path()?;
    try_create_clove_worktree_with(&clove_bin, req)
}

/// Remove a `clove`-managed clone. Returns `true` when `clove remove` succeeded.
pub fn remove_clove_worktree_with(
    clove_bin: &Path,
    repo_root: &Path,
    clove_name: &str,
    delete_branch: bool,
) -> bool {
    let mut cmd = Command::new(clove_bin);
    cmd.args(["remove", "--force", "--purge"]);
    if !delete_branch {
        cmd.arg("--keep-branch");
    }
    cmd.arg("-C")
        .arg(repo_root)
        .arg(clove_name)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    cmd.status().is_ok_and(|status| status.success())
}

pub(crate) fn remove_clove_worktree(
    repo_root: &Path,
    clove_name: &str,
    delete_branch: bool,
) -> bool {
    let Some(clove_bin) = clove_on_path() else {
        return false;
    };
    remove_clove_worktree_with(&clove_bin, repo_root, clove_name, delete_branch)
}
