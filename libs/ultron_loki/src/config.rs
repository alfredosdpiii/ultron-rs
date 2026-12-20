//! Repository `.loki/loki.json` policy loading and linked-worktree config fallback.

use std::path::{Path, PathBuf};
use ultron_json::{JsonMap, JsonValue};

pub type Config = JsonMap;

#[derive(Debug, PartialEq, Eq)]
pub enum ConfigError {
    Invalid(String),
    Guard(String, String),
}

const DEFAULT_PROTECTED: [&str; 2] = [".loki/**", ".loki/*"];

fn main_worktree_root(root: &Path) -> Option<PathBuf> {
    let dot_git = root.join(".git");
    if !dot_git.is_file() {
        return None;
    }

    let raw = std::fs::read_to_string(&dot_git).ok()?;
    let gitdir_raw = raw.trim().strip_prefix("gitdir:")?.trim();
    let gitdir = if Path::new(gitdir_raw).is_absolute() {
        PathBuf::from(gitdir_raw)
    } else {
        root.join(gitdir_raw)
    };

    let commondir_path = gitdir.join("commondir");
    let common_dir = if let Ok(rel) = std::fs::read_to_string(&commondir_path) {
        let trimmed = rel.trim();
        if Path::new(trimmed).is_absolute() {
            PathBuf::from(trimmed)
        } else {
            gitdir.join(trimmed)
        }
    } else {
        gitdir.parent()?.parent()?.to_path_buf()
    };

    let resolved = std::fs::canonicalize(&common_dir).unwrap_or(common_dir);
    resolved.parent().map(Path::to_path_buf)
}

/// Resolves the main git worktree's `.loki/loki.json` when `root` is a linked git worktree.
pub fn worktree_fallback_config(root: &Path) -> Option<PathBuf> {
    let candidate = main_worktree_root(root)?.join(".loki").join("loki.json");
    candidate.is_file().then_some(candidate)
}

pub fn load_config(root: &Path) -> Result<Config, ConfigError> {
    let local = root.join(".loki").join("loki.json");
    let path = if local.is_file() {
        local
    } else if let Some(inherited) = worktree_fallback_config(root) {
        inherited
    } else {
        return Ok(JsonMap::new());
    };

    let text = std::fs::read_to_string(&path).map_err(|err| {
        ConfigError::Invalid(format!("{}: invalid loki config: {err}", path.display()))
    })?;

    let parsed = ultron_json::parse(&text).map_err(|err| {
        ConfigError::Invalid(format!("{}: invalid loki config: {err}", path.display()))
    })?;

    match parsed {
        JsonValue::Object(map) => Ok(map),
        _ => Err(ConfigError::Invalid(format!(
            "{}: invalid loki config: root must be a JSON object",
            path.display()
        ))),
    }
}

pub fn protected_patterns(config: &Config) -> Vec<String> {
    let mut patterns: Vec<String> = DEFAULT_PROTECTED.iter().map(|p| (*p).to_string()).collect();

    if let Some(JsonValue::Array(items)) = config.get("protected_paths") {
        for item in items {
            if let Some(pattern) = item.as_str()
                && !pattern.is_empty()
                && !patterns.iter().any(|existing| existing == pattern)
            {
                patterns.push(pattern.to_string());
            }
        }
    }

    patterns
}
