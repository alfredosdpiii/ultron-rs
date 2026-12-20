//! Core deterministic content rules (secrets, conflict markers, workflow injection).

use crate::{CheckError, py};
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;
use ultron_regex::Regex;

pub type Change = (String, String, String);
pub type Finding = (&'static str, String, usize);

struct SecretPattern {
    rule: &'static str,
    message: &'static str,
    regex: Regex,
}

static SECRET_PATTERNS: LazyLock<Vec<SecretPattern>> = LazyLock::new(|| {
    vec![
        SecretPattern {
            rule: "loki/secret",
            message: concat!(
                "hardcoded credential (private key); ",
                "load it from the environment or a secret store and rotate the exposed value",
            ),
            regex: Regex::new(r"-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----").expect("static regex"),
        },
        SecretPattern {
            rule: "loki/secret",
            message: concat!(
                "hardcoded credential (AWS access key); ",
                "load it from the environment or a secret store and rotate the exposed value",
            ),
            regex: Regex::new(r"\b(?:AKIA|ASIA)[0-9A-Z]{16}\b").expect("static regex"),
        },
        SecretPattern {
            rule: "loki/secret",
            message: concat!(
                "hardcoded credential (GitHub token); ",
                "load it from the environment or a secret store and rotate the exposed value",
            ),
            regex: Regex::new(r"\b(?:ghp|gho|ghu|ghs|ghr)_[A-Za-z0-9]{36}\b").expect("static regex"),
        },
        SecretPattern {
            rule: "loki/secret",
            message: concat!(
                "hardcoded credential (OpenAI API key); ",
                "load it from the environment or a secret store and rotate the exposed value",
            ),
            regex: Regex::new(r"\bsk-(?:proj-)?[A-Za-z0-9_-]{20,}\b").expect("static regex"),
        },
        SecretPattern {
            rule: "loki/secret",
            message: concat!(
                "hardcoded credential (Anthropic API key); ",
                "load it from the environment or a secret store and rotate the exposed value",
            ),
            regex: Regex::new(r"\bsk-ant-[A-Za-z0-9_-]{20,}\b").expect("static regex"),
        },
        SecretPattern {
            rule: "loki/secret",
            message: concat!(
                "hardcoded credential (Slack token); ",
                "load it from the environment or a secret store and rotate the exposed value",
            ),
            regex: Regex::new(r"\bxox[baprs]-[0-9A-Za-z-]{10,}\b").expect("static regex"),
        },
        SecretPattern {
            rule: "loki/conflict-marker",
            message: "unresolved merge conflict marker",
            regex: Regex::new(r"^(?:<{7}|>{7}) ").expect("static regex"),
        },
    ]
});

static WORKFLOW_EXPR_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\$\{\{\s*github\.event\.(?:issue|pull_request|comment|head_commit)\.")
        .expect("static regex")
});

pub fn entropy(value: &str) -> f64 {
    if value.is_empty() {
        return 0.0;
    }

    let mut counts: HashMap<char, usize> = HashMap::new();
    let mut total = 0usize;
    for ch in value.chars() {
        *counts.entry(ch).or_insert(0) += 1;
        total += 1;
    }

    let len = total as f64;
    let mut bits = 0.0;
    for count in counts.values() {
        let prob = (*count as f64) / len;
        bits -= prob * prob.log2();
    }
    bits
}

pub fn suffix(relative: &str) -> Option<String> {
    let file_name = relative.rsplit('/').next().unwrap_or(relative);
    let (_, ext) = file_name.rsplit_once('.')?;
    if ext.is_empty() {
        return None;
    }
    Some(format!(".{}", ext.to_ascii_lowercase()))
}

pub fn language(relative: &str) -> Option<&'static str> {
    let ext = suffix(relative)?;
    match ext.as_str() {
        ".py" | ".pyi" => Some("python"),
        ".ts" | ".tsx" | ".mts" | ".cts" => Some("typescript"),
        ".js" | ".jsx" | ".mjs" | ".cjs" => Some("javascript"),
        ".rs" => Some("rust"),
        ".go" => Some("go"),
        ".ex" | ".exs" => Some("elixir"),
        ".rb" => Some("ruby"),
        ".java" => Some("java"),
        ".c" | ".h" | ".cc" | ".cpp" | ".hpp" => Some("c"),
        ".cs" => Some("csharp"),
        ".zig" => Some("zig"),
        ".lua" => Some("lua"),
        _ => None,
    }
}

pub fn workflow_injection(text: &str) -> Vec<Finding> {
    let mut findings = Vec::new();
    for (idx, line) in py::splitlines(text, false).iter().enumerate() {
        if WORKFLOW_EXPR_RE.is_match(line) {
            findings.push((
                "loki/workflow-injection",
                "untrusted github.event expression interpolated in workflow script".to_string(),
                idx + 1,
            ));
        }
    }
    findings
}

fn scan_content_lines(relative: &str, text: &str) -> Vec<Finding> {
    let mut findings = Vec::new();
    for (idx, line) in py::splitlines(text, false).iter().enumerate() {
        for spec in SECRET_PATTERNS.iter() {
            if spec.regex.is_match(line) {
                findings.push((spec.rule, spec.message.to_string(), idx + 1));
            }
        }
    }

    if relative.contains(".github/workflows/")
        && (relative.ends_with(".yml") || relative.ends_with(".yaml"))
    {
        findings.extend(workflow_injection(text));
    }

    findings
}

fn added_lines(old_text: &str, new_text: &str) -> HashSet<usize> {
    let old_lines = py::splitlines(old_text, false);
    let new_lines = py::splitlines(new_text, false);
    let mut added = HashSet::new();
    for (tag, _, _, j1, j2) in py::opcodes(&old_lines, &new_lines) {
        if tag == "insert" || tag == "replace" {
            added.extend((j1 + 1)..=j2);
        }
    }
    added
}

pub fn content_rule_violations(
    changes: &[Change],
    fallback: bool,
) -> Result<Vec<String>, CheckError> {
    let mut violations = Vec::new();

    for (path, old_text, new_text) in changes {
        if fallback && language(path).is_none() {
            continue;
        }
        let added = if old_text.is_empty() {
            None
        } else {
            Some(added_lines(old_text, new_text))
        };

        for (rule, message, line_no) in scan_content_lines(path, new_text) {
            if added.as_ref().is_some_and(|set| !set.contains(&line_no)) {
                continue;
            }
            let formatted = format!("{path}:{line_no}: {rule}: {message}");
            if !violations.contains(&formatted) {
                violations.push(formatted);
            }
        }
    }

    Ok(violations)
}
