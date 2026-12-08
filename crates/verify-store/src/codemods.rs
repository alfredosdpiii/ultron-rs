//! Repo-wide AST codemods stored externally in `<store>/codemods/` (primary engine: `ast-grep`).

use crate::repo_id::StorePaths;
use crate::tools::{AST_GREP, resolve_tool};
use serde_json::Value;
use std::path::Path;

#[derive(Debug, Clone, Default)]
pub struct CodemodOutcome {
    pub blocking: Vec<String>,
    pub warnings: Vec<String>,
    pub not_checked: Vec<String>,
}

/// Parse `ast-grep scan --json=compact` stdout into concise blocking/warning lines.
pub fn parse_ast_grep_json(stdout: &str) -> (Vec<String>, Vec<String>) {
    let Ok(Value::Array(items)) = serde_json::from_str::<Value>(stdout) else {
        return (Vec::new(), Vec::new());
    };
    let mut blocking = Vec::new();
    let mut warnings = Vec::new();
    for item in items {
        let file = item["file"].as_str().unwrap_or("<unknown>");
        let line = item["range"]["start"]["line"].as_u64().map_or(1, |n| n + 1);
        let rule = item["ruleId"].as_str().unwrap_or("ast-grep");
        let msg = item["message"].as_str().unwrap_or("codemod rule matched");
        let sev = item["severity"].as_str().unwrap_or("warning");
        let formatted = format!("verify/codemod ({rule}): {file}:{line}: {msg}");
        if sev.eq_ignore_ascii_case("error") {
            blocking.push(formatted);
        } else {
            warnings.push(formatted);
        }
    }
    (blocking, warnings)
}

/// Run `ast-grep scan` against `repo_root` when `<store>/codemods/sgconfig.yml` exists.
pub fn run_codemod_gate(repo_root: &Path, paths: &StorePaths, apply: bool) -> CodemodOutcome {
    let mut outcome = CodemodOutcome::default();
    if !paths.codemods_config.is_file() {
        return outcome;
    }
    let Some(cmd_spec) = resolve_tool(&AST_GREP) else {
        outcome
            .not_checked
            .push("verify/codemod: ast-grep not installed and mise/npx unavailable".to_string());
        return outcome;
    };

    let mut args = vec![
        "scan".to_string(),
        "-c".to_string(),
        paths.codemods_config.to_string_lossy().to_string(),
    ];
    if apply {
        args.push("--update-all".to_string());
    } else {
        args.push("--json=compact".to_string());
    }
    args.push(repo_root.to_string_lossy().to_string());

    let output = match cmd_spec.command(&args, repo_root).output() {
        Ok(out) => out,
        Err(err) => {
            outcome
                .not_checked
                .push(format!("verify/codemod: failed to spawn ast-grep: {err}"));
            return outcome;
        }
    };

    if apply {
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            outcome.blocking.push(format!(
                "verify/codemod: ast-grep --update-all failed: {}",
                stderr.trim()
            ));
        }
        return outcome;
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    let (blocking, warnings) = parse_ast_grep_json(&stdout);
    outcome.blocking.extend(blocking);
    outcome.warnings.extend(warnings);
    if !output.status.success() && outcome.blocking.is_empty() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        outcome.blocking.push(format!(
            "verify/codemod: ast-grep exited {} ({})",
            output.status.code().unwrap_or(1),
            stderr.trim()
        ));
    }
    outcome
}
