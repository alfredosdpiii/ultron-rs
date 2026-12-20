//! Automatic language and archetype detection for any target repository.

use std::path::Path;
use ultron_json::{
    JsonDecode, JsonDecodeError, JsonEncode, JsonMap, JsonValue, expect_object, require_field,
    to_json_string_pretty,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Language {
    Python,
    TypeScript,
    Rust,
    Go,
    Elixir,
}

impl Language {
    fn as_str(self) -> &'static str {
        match self {
            Self::Python => "python",
            Self::TypeScript => "typescript",
            Self::Rust => "rust",
            Self::Go => "go",
            Self::Elixir => "elixir",
        }
    }
}

impl JsonEncode for Language {
    fn to_json(&self) -> JsonValue {
        JsonValue::String(self.as_str().to_string())
    }
}

impl JsonDecode for Language {
    fn from_json(value: &JsonValue) -> Result<Self, JsonDecodeError> {
        let raw = value
            .as_str()
            .ok_or_else(|| JsonDecodeError::new(format!("expected string, got {}", value.kind_name())))?;
        match raw {
            "python" => Ok(Self::Python),
            "typescript" => Ok(Self::TypeScript),
            "rust" => Ok(Self::Rust),
            "go" => Ok(Self::Go),
            "elixir" => Ok(Self::Elixir),
            other => Err(JsonDecodeError::new(format!("unknown language '{other}'"))),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Archetype {
    Cli,
    Backend,
    Frontend,
    Library,
}

impl Archetype {
    fn as_str(self) -> &'static str {
        match self {
            Self::Cli => "cli",
            Self::Backend => "backend",
            Self::Frontend => "frontend",
            Self::Library => "library",
        }
    }
}

impl JsonEncode for Archetype {
    fn to_json(&self) -> JsonValue {
        JsonValue::String(self.as_str().to_string())
    }
}

impl JsonDecode for Archetype {
    fn from_json(value: &JsonValue) -> Result<Self, JsonDecodeError> {
        let raw = value
            .as_str()
            .ok_or_else(|| JsonDecodeError::new(format!("expected string, got {}", value.kind_name())))?;
        match raw {
            "cli" => Ok(Self::Cli),
            "backend" => Ok(Self::Backend),
            "frontend" => Ok(Self::Frontend),
            "library" => Ok(Self::Library),
            other => Err(JsonDecodeError::new(format!("unknown archetype '{other}'"))),
        }
    }
}

#[derive(Debug, Clone)]
pub struct RepoProfile {
    pub repo_id: String,
    pub repo_root: String,
    pub languages: Vec<Language>,
    pub archetypes: Vec<Archetype>,
}

impl JsonEncode for RepoProfile {
    fn to_json(&self) -> JsonValue {
        let mut map = JsonMap::with_capacity(4);
        map.insert("repo_id".to_string(), self.repo_id.to_json());
        map.insert("repo_root".to_string(), self.repo_root.to_json());
        map.insert("languages".to_string(), self.languages.to_json());
        map.insert("archetypes".to_string(), self.archetypes.to_json());
        JsonValue::Object(map)
    }
}

impl JsonDecode for RepoProfile {
    fn from_json(value: &JsonValue) -> Result<Self, JsonDecodeError> {
        let obj = expect_object(value)?;
        Ok(Self {
            repo_id: require_field(obj, "repo_id")?,
            repo_root: require_field(obj, "repo_root")?,
            languages: require_field(obj, "languages")?,
            archetypes: require_field(obj, "archetypes")?,
        })
    }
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

    if contains_any(&pkg_json, FRONTEND_DEPS) {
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
    let body = to_json_string_pretty(profile);
    std::fs::write(path, format!("{body}\n")).map_err(|err| format!("write {}: {err}", path.display()))
}
