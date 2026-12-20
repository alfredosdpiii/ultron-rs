//! Pure-Rust Loki guardrails engine (`ultron_loki`, crate name `loki`).

#![forbid(unsafe_code)]

pub mod analyzers;
pub mod attest;
pub mod auto_setup;
pub mod compat;
pub mod config;
pub mod conventions;

pub mod graph_jepa;
pub mod hygiene;
pub mod impact;
pub mod leases;
pub mod pre_pr;
pub mod proc;

pub mod project;
pub mod py;
pub mod review_checks;
pub mod rules;
pub mod run;
pub mod scan;

pub mod settings;
pub mod shell;
pub mod taint;
pub mod trojan;

pub use review_checks::{
    datamodel, deadcode, diffguard, fn_shape_model, infra_rules, pr_rules, ratchet, reward_hack,
    schema_guard, shape, squint_jepa, wl_hash,
};

use std::fmt;
use std::path::Path;
use std::sync::LazyLock;
use ultron_regex::Regex;

pub const VERSION: &str = "0.14.5";
pub const MAX_VIOLATIONS: usize = 40;

const PROTECTED_FILE: &str = "loki: protected file: ";
const PROTECTED_FILE_HINT: &str = " (";
const OS_KINDS: [&str; 6] = [
    "OSError",
    "FileNotFoundError",
    "PermissionError",
    "IsADirectoryError",
    "NotADirectoryError",
    "TimeoutExpired",
];

static FINDING_PATH: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^([^:\s][^:\n]*?)(?::\d+)?: ").expect("static pattern"));

pub fn strict() -> bool {
    std::env::var("LOKI_STRICT").as_deref() == Ok("1")
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CheckError {
    Value(String),
    Guard(String, String),
}

fn os_kind(error: &std::io::Error) -> &'static str {
    match error.kind() {
        std::io::ErrorKind::NotFound => "FileNotFoundError",
        std::io::ErrorKind::PermissionDenied => "PermissionError",
        std::io::ErrorKind::IsADirectory => "IsADirectoryError",
        std::io::ErrorKind::NotADirectory => "NotADirectoryError",
        std::io::ErrorKind::TimedOut => "TimeoutExpired",
        _ => "OSError",
    }
}

impl CheckError {
    pub fn os(error: &std::io::Error, filename: Option<&str>) -> Self {
        Self::Guard(os_kind(error).into(), py::os_error(error, filename))
    }

    pub fn is_os(&self) -> bool {
        matches!(self, Self::Guard(kind, _) if OS_KINDS.contains(&kind.as_str()))
    }

    pub fn is_timeout(&self) -> bool {
        matches!(self, Self::Guard(kind, _) if kind == "TimeoutExpired")
    }

    pub fn message(&self) -> &str {
        match self {
            Self::Value(msg) | Self::Guard(_, msg) => msg,
        }
    }

    pub fn describe(&self) -> String {
        match self {
            Self::Value(msg) => format!("invalid hook input: {msg}"),
            Self::Guard(kind, msg) => format!("guard error: {kind}: {msg}"),
        }
    }
}

impl fmt::Display for CheckError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.describe())
    }
}

impl std::error::Error for CheckError {}

/// Extracts a finding's file path and line-independent identity key.
pub fn finding_key(root: &Path, finding: &str) -> (String, String) {
    if finding.starts_with("loki: ") {
        let path = finding
            .strip_prefix(PROTECTED_FILE)
            .map(|named| named.split(PROTECTED_FILE_HINT).next().unwrap_or(named));
        return (path.unwrap_or_default().to_string(), finding.to_string());
    }

    let Some(found) = FINDING_PATH.captures(finding) else {
        return (String::new(), finding.to_string());
    };
    let Some(whole) = found.get(0) else {
        return (String::new(), finding.to_string());
    };
    let Some(first) = found.get(1) else {
        return (String::new(), finding.to_string());
    };

    let candidate = first.as_str();
    if !candidate.contains(['.', '/']) && !root.join(candidate).exists() {
        return (String::new(), finding.to_string());
    }

    let rest = &finding[whole.end()..];
    (candidate.to_string(), format!("{candidate}: {rest}"))
}

/// Session policy note: `None` in Loki 0.14.5 so sessions start without upfront prompt bias.
pub fn session_note(_root: &Path) -> Option<String> {
    None
}
