//! Shell command guardrails (`command_refusal`, destructive git, write redirects) and event log explanation.

use std::path::{Path, PathBuf};
use ultron_json::JsonValue;

pub fn shlex_quote(text: &str) -> String {
    if text.is_empty() {
        return "''".to_string();
    }
    let safe = text
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || b"@%+=:,./-_".contains(&byte));
    if safe {
        return text.to_string();
    }
    format!("'{}'", text.replace('\'', "'\"'\"'"))
}

pub fn destructive_git(words: &[String]) -> bool {
    let mut iter = words.iter().map(String::as_str);
    let Some(first) = iter.next() else {
        return false;
    };
    let bin = first.rsplit('/').next().unwrap_or(first);
    if bin != "git" {
        return false;
    }

    let rest: Vec<&str> = iter.collect();
    let has = |needle: &str| rest.contains(&needle);

    if has("reset") && has("--hard") {
        return true;
    }
    if has("clean") && rest.iter().any(|arg| arg.starts_with('-') && arg.contains('f')) {
        return true;
    }
    if has("push")
        && (has("--force") || has("-f") || has("--force-with-lease"))
    {
        return true;
    }
    if has("checkout") && has("--") && has(".") {
        return true;
    }
    false
}

pub fn shell_redirect(command: &str) -> Option<(String, String)> {
    for marker in [">>", ">"] {
        let Some((_, rhs)) = command.split_once(marker) else {
            continue;
        };
        let target = rhs
            .split_whitespace()
            .next()
            .unwrap_or("")
            .trim_matches(|ch| ch == '\'' || ch == '"');
        if !target.is_empty() && target != "/dev/null" && !target.starts_with('&') {
            return Some((marker.to_string(), target.to_string()));
        }
    }
    None
}

fn targets_loki_policy(command: &str) -> bool {
    let touches_loki = command.contains(".loki/") || command.contains(".loki ");
    if !touches_loki {
        return false;
    }
    let mutating = [
        "rm ",
        "mv ",
        "cp ",
        "sed -i",
        "tee ",
        ">",
        "chmod ",
        "truncate ",
    ];
    mutating.iter().any(|op| command.contains(op))
}

fn is_source_or_config_target(target: &str) -> bool {
    if target.starts_with("/tmp/") || target.starts_with("/dev/") {
        return false;
    }
    crate::rules::language(target).is_some()
        || target.ends_with(".json")
        || target.ends_with(".toml")
        || target.ends_with(".yml")
        || target.ends_with(".yaml")
}

pub fn command_refusal(root: &Path, command: &str, cwd: &Path) -> Option<String> {
    let _ = (root, cwd);

    for segment in command.split(['|', ';', '&', '\n']) {
        let words: Vec<String> = segment.split_whitespace().map(String::from).collect();
        if destructive_git(&words) {
            return Some(format!(
                "loki: refused destructive git command `{}` \
                 | Fix: avoid `--hard`, `clean -f`, or force-push without explicit confirmation.",
                segment.trim()
            ));
        }
    }

    if targets_loki_policy(command) {
        return Some(
            "loki: protected file: .loki/ policy cannot be modified by shell commands \
             | Fix: keep .loki/ intact."
                .to_string(),
        );
    }

    if let Some((_, target)) = shell_redirect(command)
        && is_source_or_config_target(&target)
    {
        return Some(format!(
            "loki: shell redirect to `{target}` would skip Loki's write check | Fix: use edit() or write()."
        ));
    }

    None
}

pub fn event_path(root: &Path) -> PathBuf {
    root.join(".loki").join("events.jsonl")
}

pub fn explain(root: &Path, limit: i64) -> Result<Vec<String>, String> {
    if limit <= 0 {
        return Ok(Vec::new());
    }

    let path = event_path(root);
    let Ok(raw) = std::fs::read_to_string(&path) else {
        return Ok(vec!["No Loki events recorded yet.".to_string()]);
    };

    let mut lines: Vec<String> = Vec::new();
    for line in raw.lines().filter(|entry| !entry.trim().is_empty()) {
        if let Ok(JsonValue::Object(obj)) = ultron_json::parse(line) {
            let kind = obj
                .get("kind")
                .and_then(JsonValue::as_str)
                .unwrap_or("event");
            let detail = obj
                .get("message")
                .or_else(|| obj.get("detail"))
                .and_then(JsonValue::as_str)
                .unwrap_or(line);
            lines.push(format!("[{kind}] {detail}"));
        } else {
            lines.push(line.to_string());
        }
    }

    let take_count = usize::try_from(limit).unwrap_or(20);
    if lines.len() > take_count {
        let start = lines.len() - take_count;
        lines.drain(0..start);
    }
    Ok(lines)
}
