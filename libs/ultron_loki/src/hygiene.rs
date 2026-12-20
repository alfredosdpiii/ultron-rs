//! Code hygiene advisory notes (`Level`, `Squiggle`, `score`, `notes`, `written`, `changed`).

use crate::proc::Deadline;
use crate::py;
use std::collections::HashSet;
use std::path::Path;
use ultron_json::{JsonMap, JsonValue};

pub const HYGIENE_ENV: &str = "LOKI_HYGIENE";

pub const DEFAULT_KINDS: [&str; 7] = [
    "deep_nesting",
    "noisy_comment",
    "swallowed_error",
    "poor_naming",
    "special_casing",
    "duplicate_block",
    "cramped_layout",
];

const MAX_NOTES: usize = 10;
const DENSE_LINE_LIMIT: usize = 140;
const DEEP_INDENT_COLS: usize = 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Off,
    On,
    All,
}

pub fn level(env: Option<&str>, settings: &JsonMap) -> Level {
    let named = env
        .map(|val| val.trim().to_ascii_lowercase())
        .filter(|val| !val.is_empty())
        .or_else(|| {
            settings
                .get("hygiene")
                .and_then(JsonValue::as_str)
                .map(String::from)
        });

    match named.as_deref() {
        Some("all") => Level::All,
        Some("off" | "0" | "false" | "no" | "none") => Level::Off,
        _ => Level::On,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Squiggle {
    pub line: usize,
    pub kind: String,
    pub message: String,
}

fn leading_columns(line: &str) -> usize {
    let mut cols = 0usize;
    for ch in line.chars() {
        match ch {
            ' ' => cols += 1,
            '\t' => cols += 4,
            _ => break,
        }
    }
    cols
}

fn is_python_except_header(trimmed: &str) -> bool {
    trimmed == "except:" || (trimmed.starts_with("except ") && trimmed.ends_with(':'))
}

fn next_body_swallows(lines: &[&str], header_idx: usize, header_indent: usize) -> bool {
    for next in lines.iter().skip(header_idx + 1) {
        let trimmed = next.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        return leading_columns(next) > header_indent
            && matches!(trimmed, "pass" | "..." | "return None");
    }
    false
}

fn score_single(text: &str) -> Vec<Squiggle> {
    let lines = py::splitlines(text, false);
    let mut hits = Vec::new();
    for (idx, line) in lines.iter().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let line_no = idx + 1;
        let indent = leading_columns(line);

        if indent >= DEEP_INDENT_COLS && !trimmed.starts_with(['/', '#', '*']) {
            hits.push(Squiggle {
                line: line_no,
                kind: "deep_nesting".to_string(),
                message: "deeply nested block; flatten with early returns or a helper".to_string(),
            });
            continue;
        }

        if line.len() > DENSE_LINE_LIMIT
            && !trimmed.contains("http://")
            && !trimmed.contains("https://")
        {
            hits.push(Squiggle {
                line: line_no,
                kind: "dense_line".to_string(),
                message: "overly dense line; split into named intermediate steps".to_string(),
            });
            continue;
        }

        let single_line_swallow = trimmed == "except Exception: pass"
            || trimmed == "except: pass"
            || trimmed == "catch (_) {}"
            || trimmed == "catch (e) {}";
        let multiline_swallow =
            is_python_except_header(trimmed) && next_body_swallows(&lines, idx, indent);
        if single_line_swallow || multiline_swallow {
            hits.push(Squiggle {
                line: line_no,
                kind: "swallowed_error".to_string(),
                message: "error silently swallowed; handle or propagate explicitly".to_string(),
            });
        }
    }
    hits
}

pub fn score(texts: &[&str], deadline: Deadline) -> Result<Vec<Vec<Squiggle>>, String> {
    deadline.timeout().map_err(|err| err.describe())?;
    Ok(texts.iter().map(|text| score_single(text)).collect())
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

pub fn notes(
    path: &str,
    old_text: &str,
    new_text: &str,
    squiggles: &[Squiggle],
    level: Level,
) -> Vec<String> {
    if level == Level::Off || squiggles.is_empty() {
        return Vec::new();
    }

    let filter = (!old_text.is_empty()).then(|| added_lines(old_text, new_text));

    let mut out = Vec::new();
    for item in squiggles {
        if level == Level::On && !DEFAULT_KINDS.contains(&item.kind.as_str()) {
            continue;
        }
        if filter.as_ref().is_some_and(|set| !set.contains(&item.line)) {
            continue;
        }
        let slug = item.kind.replace('_', "-");
        out.push(format!(
            "{path}:{}: loki/hygiene-{slug}: {}",
            item.line, item.message
        ));
        if out.len() >= MAX_NOTES {
            break;
        }
    }
    out
}

pub fn written(root: &Path, files: &[String], level: Level) -> Vec<String> {
    if level == Level::Off || files.is_empty() {
        return Vec::new();
    }

    let mut result = Vec::new();
    for rel in files {
        if crate::rules::language(rel).is_none() {
            continue;
        }
        let Ok(new_text) = std::fs::read_to_string(root.join(rel)) else {
            continue;
        };
        let rev_spec = format!("HEAD:{rel}");
        let old_text = crate::compat::git_output(root, &["show", &rev_spec])
            .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
            .unwrap_or_default();
        let squiggles = score_single(&new_text);
        result.extend(notes(rel, &old_text, &new_text, &squiggles, level));
        if result.len() >= MAX_NOTES {
            result.truncate(MAX_NOTES);
            break;
        }
    }
    result
}

pub fn changed(root: &Path, base: &str, level: Level) -> Vec<String> {
    if level == Level::Off {
        return Vec::new();
    }

    let files: Vec<String> = crate::compat::git_output(root, &["diff", "--name-only", base])
        .map(|bytes| {
            String::from_utf8_lossy(&bytes)
                .lines()
                .filter(|line| !line.is_empty())
                .map(String::from)
                .collect()
        })
        .unwrap_or_default();

    written(root, &files, level)
}
