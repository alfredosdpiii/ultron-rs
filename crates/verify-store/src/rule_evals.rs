//! Change-gated evaluation when a PR edits agent rules or skills (`AGENTS.md`, `SKILL.md`, etc.).

use crate::repo_id::StorePaths;
use crate::toml_parse::from_toml_str;
use crate::tools::{PROMPTFOO, resolve_tool};
use std::path::Path;
use proc_shim::command::{Command, Stdio};
use ultron_json::{
    JsonDecode, JsonDecodeError, JsonEncode, JsonMap, JsonValue, expect_object, optional_field_or,
    require_field,
};

const MAX_RULE_LINES: usize = 300;

#[derive(Debug, Clone, Default)]
pub struct AbTasksManifest {
    pub task: Vec<AbTask>,
}

impl JsonEncode for AbTasksManifest {
    fn to_json(&self) -> JsonValue {
        let mut map = JsonMap::with_capacity(1);
        map.insert("task".to_string(), self.task.to_json());
        JsonValue::Object(map)
    }
}

impl JsonDecode for AbTasksManifest {
    fn from_json(value: &JsonValue) -> Result<Self, JsonDecodeError> {
        let obj = expect_object(value)?;
        Ok(Self {
            task: optional_field_or(obj, "task", Vec::new())?,
        })
    }
}

#[derive(Debug, Clone)]
pub struct AbTask {
    pub name: String,
    /// Shell command evaluated twice: once with `ULTRON_RULE_VARIANT=base` and once with `pr`.
    pub verify_cmd: String,
}

impl JsonEncode for AbTask {
    fn to_json(&self) -> JsonValue {
        let mut map = JsonMap::with_capacity(2);
        map.insert("name".to_string(), self.name.to_json());
        map.insert("verify_cmd".to_string(), self.verify_cmd.to_json());
        JsonValue::Object(map)
    }
}

impl JsonDecode for AbTask {
    fn from_json(value: &JsonValue) -> Result<Self, JsonDecodeError> {
        let obj = expect_object(value)?;
        Ok(Self {
            name: require_field(obj, "name")?,
            verify_cmd: require_field(obj, "verify_cmd")?,
        })
    }
}

/// Compare base vs PR A/B pass counts and return a blocking reason if PR regressed.
pub fn evaluate_ab_regression(
    task_name: &str,
    base_passed: bool,
    pr_passed: bool,
) -> Option<String> {
    if base_passed && !pr_passed {
        Some(format!(
            "verify/rule-eval (A/B:{task_name}): PR rule regressed compared to base rule"
        ))
    } else {
        None
    }
}

fn run_ab_variant(
    repo_root: &Path,
    paths: &StorePaths,
    base: &str,
    cmd: &str,
    variant: &str,
) -> bool {
    Command::new("sh")
        .args(["-c", cmd])
        .current_dir(repo_root)
        .env("ULTRON_RULE_VARIANT", variant)
        .env("ULTRON_RULE_BASE", base)
        .env("ULTRON_RULE_EVALS_DIR", &paths.rule_evals)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

fn run_ab_tier2(repo_root: &Path, paths: &StorePaths, base: &str, outcome: &mut RuleEvalOutcome) {
    let manifest_path = paths.rule_evals.join("ab-tasks.toml");
    if !manifest_path.is_file() {
        return;
    }

    let Ok(text) = std::fs::read_to_string(&manifest_path) else {
        outcome
            .blocking
            .push("verify/rule-eval: cannot read ab-tasks.toml".to_string());
        return;
    };

    let manifest: AbTasksManifest = match from_toml_str(&text) {
        Ok(parsed) => parsed,
        Err(err) => {
            outcome
                .blocking
                .push(format!("verify/rule-eval: invalid ab-tasks.toml: {err}"));
            return;
        }
    };

    for task in &manifest.task {
        let base_ok = run_ab_variant(repo_root, paths, base, &task.verify_cmd, "base");
        let pr_ok = run_ab_variant(repo_root, paths, base, &task.verify_cmd, "pr");
        if let Some(err) = evaluate_ab_regression(&task.name, base_ok, pr_ok) {
            outcome.blocking.push(err);
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct RuleEvalOutcome {
    pub blocking: Vec<String>,
    pub warnings: Vec<String>,
    pub not_checked: Vec<String>,
}

/// True when `rel_path` is an agent rule, skill, or instruction file.
pub fn is_rule_or_skill_file(rel_path: &str) -> bool {
    let file_name = Path::new(rel_path)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("");
    matches!(
        file_name,
        "AGENTS.md" | "CLAUDE.md" | "SKILL.md" | ".cursorrules" | "copilot-instructions.md"
    ) || (rel_path.contains(".cursor/rules/") && rel_path.ends_with(".mdc"))
}

fn has_skill_frontmatter(text: &str) -> bool {
    let mut lines = text.lines();
    if lines.next().map(str::trim) != Some("---") {
        return false;
    }
    let mut has_name = false;
    let mut has_desc = false;
    for line in lines {
        let trimmed = line.trim();
        if trimmed == "---" {
            return has_name && has_desc;
        }
        if trimmed.starts_with("name:") {
            has_name = true;
        } else if trimmed.starts_with("description:") {
            has_desc = true;
        }
    }
    false
}

/// Run Tier 0 deterministic rule/skill checks, Tier 1 Promptfoo evals, and Tier 2 A/B micro-tasks.
pub fn run_rule_eval_gate(
    repo_root: &Path,
    paths: &StorePaths,
    base: &str,
    changed_files: &[String],
) -> RuleEvalOutcome {
    let mut outcome = RuleEvalOutcome::default();
    let rule_files: Vec<&String> = changed_files
        .iter()
        .filter(|path| is_rule_or_skill_file(path))
        .collect();
    if rule_files.is_empty() {
        return outcome;
    }

    for rel in &rule_files {
        let full = repo_root.join(rel);
        let Ok(text) = std::fs::read_to_string(&full) else {
            continue;
        };
        let line_count = text.lines().count();
        if line_count > MAX_RULE_LINES {
            outcome.warnings.push(format!(
                "verify/rule-eval: {rel} is {line_count} lines (budget: <= {MAX_RULE_LINES})"
            ));
        }
        if rel.ends_with("SKILL.md") && !has_skill_frontmatter(&text) {
            outcome.blocking.push(format!(
                "verify/rule-eval: {rel} missing required YAML frontmatter (`name:` and `description:`)"
            ));
        }
    }

    let promptfoo_cfg = paths.rule_evals.join("promptfooconfig.yaml");
    if promptfoo_cfg.is_file() {
        run_promptfoo(repo_root, paths, &promptfoo_cfg, &mut outcome);
    }
    run_ab_tier2(repo_root, paths, base, &mut outcome);
    outcome
}

fn run_promptfoo(
    repo_root: &Path,
    paths: &StorePaths,
    promptfoo_cfg: &Path,
    outcome: &mut RuleEvalOutcome,
) {
    let Some(cmd_spec) = resolve_tool(&PROMPTFOO) else {
        outcome
            .not_checked
            .push("verify/rule-eval: promptfoo not installed and npx unavailable".to_string());
        return;
    };
    let out_file = paths.cache.join("rule-eval-last.json");
    let args = vec![
        "eval".to_string(),
        "-c".to_string(),
        promptfoo_cfg.to_string_lossy().to_string(),
        "--no-cache".to_string(),
        "--output".to_string(),
        out_file.to_string_lossy().to_string(),
    ];
    match cmd_spec.command(&args, repo_root).output() {
        Ok(out) if !out.status.success() => {
            outcome.blocking.push(format!(
                "verify/rule-eval: promptfoo eval failed (exit {})",
                out.status.code().unwrap_or(1)
            ));
        }
        Err(err) => {
            outcome
                .not_checked
                .push(format!("verify/rule-eval: failed to spawn promptfoo: {err}"));
        }
        Ok(_) => {}
    }
}
