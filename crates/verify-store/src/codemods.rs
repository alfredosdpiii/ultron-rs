//! Repo-wide AST codemods stored externally in `<store>/codemods/` (primary engine: `ast-grep`).

use crate::repo_id::StorePaths;
use crate::tools::{AST_GREP, resolve_tool};
use std::path::Path;
use ultron_json::JsonValue;

#[derive(Debug, Clone, Default)]
pub struct CodemodOutcome {
    pub blocking: Vec<String>,
    pub warnings: Vec<String>,
    pub not_checked: Vec<String>,
}

fn format_ast_grep_item(item: &JsonValue) -> (bool, String) {
    let file = item.get("file").and_then(JsonValue::as_str).unwrap_or("<unknown>");
    let line = item
        .get("range")
        .and_then(|range| range.get("start"))
        .and_then(|start| start.get("line"))
        .and_then(JsonValue::as_u64)
        .map_or(1, |num| num + 1);

    let rule = item.get("ruleId").and_then(JsonValue::as_str).unwrap_or("ast-grep");
    let msg = item.get("message").and_then(JsonValue::as_str).unwrap_or("codemod rule matched");
    let sev = item.get("severity").and_then(JsonValue::as_str).unwrap_or("warning");

    let formatted = format!("verify/codemod ({rule}): {file}:{line}: {msg}");
    (sev.eq_ignore_ascii_case("error"), formatted)
}

/// Parse `ast-grep scan --json=compact` stdout into concise blocking/warning lines.
pub fn parse_ast_grep_json(stdout: &str) -> (Vec<String>, Vec<String>) {
    let Ok(JsonValue::Array(items)) = ultron_json::parse(stdout) else {
        return (Vec::new(), Vec::new());
    };
    let mut blocking = Vec::new();
    let mut warnings = Vec::new();
    for item in &items {
        let (is_error, formatted) = format_ast_grep_item(item);
        if is_error {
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
