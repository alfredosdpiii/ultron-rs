//! Prescriptive architecture spec (`.ultron/architecture.toml`) loaded and auto-bootstrapped per repo.

use std::fs;
use std::path::{Path, PathBuf};

use ultron_json::impl_json_struct;

use crate::model::{ArchLayer, Error};
use crate::toml_parse::{from_toml_str, to_toml_string_pretty};

/// Default location of the committed/editable architecture spec inside a repository.
pub const SPEC_REL_PATH: &str = ".ultron/architecture.toml";

/// Top-level `.ultron/architecture.toml` document.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ArchitectureSpec {
    pub version: u32,
    pub strict_boundaries: bool,
    pub cross_cutting: Vec<String>,
    pub components: Vec<ComponentRule>,
    pub invariants: Vec<InvariantRule>,
}

impl_json_struct!(ArchitectureSpec {
    default version: "version" = 0,
    default strict_boundaries: "strict_boundaries" = false,
    default cross_cutting: "cross_cutting" = Vec::new(),
    default components: "components" = Vec::new(),
    default invariants: "invariants" = Vec::new(),
});

/// Prescriptive component definition and boundary rules.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ComponentRule {
    pub id: String,
    pub name: String,
    pub layer: ArchLayer,
    pub description: String,
    pub paths: Vec<String>,
    pub uses: Vec<String>,
    pub forbids: Vec<String>,
}

impl_json_struct!(ComponentRule {
    required id: "id",
    required name: "name",
    required layer: "layer",
    default description: "description" = String::new(),
    default paths: "paths" = Vec::new(),
    default uses: "uses" = Vec::new(),
    default forbids: "forbids" = Vec::new(),
});

/// Pinned or user-authored invariant entry in `.ultron/architecture.toml`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InvariantRule {
    pub id: String,
    pub title: String,
    pub description: String,
    pub components: Vec<String>,
    pub anchor_file: String,
    pub anchor_line: i64,
    pub check_command: Option<String>,
}

impl_json_struct!(InvariantRule {
    required id: "id",
    required title: "title",
    default description: "description" = String::new(),
    default components: "components" = Vec::new(),
    default anchor_file: "anchor_file" = String::new(),
    default anchor_line: "anchor_line" = 0,
    default check_command: "check_command" = None,
});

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
    let spec: ArchitectureSpec = from_toml_str(&text)
        .map_err(|err| Error(format!("architecture.toml parse: {err}")))?;
    Ok(Some(spec))
}

/// Atomically writes `.ultron/architecture.toml` using `jsrt::fs::atomic_write`.
pub fn save_spec(repo_root: &Path, spec: &ArchitectureSpec) -> Result<PathBuf, Error> {
    let path = spec_path(repo_root);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let body = to_toml_string_pretty(spec)
        .map_err(|err| Error(format!("architecture.toml encode: {err}")))?;
    jsrt::fs::atomic_write(&path, body.as_bytes())
        .map_err(|err| Error(format!("write spec: {err}")))?;
    Ok(path)
}
