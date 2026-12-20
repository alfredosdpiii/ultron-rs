//! Pre-PR quality gate, push/PR gate pass cache, and GitHub Actions workflow discovery.

use std::path::{Path, PathBuf};
use ultron_json::{JsonMap, JsonValue};

pub const DEFAULT_WARN_LOC: usize = 1_000;
pub const DEFAULT_BLOCK_LOC: usize = 3_000;
pub const DEFAULT_BLOCK_FILES: usize = 50;

const LOCAL_SAFE_CI_PREFIXES: [&str; 12] = [
    "pytest",
    "ruff",
    "mypy",
    "oxlint",
    "npm test",
    "npm run lint",
    "npm run typecheck",
    "npx vitest",
    "cargo test",
    "cargo clippy",
    "go test",
    "pip-audit",
];

const REMOTE_ONLY_CI_MARKERS: [&str; 8] = [
    "gcloud ",
    "docker ",
    "terraform ",
    "secrets.",
    "aws ",
    "kubectl ",
    "gh ",
    "actions/",
];

const SHELL_META_TOKENS: [&str; 9] = [";", "&&", "||", "|", "$(", "`", ">", "<", "&"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkflowStep {
    pub workflow: String,
    pub command: String,
    pub local_safe: bool,
    pub working_directory: Option<String>,
    pub pinned_version: Option<String>,
}

#[derive(Debug, Clone)]
pub struct PrePrOptions {
    pub base: String,
    pub warn_loc: usize,
    pub block_loc: usize,
    pub block_files: usize,
    pub run_ci: bool,
    pub stress_tests: bool,
}

#[derive(Debug, Clone, Default)]
pub struct PrePrReport {
    pub blocking: Vec<String>,
    pub warnings: Vec<String>,
    pub not_checked: Vec<String>,
    pub changed_files: usize,
    pub total_loc: usize,
    pub tree_sha256: String,
}

impl PrePrReport {
    pub fn passed(&self) -> bool {
        self.blocking.is_empty()
    }
}

fn cache_base_dir() -> PathBuf {
    if let Ok(xdg) = std::env::var("XDG_CACHE_HOME")
        && !xdg.trim().is_empty()
    {
        return PathBuf::from(xdg).join("loki").join("pre-pr");
    }
    if let Ok(home) = std::env::var("HOME")
        && !home.trim().is_empty()
    {
        return PathBuf::from(home)
            .join(".cache")
            .join("loki")
            .join("pre-pr");
    }
    std::env::temp_dir().join("loki-pre-pr")
}

fn pass_cache_path(root: &Path) -> PathBuf {
    let canonical = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let key = crate::compat::sha256_hex(canonical.to_string_lossy().as_bytes());
    cache_base_dir().join(format!("{}.json", &key[..16]))
}

pub fn current_tree_sha256(root: &Path) -> String {
    let (_, digest) = crate::attest::git_subject_digest(root);
    digest
}

pub fn record_pass(root: &Path, tree_sha256: &str) -> std::io::Result<()> {
    let path = pass_cache_path(root);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut doc = JsonMap::new();
    doc.insert("tree_sha256".into(), JsonValue::from(tree_sha256));
    let body = ultron_json::stringify_pretty(&JsonValue::Object(doc));
    std::fs::write(path, body.as_bytes())
}

pub fn command_invokes_push_or_pr(command: &str) -> bool {
    for segment in command.split(['|', ';', '&', '\n']) {
        let tokens: Vec<&str> = segment
            .split_whitespace()
            .filter(|word| !(word.contains('=') && !word.starts_with('-')))
            .filter(|word| !matches!(*word, "env" | "sudo" | "nohup"))
            .collect();
        let Some(&first) = tokens.first() else {
            continue;
        };
        let bin = first.rsplit('/').next().unwrap_or(first);
        if bin == "git" && tokens.iter().skip(1).any(|&tok| tok == "push") {
            return true;
        }
        if bin == "gh"
            && tokens
                .windows(2)
                .any(|pair| pair[0] == "pr" && pair[1] == "create")
        {
            return true;
        }
    }
    false
}

pub fn check_push_gate(root: &Path, command: &str) -> Option<String> {
    if std::env::var("LOKI_PRE_PR_GATE").as_deref() != Ok("1")
        || !command_invokes_push_or_pr(command)
    {
        return None;
    }

    let current = current_tree_sha256(root);
    let passed_sha = std::fs::read_to_string(pass_cache_path(root))
        .ok()
        .and_then(|raw| ultron_json::parse(&raw).ok())
        .and_then(|val| val.get("tree_sha256").and_then(JsonValue::as_str).map(String::from));

    if passed_sha.as_deref() == Some(current.as_str()) {
        return None;
    }

    Some(
        "loki/pre-pr-required: `LOKI_PRE_PR_GATE=1` requires a passing `loki pre-pr` on the current tree \
         before `git push` / `gh pr create` | Fix: run `loki pre-pr --run-ci` first."
            .to_string(),
    )
}

pub fn check_pr_size_budget(
    numstat: &str,
    warn_loc: usize,
    block_loc: usize,
    block_files: usize,
) -> (usize, usize, Vec<String>, Vec<String>) {
    let mut files = 0usize;
    let mut total_loc = 0usize;

    for line in numstat.lines() {
        let mut parts = line.split('\t');
        let Some(add_str) = parts.next() else {
            continue;
        };
        let Some(del_str) = parts.next() else {
            continue;
        };
        if parts.next().is_none() {
            continue;
        }
        files += 1;
        let added = add_str.parse::<usize>().unwrap_or(0);
        let deleted = del_str.parse::<usize>().unwrap_or(0);
        total_loc += added + deleted;
    }

    let mut blocking = Vec::new();
    let mut warnings = Vec::new();

    if files > block_files {
        blocking.push(format!(
            "loki/pr-size-files: PR touches {files} files (limit {block_files}) \
             | Fix: split into smaller focused PRs."
        ));
    }
    if total_loc > block_loc {
        blocking.push(format!(
            "loki/pr-size-loc: PR changes {total_loc} lines (limit {block_loc}) \
             | Fix: split into smaller focused PRs."
        ));
    } else if total_loc > warn_loc {
        warnings.push(format!(
            "loki/pr-size-loc: PR changes {total_loc} lines (advisory threshold {warn_loc})."
        ));
    }

    (files, total_loc, blocking, warnings)
}

fn classify_workflow_cmd(
    workflow_name: &str,
    cmd: &str,
    working_directory: Option<String>,
) -> WorkflowStep {
    let has_shell_meta = SHELL_META_TOKENS.iter().any(|tok| cmd.contains(tok));
    let is_remote = has_shell_meta || REMOTE_ONLY_CI_MARKERS.iter().any(|tok| cmd.contains(tok));
    let is_safe = !is_remote
        && LOCAL_SAFE_CI_PREFIXES
            .iter()
            .any(|prefix| cmd.starts_with(prefix));

    WorkflowStep {
        workflow: workflow_name.to_string(),
        command: cmd.to_string(),
        local_safe: is_safe,
        working_directory,
        pinned_version: None,
    }
}

fn collect_multiline_run(
    workflow_name: &str,
    lines: &[&str],
    start: usize,
    base_indent: usize,
    steps: &mut Vec<WorkflowStep>,
) -> usize {
    let mut cursor = start;
    while cursor < lines.len() {
        let raw = lines[cursor];
        let indent = raw.len() - raw.trim_start().len();
        if !raw.trim().is_empty() && indent <= base_indent {
            break;
        }
        let cmd = raw.trim();
        if !cmd.is_empty() && !cmd.starts_with('#') {
            steps.push(classify_workflow_cmd(workflow_name, cmd, None));
        }
        cursor += 1;
    }
    cursor
}

pub fn parse_workflow_yaml(workflow_name: &str, yaml: &str) -> Vec<WorkflowStep> {
    let mut steps = Vec::new();
    let lines: Vec<&str> = yaml.lines().collect();
    let mut idx = 0usize;

    while idx < lines.len() {
        let trimmed = lines[idx].trim();
        let run_value = trimmed
            .strip_prefix("- run:")
            .or_else(|| trimmed.strip_prefix("run:"));
        let Some(rest) = run_value else {
            idx += 1;
            continue;
        };

        let inline = rest.trim();
        if matches!(inline, "|" | "|-" | ">" | ">-") {
            let base_indent = lines[idx].len() - lines[idx].trim_start().len();
            idx = collect_multiline_run(workflow_name, &lines, idx + 1, base_indent, &mut steps);
            continue;
        }

        let cleaned = inline.trim_matches(|ch| ch == '\'' || ch == '"');
        if !cleaned.is_empty() {
            steps.push(classify_workflow_cmd(workflow_name, cleaned, None));
        }
        idx += 1;
    }

    steps
}

pub fn discover_workflow_steps(root: &Path) -> Vec<WorkflowStep> {
    let wf_dir = root.join(".github").join("workflows");
    let Ok(entries) = std::fs::read_dir(&wf_dir) else {
        return Vec::new();
    };

    let mut files: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| ext == "yml" || ext == "yaml")
        })
        .collect();
    files.sort();

    let mut steps = Vec::new();
    for file in files {
        let Ok(raw) = std::fs::read_to_string(&file) else {
            continue;
        };
        let name = file
            .file_name()
            .and_then(|file_name| file_name.to_str())
            .unwrap_or("workflow.yml");
        steps.extend(parse_workflow_yaml(name, &raw));
    }

    steps
}

pub fn run_pre_pr(root: &Path, opts: &PrePrOptions) -> PrePrReport {
    let tree_sha256 = current_tree_sha256(root);
    let numstat = crate::compat::git_output(root, &["diff", "--numstat", &opts.base])
        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
        .unwrap_or_default();

    let (changed_files, total_loc, mut blocking, warnings) =
        check_pr_size_budget(&numstat, opts.warn_loc, opts.block_loc, opts.block_files);

    let changed_names: Vec<String> =
        crate::compat::git_output(root, &["diff", "--name-only", &opts.base])
            .map(|bytes| {
                String::from_utf8_lossy(&bytes)
                    .lines()
                    .filter(|line| !line.is_empty())
                    .map(String::from)
                    .collect()
            })
            .unwrap_or_default();

    let mut changes = Vec::new();
    for rel in &changed_names {
        let abs = root.join(rel);
        let Ok(new_text) = std::fs::read_to_string(&abs) else {
            continue;
        };
        let rev_spec = format!("{}:{rel}", opts.base);
        let old_text = crate::compat::git_output(root, &["show", &rev_spec])
            .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
            .unwrap_or_default();
        blocking.extend(crate::trojan::check_invisible_unicode(rel, &new_text));
        blocking.extend(crate::trojan::check_cuckoo_config(rel, &old_text, &new_text));
        changes.push((rel.clone(), old_text, new_text));
    }

    if let Ok(rule_hits) = crate::rules::content_rule_violations(&changes, false) {
        blocking.extend(rule_hits);
    }

    if blocking.is_empty() {
        let _ = record_pass(root, &tree_sha256);
    }

    PrePrReport {
        blocking,
        warnings,
        not_checked: Vec::new(),
        changed_files,
        total_loc,
        tree_sha256,
    }
}
