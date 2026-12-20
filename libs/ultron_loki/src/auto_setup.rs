//! Automatic one-time `.loki/` policy initialization and background commit notice.

use std::path::{Path, PathBuf};
use proc_shim::command::{Command, Stdio};
use ultron_json::JsonValue;

pub const LOKI_AUTOCOMMIT_ENV: &str = "ULTRON_LOKI_AUTOCOMMIT";
pub const LOKI_AUTOINIT_ENV: &str = "ULTRON_LOKI_AUTOINIT";

const GIT_VARIABLES: [&str; 9] = [
    "PATH",
    "HOME",
    "GIT_AUTHOR_NAME",
    "GIT_AUTHOR_EMAIL",
    "GIT_COMMITTER_NAME",
    "GIT_COMMITTER_EMAIL",
    "GIT_CONFIG_GLOBAL",
    "GIT_CONFIG_NOSYSTEM",
    crate::compat::WORKTREE_ENV,
];

pub struct SetupContext<'a> {
    pub cwd: &'a Path,
    pub home: &'a Path,
    pub var: &'a dyn Fn(&str) -> Option<String>,
    pub settings: &'a JsonValue,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Setup {
    Quiet,
    Notice(String),
    Commit(PathBuf),
}

fn flag_disabled(raw: Option<&str>) -> bool {
    let Some(val) = raw.map(str::trim) else {
        return false;
    };
    matches!(
        val.to_ascii_lowercase().as_str(),
        "0" | "false" | "off" | "no" | "none"
    )
}

fn setting_bool(settings: &JsonValue, key: &str, default_val: bool) -> bool {
    settings
        .get(key)
        .and_then(JsonValue::as_bool)
        .unwrap_or(default_val)
}

fn is_ignored_repo(settings: &JsonValue, root: &Path) -> bool {
    let Some(items) = settings.get("ignoreRepos").and_then(JsonValue::as_array) else {
        return false;
    };
    let root_str = root.to_string_lossy();
    items
        .iter()
        .filter_map(JsonValue::as_str)
        .any(|entry| root_str.as_ref() == entry.trim())
}

fn run_git(context: &SetupContext<'_>, cwd: &Path, args: &[&str]) -> Option<(bool, String)> {
    let mut cmd = Command::new("git");
    cmd.args(args)
        .current_dir(cwd)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    for key in GIT_VARIABLES {
        if let Some(val) = (context.var)(key) {
            cmd.env(key, val);
        }
    }

    let output = cmd.output().ok()?;
    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
    Some((output.status.success(), stdout))
}

pub fn git_root(context: &SetupContext<'_>, cwd: &Path) -> Option<PathBuf> {
    let (ok, stdout) = run_git(context, cwd, &["rev-parse", "--show-toplevel"])?;
    (ok && !stdout.is_empty()).then(|| PathBuf::from(stdout))
}

pub fn setup(context: &SetupContext<'_>) -> Setup {
    if flag_disabled((context.var)(LOKI_AUTOINIT_ENV).as_deref())
        || !setting_bool(context.settings, "autoInit", true)
    {
        return Setup::Quiet;
    }

    let Some(root) = git_root(context, context.cwd) else {
        return Setup::Quiet;
    };

    if root.join(".loki").join("loki.json").is_file()
        || crate::config::worktree_fallback_config(&root).is_some()
        || is_ignored_repo(context.settings, &root)
    {
        return Setup::Quiet;
    }

    let target = root.to_string_lossy().into_owned();
    if let Err(err) = crate::scan::install_minimal(&target, false) {
        return Setup::Notice(format!(
            "Loki could not initialize .loki/ in {}: {}",
            root.display(),
            err.describe()
        ));
    }

    let auto_commit = !flag_disabled((context.var)(LOKI_AUTOCOMMIT_ENV).as_deref())
        && setting_bool(context.settings, "autoCommit", true);
    if !auto_commit {
        return Setup::Notice(format!(
            "Created minimal .loki/loki.json in {} (auto-commit disabled).",
            root.display()
        ));
    }

    Setup::Commit(root)
}

pub fn commit_notice(context: &SetupContext<'_>, root: &Path) -> String {
    let add_ok = run_git(context, root, &["add", "--", ".loki/loki.json"])
        .is_some_and(|(ok, _)| ok);
    if !add_ok {
        return format!(
            "Created .loki/loki.json in {} (could not stage automatically).",
            root.display()
        );
    }

    let commit_ok = run_git(
        context,
        root,
        &["commit", "-q", "-m", "Add Loki guardrails", "--", ".loki/loki.json"],
    )
    .is_some_and(|(ok, _)| ok);

    if commit_ok {
        format!("Initialized and committed .loki/loki.json in {}.", root.display())
    } else {
        format!(
            "Created .loki/loki.json in {} (commit skipped; commit .loki/ to enable post-write checks).",
            root.display()
        )
    }
}
