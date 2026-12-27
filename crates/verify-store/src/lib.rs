//! External per-repo verification store (`~/.ultron/verify/<repo-id>/`).
//!
//! Keeps formal specs, generative/mutation test harnesses, AST codemods, symbol-keyed dead-code
//! baselines, and rule-eval suites outside target repositories so Ultron can enforce deterministic
//! pre-PR gates on any repo without dirtying its git tree.

pub mod codemods;
pub mod contracts;
pub mod deadcode;
pub mod detect;
pub mod formal;
pub mod gate;
pub mod hermetic;
pub mod mutmut;
pub mod offload;
pub mod pbt;
pub mod replay;
pub mod repo_id;
pub mod rule_evals;
pub mod tools;
pub mod ui_fuzz;

use std::path::Path;

/// What one verification step proved about the code under review.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StepResult {
    Passed,
    /// The step could not run here, so it says nothing about the code.
    NotChecked(String),
    Failed(String),
}

impl From<Result<(), String>> for StepResult {
    fn from(result: Result<(), String>) -> Self {
        match result {
            Ok(()) => Self::Passed,
            Err(err) if err.contains("not installed") => Self::NotChecked(err),
            Err(err) => Self::Failed(err),
        }
    }
}

/// Handle to one repository's external verification store.
#[derive(Debug, Clone)]
pub struct VerifyStore {
    pub repo_id: String,
    pub paths: repo_id::StorePaths,
    pub profile: detect::RepoProfile,
}

impl VerifyStore {
    /// Open or initialize the external verification store for `repo_root`.
    pub fn open(repo_root: &Path) -> Result<Self, String> {
        let base = repo_id::store_root();
        Self::open_in(&base, repo_root)
    }

    /// Open or initialize the store under an explicit `store_base` (useful for tests).
    pub fn open_in(store_base: &Path, repo_root: &Path) -> Result<Self, String> {
        let id = repo_id::repo_id_for(repo_root);
        let paths = repo_id::StorePaths::new(store_base.join(&id));
        paths.ensure_layout()?;
        let profile = detect::detect_repo_profile(repo_root, &id);
        detect::write_profile(&paths.repo_json, &profile)?;
        Ok(Self {
            repo_id: id,
            paths,
            profile,
        })
    }
}
