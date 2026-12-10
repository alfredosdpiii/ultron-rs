//! Reads and writes `<agent_dir>/search-config.json` for `/search` and `web.search` / `web.fetch`.

use serde_json::{Value, json};
use std::path::{Path, PathBuf};

const SEARCH_CONFIG_FILE: &str = "search-config.json";

/// Summary of native search/fetch providers for `/search providers`.
pub const NATIVE_PROVIDERS_SUMMARY: &str = concat!(
    "Native web search: claude-subscription (search+fetch), claude-code (search+fetch), ",
    "openai-codex, antigravity, anthropic, openai, xai, google, zai; ",
    "all others fall back to DuckDuckGo + HTTP fetch",
);

/// Persisted `/search` settings.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchSettings {
    pub enabled: bool,
    pub mode: String,
}

impl Default for SearchSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            mode: "auto".to_string(),
        }
    }
}

/// Resolves `<agent_dir>/search-config.json`.
pub fn config_path(home: Option<&str>) -> Option<PathBuf> {
    let home = home
        .map(PathBuf::from)
        .or_else(|| std::env::var("HOME").ok().map(PathBuf::from))?;
    let dir = config::paths::agent_dir(|k| std::env::var(k).ok(), &home);
    Some(dir.join(SEARCH_CONFIG_FILE))
}

/// Loads `search-config.json` from `path`, defaulting to enabled + auto.
pub fn load(path: &Path) -> SearchSettings {
    let Ok(text) = std::fs::read_to_string(path) else {
        return SearchSettings::default();
    };
    let Ok(val) = serde_json::from_str::<Value>(&text) else {
        return SearchSettings::default();
    };
    let enabled = val["enabled"].as_bool().unwrap_or(true);
    let mode = val["mode"]
        .as_str()
        .filter(|m| matches!(*m, "auto" | "native" | "ddg"))
        .unwrap_or("auto")
        .to_string();
    SearchSettings { enabled, mode }
}

/// Writes `settings` to `path`.
pub fn save(path: &Path, settings: &SearchSettings) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("Failed to create config dir: {e}"))?;
    }
    let payload = json!({
        "enabled": settings.enabled,
        "mode": settings.mode,
    });
    let text = serde_json::to_string_pretty(&payload).map_err(|e| e.to_string())? + "\n";
    std::fs::write(path, text).map_err(|e| format!("Failed to save search config: {e}"))
}

/// Human-readable one-line status for the active model's provider.
pub fn format_status(settings: &SearchSettings, provider: &str) -> String {
    let native = matches!(
        provider.to_ascii_lowercase().as_str(),
        "claude-subscription"
            | "claude-code"
            | "openai-codex"
            | "antigravity"
            | "anthropic"
            | "openai"
            | "xai"
            | "google"
            | "zai"
    );
    let state = if settings.enabled { "on" } else { "off" };
    let backend = if !settings.enabled {
        "disabled"
    } else if settings.mode == "ddg" {
        "ddg"
    } else if native {
        provider
    } else if settings.mode == "native" {
        "none (native-only)"
    } else {
        "ddg (fallback)"
    };
    format!(
        "Web search: {state} · mode={} · active provider={provider} → {backend}",
        settings.mode
    )
}

#[cfg(test)]
#[allow(clippy::disallowed_methods, reason = "tests may use the system temp directory")]
mod tests {
    use super::*;

    #[test]
    fn roundtrips_search_settings() {
        let dir = std::env::temp_dir().join(format!("ultron-search-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join(SEARCH_CONFIG_FILE);
        assert_eq!(load(&path), SearchSettings::default());

        let updated = SearchSettings {
            enabled: true,
            mode: "native".to_string(),
        };
        save(&path, &updated).unwrap();
        assert_eq!(load(&path), updated);
        assert!(format_status(&updated, "openai-codex").contains("→ openai-codex"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
