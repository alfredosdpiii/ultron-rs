//! The `claude-code` provider metadata, static model table, and CLI presence detection.

use ai_types::env::EnvSource;
use ai_types::{Model, ModelCost, OrderedMap};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use ultron_json::JsonMap;

pub const PROVIDER: &str = config::providers::CLAUDE_CODE;
pub const API: &str = config::providers::CLAUDE_CODE_API;
pub const NAME: &str = "Claude Code (CLI)";
pub const AUTH_SOURCE: &str = "Claude Code CLI (its own login)";
pub const REQUEST_KEY: &str = "<claude-code-cli>";
pub const CLAUDE_CODE_BIN_ENV: &str = "ULTRON_CLAUDE_CODE_BIN";

const EFFORT_LEVELS: [(&str, &str); 6] = [
    ("minimal", "low"),
    ("low", "low"),
    ("medium", "medium"),
    ("high", "high"),
    ("xhigh", "xhigh"),
    ("max", "max"),
];

const CLAUDE_CODE_CONTEXT_WINDOW: u64 = 1_000_000;

fn alias_model(id: &str, name: &str, max_tokens: u64) -> Model {
    let effort: OrderedMap<String, Option<String>> = EFFORT_LEVELS
        .iter()
        .map(|(level, mapped)| ((*level).to_string(), Some((*mapped).to_string())))
        .collect();

    Model {
        id: id.to_string(),
        name: name.to_string(),
        api: API.to_string(),
        provider: PROVIDER.to_string(),
        base_url: "claude-code://cli".to_string(),
        reasoning: true,
        thinking_level_map: Some(effort),
        input: vec!["text".to_string(), "image".to_string()],
        input_limits: None,
        cost: ModelCost::default(),
        prompt_cache: None,
        context_window: CLAUDE_CODE_CONTEXT_WINDOW,
        max_tokens,
        sampling_params: None,
        headers: None,
        compat: None,
        request: None,
        extra: JsonMap::new(),
    }
}

/// Built-in Claude Code CLI models in catalog order.
pub static MODELS: LazyLock<OrderedMap<String, Model>> = LazyLock::new(|| {
    [
        ("claude-opus-5-5", "Claude Opus 5.5 (Claude Code CLI)", 128_000),
        ("claude-fable-5-1", "Claude Fable 5.1 (Claude Code CLI)", 64_000),
        ("claude-fable-5-2", "Claude Fable 5.2 (Claude Code CLI)", 128_000),
        ("claude-haiku-5-5", "Claude Haiku 5.5 (Claude Code CLI)", 128_000),
        ("opus", "Claude Opus (Claude Code CLI)", 128_000),
        ("sonnet", "Claude Sonnet (Claude Code CLI)", 128_000),
        ("haiku", "Claude Haiku (Claude Code CLI)", 128_000),
    ]
    .into_iter()
    .map(|(id, name, max_tokens)| (id.to_string(), alias_model(id, name, max_tokens)))
    .collect()
});

fn path_entries(value: &str) -> impl Iterator<Item = &str> {
    let separator = if value.contains(';') && !value.contains(":/") {
        ';'
    } else {
        ':'
    };
    value.split(separator).filter(|entry| !entry.is_empty())
}

fn env_value(lookup: &dyn Fn(&str) -> Option<String>, name: &str) -> Option<String> {
    lookup(name).filter(|value| !value.trim().is_empty())
}

fn file_exists(path: &str, exists: &dyn Fn(&Path) -> bool, home: Option<&Path>) -> bool {
    match (path.strip_prefix('~'), home) {
        (Some(rest), Some(home_dir)) => {
            exists(&PathBuf::from(format!("{}{rest}", home_dir.display())))
        }
        _ => exists(Path::new(path)),
    }
}

/// Locates the `claude` binary from `ULTRON_CLAUDE_CODE_BIN` or `PATH`.
pub fn find_cli(source: &EnvSource<'_>) -> Option<String> {
    let home = source.home.as_deref();
    if let Some(configured) = env_value(source.lookup, CLAUDE_CODE_BIN_ENV) {
        let trimmed = configured.trim().to_string();
        return file_exists(&trimmed, source.exists, home).then_some(trimmed);
    }

    let path = env_value(source.lookup, "PATH").unwrap_or_default();
    for dir in path_entries(&path) {
        let clean_dir = dir.trim_end_matches(['/', '\\']);
        for binary in ["claude", "claude.exe", "claude.cmd"] {
            let candidate = format!("{clean_dir}/{binary}");
            if file_exists(&candidate, source.exists, home) {
                return Some(candidate);
            }
        }
    }
    None
}

/// Returns whether the `claude-code` provider has a discoverable CLI binary.
pub fn configured(source: &EnvSource<'_>) -> bool {
    find_cli(source).is_some()
}
