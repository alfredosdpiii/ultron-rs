use crate::ports::machine::MachinePlatform;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt;
use std::path::{Component, Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PathRuleError {
    EmptyPath,
    NullByte,
    InvalidWindowsPath { input: String },
    ProtectedPath { path: String },
    OutsideRoot { path: String },
}

impl fmt::Display for PathRuleError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyPath => f.write_str("path must not be empty"),
            Self::NullByte => f.write_str("path must not contain NUL bytes"),
            Self::InvalidWindowsPath { input } => write!(f, "invalid Windows path: {input}"),
            Self::ProtectedPath { path } => write!(f, "path is protected and hidden: {path}"),
            Self::OutsideRoot { path } => write!(f, "path escapes allowed root: {path}"),
        }
    }
}

impl std::error::Error for PathRuleError {}

/// Directories that must never be visible or writable through machine workspace primitives.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProtectedPaths {
    pub data_dir: PathBuf,
    pub state_dir: PathBuf,
    #[serde(default)]
    pub extra_hidden: Vec<PathBuf>,
}

impl ProtectedPaths {
    pub fn new(data_dir: PathBuf, state_dir: PathBuf) -> Self {
        Self {
            data_dir,
            state_dir,
            extra_hidden: Vec::new(),
        }
    }

    pub fn with_extra_hidden(mut self, hidden: Vec<PathBuf>) -> Self {
        self.extra_hidden = hidden;
        self
    }

    pub fn all_roots(&self) -> Vec<PathBuf> {
        let mut roots = Vec::with_capacity(2 + self.extra_hidden.len());
        roots.push(resolve_best_effort(&self.data_dir));
        roots.push(resolve_best_effort(&self.state_dir));
        for path in &self.extra_hidden {
            roots.push(resolve_best_effort(path));
        }
        roots
    }

    /// Returns `true` if `candidate` is inside (or symlink-resolves into) `data_dir`, `state_dir`,
    /// or any extra hidden directory.
    pub fn is_protected(&self, candidate: &Path) -> bool {
        let resolved_candidate = resolve_best_effort(candidate);
        let lexical_candidate = normalize_lexical_path(candidate);
        self.all_roots()
            .iter()
            .any(|root| path_starts_with(&resolved_candidate, root) || path_starts_with(&lexical_candidate, root))
    }

    pub fn ensure_allowed(&self, candidate: &Path) -> Result<PathBuf, PathRuleError> {
        if self.is_protected(candidate) {
            return Err(PathRuleError::ProtectedPath {
                path: candidate.to_string_lossy().into_owned(),
            });
        }
        Ok(resolve_best_effort(candidate))
    }
}

/// Resolves symlinks for the deepest existing ancestor of `path` and reattaches any non-existent
/// suffix lexically normalized, so symlink escapes into protected dirs are caught even for new files.
pub fn resolve_best_effort(path: &Path) -> PathBuf {
    if let Ok(canon) = std::fs::canonicalize(path) {
        return canon;
    }
    let normalized = normalize_lexical_path(path);
    let mut current = normalized.as_path();
    let mut suffix: Vec<std::ffi::OsString> = Vec::new();
    while !current.exists() {
        let Some(name) = current.file_name() else {
            return normalized;
        };
        suffix.push(name.to_os_string());
        let Some(parent) = current.parent() else {
            return normalized;
        };
        current = parent;
    }
    let mut base = std::fs::canonicalize(current).unwrap_or_else(|_| current.to_path_buf());
    for part in suffix.into_iter().rev() {
        base.push(part);
    }
    normalize_lexical_path(&base)
}

/// Lexically resolves `.` and `..` without touching the filesystem.
pub fn normalize_lexical_path(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::Prefix(prefix) => out.push(prefix.as_os_str()),
            Component::RootDir => out.push(comp.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() && !out.has_root() {
                    out.push("..");
                }
            }
            Component::Normal(part) => out.push(part),
        }
    }
    out
}

fn path_starts_with(candidate: &Path, root: &Path) -> bool {
    !root.as_os_str().is_empty() && (candidate == root || candidate.starts_with(root))
}

/// Collapses `.` and `..` path segments, clamping at root when `clamp_root` is true.
fn collapse_segments<'a>(iter: impl Iterator<Item = &'a str>, clamp_root: bool) -> Vec<&'a str> {
    let mut out: Vec<&'a str> = Vec::new();
    for seg in iter.filter(|s| !s.is_empty() && *s != ".") {
        if seg != ".." {
            out.push(seg);
            continue;
        }
        if out.last().is_some_and(|last| *last != "..") {
            out.pop();
        } else if !clamp_root {
            out.push("..");
        }
    }
    out
}

/// Platform-aware path normalization matching `pi-env` POSIX and Windows rules.
pub fn normalize_platform_path(platform: MachinePlatform, input: &str) -> Result<String, PathRuleError> {
    if input.is_empty() {
        return Err(PathRuleError::EmptyPath);
    }
    if input.contains('\0') {
        return Err(PathRuleError::NullByte);
    }
    match platform {
        MachinePlatform::Posix => Ok(normalize_posix_str(input)),
        MachinePlatform::Windows => normalize_windows_str(input),
    }
}

fn normalize_posix_str(input: &str) -> String {
    let absolute = input.starts_with('/');
    let segments = collapse_segments(input.split('/'), absolute);
    match (absolute, segments.is_empty()) {
        (true, true) => "/".to_owned(),
        (true, false) => format!("/{}", segments.join("/")),
        (false, true) => ".".to_owned(),
        (false, false) => segments.join("/"),
    }
}

fn normalize_unc_path(rest: &str, raw: &str) -> Result<String, PathRuleError> {
    let mut parts = rest.split('\\').filter(|s| !s.is_empty());
    let (Some(server), Some(share)) = (parts.next(), parts.next()) else {
        return Err(PathRuleError::InvalidWindowsPath { input: raw.to_owned() });
    };
    let tail = collapse_segments(parts, true);
    if tail.is_empty() {
        Ok(format!(r"\\{server}\{share}"))
    } else {
        Ok(format!(r"\\{server}\{share}\{}", tail.join("\\")))
    }
}

fn normalize_drive_path(drive: char, after_colon: &str, raw: &str) -> Result<String, PathRuleError> {
    if !after_colon.starts_with('\\') {
        return Err(PathRuleError::InvalidWindowsPath { input: raw.to_owned() });
    }
    let segments = collapse_segments(after_colon.split('\\'), true);
    if segments.is_empty() {
        Ok(format!("{drive}:\\"))
    } else {
        Ok(format!("{drive}:\\{}", segments.join("\\")))
    }
}

fn normalize_windows_str(input: &str) -> Result<String, PathRuleError> {
    let stripped = input
        .strip_prefix(r"\\?\UNC\")
        .map(|rest| format!(r"\\{rest}"))
        .or_else(|| input.strip_prefix(r"\\?\").map(str::to_owned))
        .unwrap_or_else(|| input.to_owned());
    let unified = stripped.replace('/', "\\");

    if let Some(rest) = unified.strip_prefix(r"\\") {
        return normalize_unc_path(rest, input);
    }

    let bytes = unified.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        let drive = (bytes[0] as char).to_ascii_uppercase();
        return normalize_drive_path(drive, &unified[2..], input);
    }

    let absolute = unified.starts_with('\\');
    let segments = collapse_segments(unified.split('\\'), absolute);
    match (absolute, segments.is_empty()) {
        (true, true) => Ok("\\".to_owned()),
        (true, false) => Ok(format!("\\{}", segments.join("\\"))),
        (false, true) => Ok(".".to_owned()),
        (false, false) => Ok(segments.join("\\")),
    }
}

/// Checks whether `candidate` falls under `root` under platform case-sensitivity rules.
pub fn platform_path_is_within(platform: MachinePlatform, candidate: &str, root: &str) -> Result<bool, PathRuleError> {
    let norm_cand = normalize_platform_path(platform, candidate)?;
    let norm_root = normalize_platform_path(platform, root)?;
    match platform {
        MachinePlatform::Posix => {
            if norm_cand == norm_root {
                return Ok(true);
            }
            if norm_root == "/" {
                return Ok(norm_cand.starts_with('/'));
            }
            Ok(norm_cand
                .strip_prefix(&norm_root)
                .is_some_and(|rest| rest.starts_with('/')))
        }
        MachinePlatform::Windows => {
            let cand_lower = norm_cand.to_ascii_lowercase();
            let root_lower = norm_root.to_ascii_lowercase();
            if cand_lower == root_lower {
                return Ok(true);
            }
            let prefix = if root_lower.ends_with('\\') {
                root_lower
            } else {
                format!("{root_lower}\\")
            };
            Ok(cand_lower.starts_with(&prefix))
        }
    }
}

/// Pi family folders computed per platform (matching upstream `piFoldersOn`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PiFolders {
    pub config: String,
    pub data: String,
    pub state: String,
    pub cache: String,
}

fn xdg_pi_dir(env: &BTreeMap<String, String>, home: &str, key: &str, fallback_rel: &str) -> String {
    env.get(key).filter(|v| v.starts_with('/')).map_or_else(
        || format!("{home}/{fallback_rel}/pi"),
        |v| format!("{}/pi", v.trim_end_matches('/')),
    )
}

pub fn pi_folders_on(
    platform: MachinePlatform,
    is_macos: bool,
    env: &BTreeMap<String, String>,
    home: &str,
) -> PiFolders {
    match platform {
        MachinePlatform::Windows => {
            let trimmed = home.trim_end_matches('\\');
            let local_app = env
                .get("LOCALAPPDATA")
                .filter(|v| is_abs_windows(v))
                .cloned()
                .unwrap_or_else(|| format!("{trimmed}\\AppData\\Local"));
            let data = format!("{}\\Pi", local_app.trim_end_matches('\\'));
            PiFolders {
                config: format!("{trimmed}\\.config\\pi"),
                state: format!("{data}\\logs"),
                cache: format!("{data}\\cache"),
                data,
            }
        }
        MachinePlatform::Posix if is_macos => {
            let h = home.trim_end_matches('/');
            PiFolders {
                config: format!("{h}/.config/pi"),
                data: format!("{h}/Library/Application Support/Pi"),
                state: format!("{h}/Library/Logs/Pi"),
                cache: format!("{h}/Library/Caches/Pi"),
            }
        }
        MachinePlatform::Posix => {
            let h = home.trim_end_matches('/');
            PiFolders {
                config: xdg_pi_dir(env, h, "XDG_CONFIG_HOME", ".config"),
                data: xdg_pi_dir(env, h, "XDG_DATA_HOME", ".local/share"),
                state: xdg_pi_dir(env, h, "XDG_STATE_HOME", ".local/state"),
                cache: xdg_pi_dir(env, h, "XDG_CACHE_HOME", ".cache"),
            }
        }
    }
}

fn is_abs_windows(path: &str) -> bool {
    let bytes = path.as_bytes();
    (bytes.len() >= 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' && (bytes[2] == b'\\' || bytes[2] == b'/'))
        || path.starts_with(r"\\")
}

/// POSIX single-quote escaping safe for `/bin/sh`, `bash`, and `zsh`.
pub fn shell_quote_posix(arg: &str) -> String {
    if arg.is_empty() {
        return "''".to_owned();
    }
    if arg
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'.' | b'_' | b'-' | b':' | b'+' | b'@' | b'='))
    {
        return arg.to_owned();
    }
    let mut out = String::with_capacity(arg.len() + 2);
    out.push('\'');
    for ch in arg.chars() {
        if ch == '\'' {
            out.push_str("'\"'\"'");
        } else {
            out.push(ch);
        }
    }
    out.push('\'');
    out
}

/// Windows `CreateProcess` / PowerShell-safe double-quote escaping.
pub fn shell_quote_windows(arg: &str) -> String {
    if arg.is_empty() {
        return "\"\"".to_owned();
    }
    if !arg.chars().any(|c| matches!(c, ' ' | '\t' | '"' | '\n' | '\r')) {
        return arg.to_owned();
    }
    let mut out = String::with_capacity(arg.len() + 2);
    out.push('"');
    let mut backslashes = 0usize;
    for ch in arg.chars() {
        if ch == '\\' {
            backslashes += 1;
        } else if ch == '"' {
            out.extend(std::iter::repeat_n('\\', backslashes * 2 + 1));
            out.push('"');
            backslashes = 0;
        } else {
            out.extend(std::iter::repeat_n('\\', backslashes));
            backslashes = 0;
            out.push(ch);
        }
    }
    out.extend(std::iter::repeat_n('\\', backslashes * 2));
    out.push('"');
    out
}
