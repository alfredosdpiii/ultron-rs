//! Port of `verdict.ts`: the mechanical checks on a subagent's `rlm.finish` verdict and its one-line completion tag.
//! Nothing here judges quality; a verdict is rejected only for what a program can see.

use crate::json_ext::JsonExt;
use jsrt::utf16;
use std::sync::LazyLock;
use ultron_json::{JsonMap as Map, JsonValue as Value};
use ultron_regex::Regex;

pub const VERDICT_STATUSES: [&str; 3] = ["passed", "failed", "blocked"];
/// Rejected `rlm.finish` calls a child may fix; the next rejection ends its verdict as `invalid`.
pub const MAX_VERDICT_REJECTIONS: u32 = 2;

const SUMMARY_LIMIT: usize = 2_000;
const EVIDENCE_ITEMS: usize = 40;
const EVIDENCE_CHARS: usize = 1_000;
const CHANGED_FILES: usize = 500;
const OUTPUTS_BYTES: usize = 32 * 1024;
const LEFT_ITEMS: usize = 20;
const LEFT_CHARS: usize = 500;

/// JavaScript `\w`, `\d` and `\b` are ASCII; the patterns spell them out so Rust's Unicode classes do not widen them.
static CONCRETE: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    [
        r"(?i)\bexit(?:ed)?(?:\s+(?:with\s+)?(?:code|status))?\s*[:=]?\s*-?[0-9]+\b",
        r"(?i)\b[0-9]+\s+(?:passed|failed|passing|failing|tests?|errors?|warnings?|skipped|files?|matches|lines?)\b",
        r#"(?:^|[\s`'"(=])(?:\.{0,2}/)?[A-Za-z0-9_@+.-]+/[A-Za-z0-9_@+./-]*[A-Za-z0-9_@+-]"#,
        r"\b[A-Za-z0-9_-]{2,}\.[A-Za-z][A-Za-z0-9]{0,5}\b",
        r":[0-9]+(?:[-:][0-9]+)?\b",
    ]
    .iter()
    .map(|pattern| Regex::new(pattern).expect("valid pattern"))
    .collect()
});

/// Evidence a program can recognize as concrete: a command's exit status or counts, a file path, a line.
pub fn is_concrete_evidence(item: &str) -> bool {
    CONCRETE.iter().any(|pattern| pattern.is_match(item))
}

/// A declared path relative to the workspace with `/` separators, or `None` when it lies outside it.
pub fn workspace_path(path: &str, workspace: Option<&str>) -> Option<String> {
    let mut value = path.trim().to_string();
    if value.starts_with('/') {
        value = jsrt::path::relative(workspace?, &value);
        if value.is_empty() || value.starts_with("..") || value.starts_with('/') {
            return None;
        }
    }
    let value = jsrt::path::normalize(&value)
        .trim_end_matches('/')
        .to_string();
    if value == "." || value.is_empty() || value.starts_with("../") || value == ".." {
        return None;
    }
    Some(value)
}

/// `bounded`: whitespace runs collapsed, trimmed, cut to `limit` UTF-16 units with an ellipsis.
fn bounded(value: &str, limit: usize) -> String {
    let flat = jsrt::string::flatten(value);
    if utf16::len(&flat) <= limit {
        return flat;
    }
    format!("{}…", utf16::head_lossy(&flat, limit - 1))
}

fn check_unknown_verdict_fields(payload: &Map, problems: &mut Vec<String>) {
    for key in payload.keys() {
        if ![
            "status",
            "summary",
            "outputs",
            "evidence",
            "changed_files",
            "left",
        ]
        .contains(&key.as_str())
        {
            problems.push(format!(
                "unknown field \"{key}\" (use status, summary, outputs, evidence, changed_files)"
            ));
        }
    }
}

fn validate_verdict_status<'a>(payload: &'a Map, problems: &mut Vec<String>) -> Option<&'a str> {
    let status = payload.get("status");
    let status_text = status
        .and_then(Value::as_str)
        .filter(|s| VERDICT_STATUSES.contains(s));
    if status_text.is_none() {
        let shown = status.map_or("nothing".to_string(), Value::to_string);
        problems.push(format!(
            "status must be \"passed\", \"failed\" or \"blocked\", not {}",
            bounded(&shown, 200)
        ));
    }
    status_text
}

fn validate_verdict_summary<'a>(payload: &'a Map, problems: &mut Vec<String>) -> &'a str {
    let summary = payload
        .get("summary")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim();
    if summary.is_empty() {
        problems
            .push("summary must say in a sentence or two what was done, or what blocked it".into());
    } else if utf16::len(summary) > SUMMARY_LIMIT {
        problems.push(format!(
            "summary is {} characters; keep it under {SUMMARY_LIMIT} (details go in outputs)",
            utf16::len(summary)
        ));
    }
    summary
}

fn validate_verdict_outputs(payload: &Map, problems: &mut Vec<String>) -> Value {
    let outputs = match payload.get("outputs") {
        None | Some(Value::Null) => json!({}),
        Some(other) => other.clone(),
    };
    if !outputs.is_object() {
        problems.push("outputs must be a JSON object (a dict of named results)".into());
    } else if utf16::len(&outputs.to_string()) > OUTPUTS_BYTES {
        problems.push(format!(
            "outputs exceed {OUTPUTS_BYTES} bytes; write large results to a file and return its path"
        ));
    }
    outputs
}

fn collect_evidence_items(items: &[Value], problems: &mut Vec<String>) -> Vec<String> {
    let mut evidence = Vec::new();
    for item in items {
        let Some(text) = item.as_str().filter(|t| !t.trim().is_empty()) else {
            problems.push("every evidence item must be a nonempty string".into());
            break;
        };
        if utf16::len(text) > EVIDENCE_CHARS {
            problems.push(format!(
                "an evidence item is over {EVIDENCE_CHARS} characters; quote the deciding lines only"
            ));
            break;
        }
        evidence.push(text.trim().to_string());
    }
    if items.len() > EVIDENCE_ITEMS {
        problems.push(format!(
            "evidence has {} items; give at most {EVIDENCE_ITEMS}",
            items.len()
        ));
    }
    evidence
}

fn validate_verdict_evidence(
    payload: &Map,
    status_text: Option<&str>,
    problems: &mut Vec<String>,
) -> Vec<String> {
    let raw_evidence = match payload.get("evidence") {
        None | Some(Value::Null) => json!([]),
        Some(other) => other.clone(),
    };
    let Some(items) = raw_evidence.as_array() else {
        problems.push("evidence must be a list of strings".into());
        return Vec::new();
    };
    let evidence = collect_evidence_items(items, problems);
    if status_text == Some("passed") {
        if evidence.is_empty() {
            problems.push("\"passed\" needs evidence: the commands you ran with their exit codes or counts, and the files (with lines) that show the result".into());
        } else if !evidence.iter().any(|e| is_concrete_evidence(e)) {
            problems.push(format!(
                "\"passed\" evidence must be concrete, and none of it is: name a command with its outcome (\"npm test: exit 0, 42 passed\") or a file with lines (\"src/app.ts:40-52 handles the empty case\"), not {}",
                bounded(&Value::String(evidence[0].clone()).to_string(), 80)
            ));
        }
    }
    evidence
}

fn validate_verdict_changed_files(
    payload: &Map,
    workspace: Option<&str>,
    problems: &mut Vec<String>,
) -> Vec<String> {
    let raw_files = match payload.get("changed_files") {
        None | Some(Value::Null) => json!([]),
        Some(other) => other.clone(),
    };
    let mut changed = Vec::new();
    match raw_files.as_array() {
        Some(items)
            if items
                .iter()
                .all(|i| i.as_str().is_some_and(|t| !t.trim().is_empty())) =>
        {
            if items.len() > CHANGED_FILES {
                problems.push(format!(
                    "changed_files has {} paths; list at most {CHANGED_FILES} (or their directories)",
                    items.len()
                ));
            } else {
                for item in items.iter().filter_map(Value::as_str) {
                    let path =
                        workspace_path(item, workspace).unwrap_or_else(|| item.trim().to_string());
                    if !changed.contains(&path) {
                        changed.push(path);
                    }
                }
            }
        }
        _ => problems.push(
            "changed_files must be a list of file paths (relative to the working directory)".into(),
        ),
    }
    changed
}

fn validate_verdict_left(payload: &Map, problems: &mut Vec<String>) -> Vec<String> {
    let Some(raw) = payload.get("left").filter(|v| !v.is_null()) else {
        return Vec::new();
    };
    match raw {
        Value::Array(items)
            if items
                .iter()
                .all(|i| i.as_str().is_some_and(|t| !t.trim().is_empty())) =>
        {
            if items.len() > LEFT_ITEMS {
                problems.push(format!(
                    "left has {} items; give at most {LEFT_ITEMS} (group the rest)",
                    items.len()
                ));
            }
            items
                .iter()
                .filter_map(Value::as_str)
                .map(|item| bounded(item, LEFT_CHARS))
                .collect()
        }
        _ => {
            problems.push("left must be a list of nonempty strings, one per thing left undone or found broken".into());
            Vec::new()
        }
    }
}

/// Checks an `rlm.finish` payload: the normalized verdict, or every problem found.
pub fn validate_verdict(payload: &Map, workspace: Option<&str>) -> Result<Value, Vec<String>> {
    let mut problems = Vec::new();
    check_unknown_verdict_fields(payload, &mut problems);
    let status_text = validate_verdict_status(payload, &mut problems);
    let summary = validate_verdict_summary(payload, &mut problems);
    let outputs = validate_verdict_outputs(payload, &mut problems);
    let evidence = validate_verdict_evidence(payload, status_text, &mut problems);
    let changed = validate_verdict_changed_files(payload, workspace, &mut problems);
    let left = validate_verdict_left(payload, &mut problems);
    if !problems.is_empty() {
        return Err(problems);
    }
    let mut verdict = json!({
        "status": status_text,
        "summary": summary,
        "outputs": outputs,
        "evidence": evidence,
        "changed_files": changed,
    });
    if !left.is_empty() {
        verdict.set("left", json!(left));
    }
    Ok(verdict)
}

/// The `left` items of a child's result (its verdict's), none for a result without a verdict.
pub fn left_items(result: &Value) -> Vec<String> {
    result
        .at("verdict")
        .at("left")
        .as_array()
        .map_or_else(Default::default, |items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
}

fn unmerged_worktree_note(worktree: &Value) -> String {
    match (
        worktree.at("commit").as_str(),
        worktree.at("changed_files").as_array(),
    ) {
        (Some(_), Some(files)) => {
            let branch = match &worktree.at("branch") {
                Value::String(s) => s.clone(),
                Value::Null => "undefined".into(),
                other => other.to_string(),
            };
            format!("{} file(s) on {branch}, not merged yet", files.len())
        }
        _ => String::new(),
    }
}

fn verdict_object_tag(result: &Value, unmerged: String, contract: String) -> String {
    let check = result.at("check");
    let list = |key: &str| check.at(key).as_array().cloned().unwrap_or_default();
    let unobserved = list("unobserved");
    let mut extra = vec![unmerged, contract];
    if !unobserved.is_empty() {
        let first: Vec<&str> = unobserved
            .iter()
            .take(3)
            .filter_map(Value::as_str)
            .collect();
        extra.push(format!("declared but unchanged: {}", first.join(", ")));
    }
    if !list("unreported").is_empty() {
        extra.push(format!("{} undeclared change(s)", list("unreported").len()));
    }
    if !list("outside").is_empty() {
        extra.push(format!(
            "{} change(s) outside its worktree",
            list("outside").len()
        ));
    }
    let left = left_items(result).len();
    if left > 0 {
        extra.push(format!("{left} left undone"));
    }
    extra.retain(|e| !e.is_empty());
    let outcome = check.at("outcome").as_str().unwrap_or("unchecked");
    let status = result
        .at("verdict")
        .at("status")
        .as_str()
        .unwrap_or_default();
    let tail = if extra.is_empty() {
        String::new()
    } else {
        format!("; {}", extra.join("; "))
    };
    format!("[{status}, {outcome}{tail}]")
}

/// One-line tag for a completion event: `[passed, verified]`, `[failed, contradicted; ...]`, `[unverified]`.
pub fn verdict_tag(result: &Value) -> Option<String> {
    let unmerged = unmerged_worktree_note(result.at("worktree"));
    let check = &result.at("check");
    let contract = check
        .at("contract")
        .at("verdict")
        .as_str()
        .map_or(String::new(), |verdict| format!("contract {verdict}"));
    if result.at("verdict").is_object() {
        return Some(verdict_object_tag(result, unmerged, contract));
    }
    if result.at("unverified").as_bool() == Some(true) {
        let rejected = if check.at("outcome").as_str() == Some("invalid") {
            ": verdict rejected"
        } else {
            ""
        };
        let tail: String = [unmerged, contract]
            .iter()
            .filter(|e| !e.is_empty())
            .map(|e| format!("; {e}"))
            .collect();
        return Some(format!("[unverified{rejected}{tail}]"));
    }
    None
}
