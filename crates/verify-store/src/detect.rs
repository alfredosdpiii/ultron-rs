//! Automatic language and archetype detection for any target repository.

use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Language {
    Python,
    TypeScript,
    Rust,
    Go,
    Elixir,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Archetype {
    Cli,
    Backend,
    Frontend,
    Library,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RepoProfile {
    pub repo_id: String,
    pub repo_root: String,
    pub languages: Vec<Language>,
    pub archetypes: Vec<Archetype>,
}

fn read_text(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_default()
}

fn has_any(root: &Path, names: &[&str]) -> bool {
    names.iter().any(|name| root.join(name).exists())
}

fn detect_languages(root: &Path) -> Vec<Language> {
    let mut langs = Vec::new();
    if has_any(root, &["pyproject.toml", "setup.py", "requirements.txt", "uv.lock"]) {
        langs.push(Language::Python);
    }
    if has_any(root, &["package.json", "tsconfig.json", "bun.lock", "pnpm-lock.yaml"]) {
        langs.push(Language::TypeScript);
    }
    if root.join("Cargo.toml").is_file() {
        langs.push(Language::Rust);
    }
    if root.join("go.mod").is_file() {
        langs.push(Language::Go);
    }
    if root.join("mix.exs").is_file() {
        langs.push(Language::Elixir);
    }
    langs
}

const FRONTEND_DEPS: &[&str] = &["\"react\"", "\"next\"", "\"vite\"", "\"vue\"", "\"svelte\""];
const PY_BACKEND_DEPS: &[&str] = &["fastapi", "django", "flask", "starlette"];
const JS_BACKEND_DEPS: &[&str] = &["\"express\"", "\"fastify\"", "\"hono\"", "\"@nestjs/"];
const RUST_BACKEND_DEPS: &[&str] = &["axum", "actix-web", "rocket", "warp"];

fn contains_any(haystack: &str, needles: &[&str]) -> bool {
    needles.iter().any(|needle| haystack.contains(needle))
}

fn is_backend_repo(root: &Path, pyproject: &str, pkg_json: &str, cargo: &str, mix: &str) -> bool {
    contains_any(&pyproject.to_ascii_lowercase(), PY_BACKEND_DEPS)
        || contains_any(pkg_json, JS_BACKEND_DEPS)
        || contains_any(cargo, RUST_BACKEND_DEPS)
        || mix.contains(":phoenix")
        || root.join("Dockerfile").is_file()
}

fn is_cli_repo(root: &Path, pyproject: &str, pkg_json: &str, cargo: &str) -> bool {
    cargo.contains("[[bin]]")
        || root.join("src/main.rs").is_file()
        || pyproject.contains("[project.scripts]")
        || pkg_json.contains("\"bin\"")
        || root.join("cmd").is_dir()
}

fn detect_archetypes(root: &Path, langs: &[Language]) -> Vec<Archetype> {
    let mut kinds = Vec::new();
    let pkg_json = read_text(&root.join("package.json"));
    let pyproject = read_text(&root.join("pyproject.toml"));
    let cargo = read_text(&root.join("Cargo.toml"));
    let mix = read_text(&root.join("mix.exs"));

    if contains_any(&pkg_json, FRONTEND_DEPS) || mix.contains(":phoenix_live_view") {
        kinds.push(Archetype::Frontend);
    }
    if is_backend_repo(root, &pyproject, &pkg_json, &cargo, &mix) {
        kinds.push(Archetype::Backend);
    }
    if is_cli_repo(root, &pyproject, &pkg_json, &cargo) {
        kinds.push(Archetype::Cli);
    }
    if kinds.is_empty() && !langs.is_empty() {
        kinds.push(Archetype::Library);
    }
    kinds
}

/// Detect languages and archetypes for `repo_root`.
pub fn detect_repo_profile(repo_root: &Path, repo_id: &str) -> RepoProfile {
    let canonical = std::fs::canonicalize(repo_root).unwrap_or_else(|_| repo_root.to_path_buf());
    let languages = detect_languages(&canonical);
    let archetypes = detect_archetypes(&canonical, &languages);
    RepoProfile {
        repo_id: repo_id.to_string(),
        repo_root: canonical.to_string_lossy().to_string(),
        languages,
        archetypes,
    }
}

/// Persist `profile` to `repo.json`.
pub fn write_profile(path: &Path, profile: &RepoProfile) -> Result<(), String> {
    let body = serde_json::to_string_pretty(profile).map_err(|err| format!("serialize repo profile: {err}"))?;
    std::fs::write(path, format!("{body}\n")).map_err(|err| format!("write {}: {err}", path.display()))
}
