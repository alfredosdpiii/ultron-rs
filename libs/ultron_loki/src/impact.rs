//! Change-impact ranking combining reverse imports, git co-change history, and path proximity.

use crate::graph_jepa::RepoGraph;
use std::collections::{BTreeSet, HashMap};
use std::path::Path;

const MAX_COCHANGE_COMMIT_FILES: usize = 30;
const COCHANGE_DECAY_COMMITS: f64 = 40.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImpactMode {
    ReverseImportsOnly,
    CochangeOnly,
    PathOnly,
    Combined,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ImpactSuggestion {
    pub path: String,
    pub score: f64,
    pub is_test: bool,
    pub reasons: Vec<&'static str>,
}

#[derive(Debug, Clone, Default)]
pub struct CochangeIndex {
    file_weight: HashMap<String, f64>,
    pair_weight: HashMap<String, HashMap<String, f64>>,
}

impl CochangeIndex {
    pub fn from_commits(commits: &[Vec<String>]) -> Self {
        let mut index = Self::default();
        for (age_idx, files) in commits.iter().enumerate() {
            index.record_commit(files, age_idx);
        }
        index
    }

    pub fn record_commit(&mut self, files: &[String], age_idx: usize) {
        let unique: Vec<&str> = files
            .iter()
            .map(String::as_str)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        if unique.len() < 2 || unique.len() > MAX_COCHANGE_COMMIT_FILES {
            return;
        }

        let decay = (-(age_idx as f64) / COCHANGE_DECAY_COMMITS).exp();
        let weight = decay / (unique.len() as f64).sqrt();

        for &src in &unique {
            *self.file_weight.entry(src.to_string()).or_insert(0.0) += weight;
            let row = self.pair_weight.entry(src.to_string()).or_default();
            for &dst in &unique {
                if dst != src {
                    *row.entry(dst.to_string()).or_insert(0.0) += weight;
                }
            }
        }
    }

    pub fn score(&self, edited: &str, candidate: &str) -> f64 {
        let Some(&denom) = self.file_weight.get(edited) else {
            return 0.0;
        };
        if denom <= 1e-12 {
            return 0.0;
        }
        let pair = self
            .pair_weight
            .get(edited)
            .and_then(|row| row.get(candidate))
            .copied()
            .unwrap_or(0.0);
        (pair / denom).clamp(0.0, 1.0)
    }

    pub fn neighbors(&self, edited: &str) -> Vec<String> {
        self.pair_weight
            .get(edited)
            .map(|row| row.keys().cloned().collect())
            .unwrap_or_default()
    }
}

fn is_test_path(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    lower.contains("/tests/")
        || lower.starts_with("tests/")
        || lower.contains("_test.")
        || lower.contains(".test.")
        || lower.contains(".spec.")
        || lower.contains("test_")
}

fn stem(path: &str) -> &str {
    let name = path.rsplit('/').next().unwrap_or(path);
    name.split('.').next().unwrap_or(name)
}

fn parent_dir(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(dir, _)| dir)
}

fn path_affinity(edited: &str, candidate: &str) -> f64 {
    let edit_stem = stem(edited);
    let cand_stem = stem(candidate);
    if !edit_stem.is_empty()
        && edit_stem.len() >= 3
        && (cand_stem.contains(edit_stem) || edit_stem.contains(cand_stem))
    {
        return if is_test_path(candidate) { 0.85 } else { 0.45 };
    }
    if !parent_dir(edited).is_empty() && parent_dir(edited) == parent_dir(candidate) {
        return 0.25;
    }
    0.0
}

pub fn parse_git_log_commits(raw: &str) -> Vec<Vec<String>> {
    let mut commits = Vec::new();
    let mut current = Vec::new();

    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed == "---COMMIT---" {
            if !current.is_empty() {
                commits.push(std::mem::take(&mut current));
            }
            continue;
        }
        if !trimmed.is_empty() {
            current.push(trimmed.to_string());
        }
    }
    if !current.is_empty() {
        commits.push(current);
    }

    commits
}

pub fn load_recent_commits(root: &Path, max_commits: usize) -> Vec<Vec<String>> {
    let limit = format!("-n{max_commits}");
    let args = ["log", &limit, "--name-only", "--pretty=format:---COMMIT---"];
    let Some(bytes) = crate::compat::git_output(root, &args) else {
        return Vec::new();
    };
    parse_git_log_commits(&String::from_utf8_lossy(&bytes))
}

pub fn rank_impact(
    graph: &RepoGraph,
    cochange: &CochangeIndex,
    all_files: &[String],
    edited: &str,
    top_k: usize,
    mode: ImpactMode,
) -> Vec<ImpactSuggestion> {
    if top_k == 0 {
        return Vec::new();
    }

    let reverse_importers: BTreeSet<&str> = graph
        .nodes
        .get(edited)
        .map(|node| node.in_edges.iter().map(String::as_str).collect())
        .unwrap_or_default();

    let mut ranked = Vec::new();
    for candidate in all_files {
        if candidate == edited {
            continue;
        }
        let mut score = 0.0;
        let mut reasons = Vec::new();

        if matches!(mode, ImpactMode::ReverseImportsOnly | ImpactMode::Combined)
            && reverse_importers.contains(candidate.as_str())
        {
            score += 0.6;
            reasons.push("imports");
        }

        if matches!(mode, ImpactMode::CochangeOnly | ImpactMode::Combined) {
            let co = cochange.score(edited, candidate);
            if co >= 0.15 {
                score += co * 0.55;
                reasons.push("cochange");
            }
        }

        if matches!(mode, ImpactMode::PathOnly | ImpactMode::Combined) {
            let prox = path_affinity(edited, candidate);
            if prox > 0.0 {
                score += prox * 0.35;
                reasons.push("path");
            }
        }

        if score >= 0.25 {
            ranked.push(ImpactSuggestion {
                path: candidate.clone(),
                score,
                is_test: is_test_path(candidate),
                reasons,
            });
        }
    }

    ranked.sort_by(|left, right| {
        right
            .score
            .total_cmp(&left.score)
            .then_with(|| left.path.cmp(&right.path))
    });
    ranked.truncate(top_k);
    ranked
}

pub fn format_impact_hint(edited: &str, suggestions: &[ImpactSuggestion]) -> Option<String> {
    if suggestions.is_empty() {
        return None;
    }

    let items: Vec<String> = suggestions
        .iter()
        .map(|item| {
            let tag = if item.is_test { "test" } else { "caller" };
            format!("{} ({tag}, {})", item.path, item.reasons.join("+"))
        })
        .collect();

    Some(format!(
        "loki impact hint for `{edited}`: related files to check: {}",
        items.join(", ")
    ))
}
