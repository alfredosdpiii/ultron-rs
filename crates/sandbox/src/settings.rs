//! `sandbox.*` settings: `mode` (`off` | `auto` | `required`, default `off`),
//! `writable` (extra writable paths), `readable` (extra read-only paths),
//! `hidden` (paths replaced by empty ones), `network` (default true),
//! `env` (extra environment variable names passed in), and `image` (Docker image).

use std::path::{Path, PathBuf};
use ultron_json::JsonValue;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Mode {
    /// Commands run without isolation using the host environment.
    #[default]
    Off,
    /// Use the strongest working mechanism; fall back to unisolated (`none`).
    Auto,
    /// Use the strongest working mechanism; refuse commands if none works.
    Required,
}

impl Mode {
    pub fn parse(value: &JsonValue) -> Option<Mode> {
        match value.as_str()?.trim().to_lowercase().as_str() {
            "off" => Some(Mode::Off),
            "auto" => Some(Mode::Auto),
            "required" => Some(Mode::Required),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Mode::Off => "off",
            Mode::Auto => "auto",
            Mode::Required => "required",
        }
    }
}

/// Home-relative paths that stay writable by default: package caches that builds write.
pub const DEFAULT_HOME_WRITABLE: &[&str] = &[".cache", ".npm", ".cargo/registry", ".cargo/git"];

/// Home-relative paths hidden by default: credentials and agent state.
pub const DEFAULT_HIDDEN: &[&str] = &[
    ".ssh",
    ".gnupg",
    ".aws",
    ".azure",
    ".config/gcloud",
    ".config/gh",
    ".docker",
    ".kube",
    ".netrc",
    ".npmrc",
    ".pypirc",
    ".git-credentials",
    ".ultron",
    ".pi",
    ".claude",
    ".codex",
];

/// Environment variables passed into the sandbox (besides `sandbox.env`); `LC_*` too.
pub const DEFAULT_ENV: &[&str] = &[
    "PATH",
    "HOME",
    "USER",
    "LOGNAME",
    "SHELL",
    "LANG",
    "LANGUAGE",
    "TERM",
    "COLORTERM",
    "NO_COLOR",
    "FORCE_COLOR",
    "TZ",
    "EDITOR",
    "VISUAL",
    "PAGER",
    "CARGO_HOME",
    "RUSTUP_HOME",
    "GOPATH",
    "GOROOT",
    "JAVA_HOME",
    "VIRTUAL_ENV",
    "CONDA_PREFIX",
    "PYENV_ROOT",
    "NVM_DIR",
    "XDG_CONFIG_HOME",
    "XDG_CACHE_HOME",
    "XDG_DATA_HOME",
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Settings {
    pub mode: Mode,
    pub writable: Vec<String>,
    pub readable: Vec<String>,
    pub hidden: Vec<String>,
    pub network: bool,
    pub env: Vec<String>,
    pub image: Option<String>,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            mode: Mode::Off,
            writable: DEFAULT_HOME_WRITABLE
                .iter()
                .map(|entry| format!("~/{entry}"))
                .collect(),
            readable: Vec::new(),
            hidden: DEFAULT_HIDDEN
                .iter()
                .map(|entry| format!("~/{entry}"))
                .collect(),
            network: true,
            env: Vec::new(),
            image: None,
        }
    }
}

fn non_empty_strings(value: Option<&JsonValue>) -> Option<Vec<String>> {
    let items = value?.as_array()?;
    Some(
        items
            .iter()
            .filter_map(JsonValue::as_str)
            .filter(|text| !text.trim().is_empty())
            .map(str::to_owned)
            .collect(),
    )
}

impl Settings {
    /// Parses the merged settings object's `sandbox` key.
    /// `writable` and `hidden` replace the defaults when set.
    pub fn from_settings(settings: &JsonValue) -> Self {
        let mut out = Settings::default();
        let Some(sandbox) = settings.get("sandbox").and_then(JsonValue::as_object) else {
            return out;
        };

        if let Some(mode) = sandbox.get("mode").and_then(Mode::parse) {
            out.mode = mode;
        }
        if let Some(writable) = non_empty_strings(sandbox.get("writable")) {
            out.writable = writable;
        }
        if let Some(readable) = non_empty_strings(sandbox.get("readable")) {
            out.readable = readable;
        }
        if let Some(hidden) = non_empty_strings(sandbox.get("hidden")) {
            out.hidden = hidden;
        }
        if let Some(JsonValue::Bool(network)) = sandbox.get("network") {
            out.network = *network;
        }
        if let Some(env) = non_empty_strings(sandbox.get("env")) {
            out.env = env;
        }
        out.image = sandbox
            .get("image")
            .and_then(JsonValue::as_str)
            .filter(|text| !text.is_empty())
            .map(str::to_owned);

        out
    }
}

/// Expands `~` and `~/x` against `home`, relative paths against `cwd`,
/// and folds `.`/`..` lexically.
pub fn expand(path: &str, home: &Path, cwd: &Path) -> PathBuf {
    let joined = if path == "~" {
        home.to_path_buf()
    } else if let Some(rest) = path.strip_prefix("~/") {
        home.join(rest)
    } else {
        cwd.join(path)
    };
    jsrt::path::absolute(&joined)
}
