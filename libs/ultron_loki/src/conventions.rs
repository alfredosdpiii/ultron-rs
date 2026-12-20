//! Repository co-change rule mining (`tarmaq_query`) and error-handling convention mining.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use ultron_json::{JsonMap, JsonValue};

#[derive(Debug, Clone, PartialEq)]
pub struct CochangeRule {
    pub target: String,
    pub support: usize,
    pub confidence: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct RepoConvention {
    pub language: String,
    pub pattern: String,
    pub prevalence: f64,
    pub sample_count: usize,
}

pub fn load_repo_commits(root: &Path, max_commits: usize) -> Vec<Vec<String>> {
    crate::impact::load_recent_commits(root, max_commits)
}

pub fn tarmaq_query(
    commits: &[Vec<String>],
    query_files: &[String],
    limit: usize,
) -> Vec<CochangeRule> {
    if query_files.is_empty() || limit == 0 {
        return Vec::new();
    }

    let query_set: BTreeSet<&str> = query_files.iter().map(String::as_str).collect();
    let mut matching_commits = 0usize;
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();

    for commit in commits {
        let unique: BTreeSet<&str> = commit.iter().map(String::as_str).collect();
        if !unique.iter().any(|file| query_set.contains(file)) {
            continue;
        }
        matching_commits += 1;
        for file in unique {
            if !query_set.contains(file) {
                *counts.entry(file.to_string()).or_insert(0) += 1;
            }
        }
    }

    if matching_commits == 0 {
        return Vec::new();
    }

    let mut rules: Vec<CochangeRule> = counts
        .into_iter()
        .map(|(target, support)| CochangeRule {
            target,
            support,
            confidence: (support as f64) / (matching_commits as f64),
        })
        .collect();

    rules.sort_by(|left, right| {
        right
            .confidence
            .total_cmp(&left.confidence)
            .then_with(|| right.support.cmp(&left.support))
            .then_with(|| left.target.cmp(&right.target))
    });
    rules.truncate(limit);
    rules
}

pub fn load_tracked_sources(root: &Path) -> Vec<(String, String)> {
    let Some(bytes) = crate::compat::git_output(root, &["ls-files"]) else {
        return Vec::new();
    };

    let mut sources = Vec::new();
    for rel in String::from_utf8_lossy(&bytes).lines().take(200) {
        if crate::rules::language(rel).is_none() {
            continue;
        }
        if let Ok(content) = std::fs::read_to_string(root.join(rel)) {
            sources.push((rel.to_string(), content));
        }
    }
    sources
}

pub fn mine_error_conventions(files: &[(String, String)]) -> Vec<RepoConvention> {
    let mut rust_total = 0usize;
    let mut rust_result = 0usize;
    let mut py_total = 0usize;
    let mut py_typed_except = 0usize;

    for (path, content) in files {
        let Some(lang) = crate::rules::language(path) else {
            continue;
        };
        if lang == "rust" {
            rust_total += 1;
            rust_result += usize::from(content.contains("Result<"));
            continue;
        }
        if lang == "python" {
            py_total += 1;
            let typed = content.contains("except ") && !content.contains("except:");
            py_typed_except += usize::from(typed);
        }
    }

    let mut conventions = Vec::new();
    if rust_total > 0 {
        conventions.push(RepoConvention {
            language: "rust".to_string(),
            pattern: "Result<T, E> error propagation".to_string(),
            prevalence: (rust_result as f64) / (rust_total as f64),
            sample_count: rust_total,
        });
    }
    if py_total > 0 {
        conventions.push(RepoConvention {
            language: "python".to_string(),
            pattern: "typed exception handlers".to_string(),
            prevalence: (py_typed_except as f64) / (py_total as f64),
            sample_count: py_total,
        });
    }
    conventions
}

pub fn format_report(
    rules: &[CochangeRule],
    conventions: &[RepoConvention],
    as_json: bool,
) -> String {
    if as_json {
        let json_rules: Vec<JsonValue> = rules
            .iter()
            .map(|rule| {
                let mut obj = JsonMap::new();
                obj.insert("target".into(), JsonValue::from(rule.target.as_str()));
                obj.insert("support".into(), JsonValue::from(rule.support as u64));
                obj.insert("confidence".into(), JsonValue::from(rule.confidence));
                JsonValue::Object(obj)
            })
            .collect();

        let json_conventions: Vec<JsonValue> = conventions
            .iter()
            .map(|conv| {
                let mut obj = JsonMap::new();
                obj.insert("language".into(), JsonValue::from(conv.language.as_str()));
                obj.insert("pattern".into(), JsonValue::from(conv.pattern.as_str()));
                obj.insert("prevalence".into(), JsonValue::from(conv.prevalence));
                obj.insert(
                    "sample_count".into(),
                    JsonValue::from(conv.sample_count as u64),
                );
                JsonValue::Object(obj)
            })
            .collect();

        let mut doc = JsonMap::new();
        doc.insert("cochange_rules".into(), JsonValue::Array(json_rules));
        doc.insert("conventions".into(), JsonValue::Array(json_conventions));
        return ultron_json::stringify_pretty(&JsonValue::Object(doc));
    }

    let mut out = Vec::new();
    if !rules.is_empty() {
        out.push("Co-change rules:".to_string());
        for rule in rules {
            out.push(format!(
                "  - {} (support={}, confidence={:.0}%)",
                rule.target,
                rule.support,
                rule.confidence * 100.0
            ));
        }
    }
    if !conventions.is_empty() {
        out.push("Error conventions:".to_string());
        for conv in conventions {
            out.push(format!(
                "  - [{}] {} ({:.0}% across {} files)",
                conv.language,
                conv.pattern,
                conv.prevalence * 100.0,
                conv.sample_count
            ));
        }
    }
    if out.is_empty() {
        "No co-change rules or conventions mined.".to_string()
    } else {
        out.join("\n")
    }
}
