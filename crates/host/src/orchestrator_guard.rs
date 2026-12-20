//! Top-level orchestrator write-gate (`FileWriteGuard`).
//!
//! When orchestrator mode is active on the root lane, repository file writes and file-writing shell commands are
//! refused so the orchestrator plans, delegates, monitors, and verifies instead of editing source code directly.
//! Writes inside the shared workstream folder (`<repo>/.ultron/workstream/`) remain allowed, and spawned worker
//! lanes (`lane != root_lane`) keep full write access.

use crate::file_hooks::{FileWriteGuard, Verdict, inside, resolve_lexical};
use crate::loki_guard::git_root;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

/// Shared workstream directory for a repository or working directory (`<git_root_or_cwd>/.ultron/workstream`).
pub fn workstream_dir_for(cwd: &Path) -> PathBuf {
    let base = git_root(cwd).unwrap_or_else(|| cwd.to_path_buf());
    resolve_lexical(&base, ".ultron/workstream")
}

/// Guard that blocks source writes on the top-level orchestrator lane while allowing writes inside the shared
/// workstream folder and on all non-root worker lanes.
pub struct OrchestratorGuard {
    workstream_dir: PathBuf,
    root_lane: String,
    enabled: Arc<dyn Fn() -> bool + Send + Sync>,
}

impl OrchestratorGuard {
    pub fn new(
        workstream_dir: PathBuf,
        root_lane: impl Into<String>,
        enabled: Arc<dyn Fn() -> bool + Send + Sync>,
    ) -> Self {
        Self {
            workstream_dir,
            root_lane: root_lane.into(),
            enabled,
        }
    }

    fn workstream_display(&self, cwd: &Path) -> String {
        inside(cwd, &self.workstream_dir).unwrap_or_else(|| self.workstream_dir.display().to_string())
    }
}

impl FileWriteGuard for OrchestratorGuard {
    fn name(&self) -> &str {
        "Orchestrator"
    }

    fn enabled(&self) -> bool {
        (self.enabled)()
    }

    fn list_when_disabled(&self) -> bool {
        false
    }

    fn timeout(&self) -> Option<Duration> {
        None
    }

    fn before_write(&self, path: &Path, _content: &str, cwd: &Path, lane: &str) -> Result<Verdict, String> {
        if lane != self.root_lane {
            return Ok(Verdict::Allow(None));
        }
        let normalized = resolve_lexical(cwd, &path.to_string_lossy());
        if inside(&self.workstream_dir, &normalized).is_some() {
            return Ok(Verdict::Allow(None));
        }
        let target = inside(cwd, &normalized).unwrap_or_else(|| normalized.display().to_string());
        let workspace = self.workstream_display(cwd);
        let reason = format!(
            concat!(
                "Orchestrator mode does not edit repository files ({target}). ",
                "Write plans/specs/notes under {workspace}/, or delegate via ",
                "rlm.spawn(..., worktree=True) or workflows.run."
            ),
            target = target,
            workspace = workspace,
        );
        Ok(Verdict::Block(reason))
    }

    fn before_shell_on_lane(&self, _command: &str, cwd: &Path, lane: &str) -> Result<Verdict, String> {
        if lane != self.root_lane {
            return Ok(Verdict::Allow(None));
        }
        let workspace = self.workstream_display(cwd);
        let reason = format!(
            concat!(
                "Orchestrator mode blocks file-writing shell commands on the root lane. ",
                "Use write()/edit() inside {workspace}/ for plans/specs, or delegate via ",
                "rlm.spawn(..., worktree=True) or workflows.run."
            ),
            workspace = workspace,
        );
        Ok(Verdict::Block(reason))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Guard;
    use crate::file_hooks::FileHooks;
    use std::sync::atomic::{AtomicBool, Ordering};

    fn make_hooks(cwd: &Path, enabled: Arc<AtomicBool>) -> FileHooks {
        let mut hooks = FileHooks::new(cwd);
        let workstream = resolve_lexical(cwd, ".ultron/workstream");
        hooks.add(Box::new(OrchestratorGuard::new(
            workstream,
            "main",
            Arc::new(move || enabled.load(Ordering::Relaxed)),
        )));
        hooks
    }

    #[test]
    fn blocks_repo_writes() {
        let cwd = PathBuf::from("/tmp/ultron-orch-test");
        let enabled = Arc::new(AtomicBool::new(true));
        let hooks = make_hooks(&cwd, enabled.clone());

        let repo_write = hooks.before_write("main", "src/lib.rs", "fn main() {}");
        assert_eq!(repo_write.get("blocked").and_then(ultron_json::JsonValue::as_bool), Some(true));
        assert!(
            repo_write
                .get("reason")
                .and_then(ultron_json::JsonValue::as_str)
                .is_some_and(|text| text.contains("Orchestrator mode"))
        );

        let plan_write = hooks.before_write("main", ".ultron/workstream/plan.md", "# Plan\n");
        assert_eq!(plan_write.get("blocked").and_then(ultron_json::JsonValue::as_bool), Some(false));

        let worker_write = hooks.before_write("worker-1", "src/lib.rs", "fn main() {}");
        assert_eq!(worker_write.get("blocked").and_then(ultron_json::JsonValue::as_bool), Some(false));

        enabled.store(false, Ordering::Relaxed);
        let after_toggle = hooks.before_write("main", "src/lib.rs", "fn main() {}");
        assert_eq!(after_toggle.get("blocked").and_then(ultron_json::JsonValue::as_bool), Some(false));
    }

    #[test]
    fn blocks_mutating_shell_on_root_lane() {
        let cwd = PathBuf::from("/tmp/ultron-orch-shell-test");
        let enabled = Arc::new(AtomicBool::new(true));
        let hooks = make_hooks(&cwd, enabled);

        assert!(hooks.before_shell("main", "git status").is_none());
        assert!(hooks.before_shell("main", "echo hi > src/lib.rs").is_some());
        assert!(hooks.before_shell("worker-1", "echo hi > src/lib.rs").is_none());
    }

    #[test]
    fn stats_omits_disabled_idle_guard() {
        let cwd = PathBuf::from("/tmp/ultron-orch-stats-test");
        let enabled = Arc::new(AtomicBool::new(false));
        let enabled_flag = enabled.clone();
        let guard = OrchestratorGuard::new(
            resolve_lexical(&cwd, ".ultron/workstream"),
            "main",
            Arc::new(move || enabled_flag.load(Ordering::Relaxed)),
        );
        assert!(!guard.list_when_disabled());
        let mut hooks = FileHooks::new(&cwd);
        hooks.add(Box::new(guard));

        assert!(hooks.stats().is_empty());

        enabled.store(true, Ordering::Relaxed);
        let stats = hooks.stats();
        assert_eq!(stats.len(), 1);
        assert_eq!(stats[0].name, "Orchestrator");
        assert_eq!((stats[0].checks, stats[0].blocked), (0, 0));

        let verdict = hooks.before_write("main", "src/lib.rs", "fn main() {}");
        assert_eq!(verdict.get("blocked").and_then(ultron_json::JsonValue::as_bool), Some(true));

        enabled.store(false, Ordering::Relaxed);
        let after = hooks.stats();
        assert_eq!(after.len(), 1);
        assert_eq!(after[0].name, "Orchestrator");
        assert_eq!((after[0].checks, after[0].blocked), (1, 1));
    }
}
