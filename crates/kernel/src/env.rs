//! Environment variables read by the kernel process and its Python runtime (`runtime.py`),
//! worktree environment keys, and interpreter resolution.

use std::path::Path;

pub const PYTHON_ENV: &str = "ULTRON_PYTHON";
pub const RLM_ENV_ALLOW_ENV: &str = "ULTRON_RLM_ENV_ALLOW";
pub const IN_KERNEL_ENV: &str = "ULTRON_IN_KERNEL";

pub const RLM_MAX_MEMORY_MB_ENV: &str = "ULTRON_RLM_MAX_MEMORY_MB";
pub const RLM_MAX_CPU_SECONDS_ENV: &str = "ULTRON_RLM_MAX_CPU_SECONDS";
pub const RLM_MAX_TREE_MEMORY_MB_ENV: &str = "ULTRON_RLM_MAX_TREE_MEMORY_MB";
pub const RLM_TREE_MEMORY_BACKEND_ENV: &str = "ULTRON_RLM_TREE_MEMORY_BACKEND";

pub const RLM_OUTPUT_BYTES_ENV: &str = "ULTRON_RLM_OUTPUT_BYTES";
pub const RLM_SPILL_DIR_ENV: &str = "ULTRON_RLM_SPILL_DIR";
pub const RLM_STREAM_OUTPUT_ENV: &str = "ULTRON_RLM_STREAM_OUTPUT";

pub const CODE_SKILLS_DIR_ENV: &str = "ULTRON_CODE_SKILLS_DIR";
pub const BASH_YIELD_AFTER_ENV: &str = "ULTRON_BASH_YIELD_AFTER";
pub const CELL_YIELD_AFTER_ENV: &str = "ULTRON_CELL_YIELD_AFTER";
pub const FILE_HOOKS_ENV: &str = "ULTRON_FILE_HOOKS";
pub const SESSION_ID_ENV: &str = "ULTRON_SESSION_ID";

pub const WORKTREE_ENV: &str = "ULTRON_WORKTREE";
pub const PARENT_REPO_ENV: &str = "ULTRON_PARENT_REPO";
pub const WORKTREE_BRANCH_ENV: &str = "ULTRON_WORKTREE_BRANCH";
pub const WORKTREES_DIR: &str = "ultron-worktrees";

/// Whether this process runs inside an Ultron kernel ([`IN_KERNEL_ENV`]).
pub fn inside_kernel(var: impl Fn(&str) -> Option<String>) -> bool {
    var(IN_KERNEL_ENV).as_deref() == Some("1")
}

/// Resolves the Python interpreter: `ULTRON_PYTHON`, else `/usr/bin/python3` on Linux when present,
/// else `python3`.
pub fn python(var: impl Fn(&str) -> Option<String>) -> String {
    var(PYTHON_ENV).unwrap_or_else(|| {
        if cfg!(target_os = "linux") && Path::new("/usr/bin/python3").exists() {
            "/usr/bin/python3".into()
        } else {
            "python3".into()
        }
    })
}
