//! Prescriptive architecture spec (`.ultron/architecture.toml`) loaded and auto-bootstrapped per repo.

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::model::{ArchLayer, Error};

/// Default location of the committed/editable architecture spec inside a repository.
pub const SPEC_REL_PATH: &str = ".ultron/architecture.toml";

/// Top-level `.ultron/architecture.toml` document.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArchitectureSpec {
    #[serde(default)]
    pub version: u32,
    #[serde(default)]
    pub strict_boundaries: bool,
    #[serde(default)]
    pub cross_cutting: Vec<String>,
    #[serde(default)]
    pub components: Vec<ComponentRule>,
    #[serde(default)]
    pub invariants: Vec<InvariantRule>,
}

/// Prescriptive component definition and boundary rules.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComponentRule {
    pub id: String,
    pub name: String,
    pub layer: ArchLayer,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub paths: Vec<String>,
    #[serde(default)]
    pub uses: Vec<String>,
    #[serde(default)]
    pub forbids: Vec<String>,
}

/// Pinned or user-authored invariant entry in `.ultron/architecture.toml`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InvariantRule {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub components: Vec<String>,
    #[serde(default)]
    pub anchor_file: String,
    #[serde(default)]
    pub anchor_line: i64,
    #[serde(default)]
    pub check_command: Option<String>,
}

/// Resolves `.ultron/architecture.toml` under `repo_root`.
#[must_use]
pub fn spec_path(repo_root: &Path) -> PathBuf {
    repo_root.join(SPEC_REL_PATH)
}

/// Loads `.ultron/architecture.toml` if it exists; returns `Ok(None)` when absent.
pub fn load_spec(repo_root: &Path) -> Result<Option<ArchitectureSpec>, Error> {
    let path = spec_path(repo_root);
    if !path.exists() {
        return Ok(None);
    }
    let text = fs::read_to_string(&path)?;
    let spec: ArchitectureSpec = toml::from_str(&text)?;
    Ok(Some(spec))
}

/// Atomically writes `.ultron/architecture.toml` using `jsrt::fs::atomic_write`.
pub fn save_spec(repo_root: &Path, spec: &ArchitectureSpec) -> Result<PathBuf, Error> {
    let path = spec_path(repo_root);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let body = toml::to_string_pretty(spec)?;
    jsrt::fs::atomic_write(&path, body.as_bytes()).map_err(|err| Error(format!("write spec: {err}")))?;
    Ok(path)
}
