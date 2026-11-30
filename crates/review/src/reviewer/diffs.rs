//! Pull-request diff preparation, incremental path filtering, and cherry-pick/promotion delta computation.

use std::collections::{HashMap, HashSet};

use super::{Prepared, ReviewerDeps, short};
use crate::checkout::Checkout;
use crate::github::{Error, GitHub, PullRef, PullRequest};
use crate::promotion::{
    PromotionDelta, PromotionSource, changed_new_lines, cherry_sources, promotion_delta, referenced_pulls, source_label,
};

/// The carried sources (`labels`) whose pull request was not approved: none of its reviewers approved it, or one's
/// latest verdict asks for changes, or it is not found. An entirely carried cherry-pick is approved only when this
/// is empty: it was read where those were, and is as approved as they are.
pub(super) fn unapproved_sources(
    github: &GitHub,
    r: &PullRef,
    sources: &[PromotionSource],
    labels: &[String],
) -> Vec<String> {
    let mut out: Vec<String> = sources
        .iter()
        .filter(|source| labels.contains(&source.label) && !is_source_approved(github, r, source))
        .map(|source| source.label.clone())
        .collect();
    out.dedup();
    out
}

fn is_source_approved(github: &GitHub, r: &PullRef, source: &PromotionSource) -> bool {
    let number = source.pull.or_else(|| {
        github
            .commit_pulls(&r.owner, &r.repo, &source.sha)
            .ok()
            .and_then(|pulls| pulls.into_iter().find(|num| *num != r.number))
    });
    let Some(num) = number else {
        return false;
    };
    let Ok(reviews) = github.reviews(&PullRef::new(&r.host, &r.owner, &r.repo, num)) else {
        return false;
    };
    let mut latest: HashMap<String, &str> = HashMap::new();
    for review in &reviews {
        if matches!(review.state.as_str(), "APPROVED" | "CHANGES_REQUESTED" | "DISMISSED") {
            latest.insert(review.user.to_lowercase(), review.state.as_str());
        }
    }
    let has_approval = latest.values().any(|state| *state == "APPROVED");
    let has_block = latest.values().any(|state| *state == "CHANGES_REQUESTED");
    has_approval && !has_block
}

pub(super) fn changed_lines(diff: &str) -> usize {
    diff.lines()
        .filter(|line| {
            let added = line.starts_with('+') && !line.starts_with("+++");
            let removed = line.starts_with('-') && !line.starts_with("---");
            added || removed
        })
        .count()
}

/// The merged pull requests this one carries to its base branch, as diffs (`promotion.rs`): the commits its
/// `git cherry-pick -x` trailers name, and, into a branch other than the default one, the merged pull requests of
/// another base branch that its title or description names. Empty for any other pull request.
fn promotion_sources(github: &GitHub, r: &PullRef, pull: &PullRequest, checkout: &Checkout) -> Vec<PromotionSource> {
    let commits = checkout
        .commits(&checkout.merge_base, &pull.head_sha)
        .unwrap_or_default();
    let mut wanted: Vec<(String, String, Option<u64>)> = cherry_sources(&commits)
        .into_iter()
        .map(|sha| {
            let subject = commits
                .iter()
                .find(|commit| commit.message.contains(&sha))
                .map_or("", |commit| commit.subject.as_str());
            (source_label(subject, &sha), sha, None)
        })
        .collect();
    if !pull.default_branch.is_empty() && pull.base_ref != pull.default_branch {
        collect_referenced_promotions(github, r, pull, &mut wanted);
    }
    if wanted.is_empty() {
        return Vec::new();
    }
    checkout.fetch_commits(&wanted.iter().map(|(_, sha, _)| sha.clone()).collect::<Vec<_>>());
    build_promotion_sources(checkout, wanted)
}

fn collect_referenced_promotions(
    github: &GitHub,
    r: &PullRef,
    pull: &PullRequest,
    wanted: &mut Vec<(String, String, Option<u64>)>,
) {
    let text = format!("{}\n{}", pull.title, pull.body);
    for number in referenced_pulls(&text, r.number) {
        let Ok(other) = github.pull(&PullRef::new(&r.host, &r.owner, &r.repo, number)) else {
            continue;
        };
        if let Some(sha) = other
            .merge_commit_sha
            .filter(|_| other.merged && other.base_ref != pull.base_ref)
            && !wanted.iter().any(|(_, known, _)| *known == sha)
        {
            wanted.push((format!("#{number}"), sha, Some(number)));
        }
    }
}

fn build_promotion_sources(checkout: &Checkout, wanted: Vec<(String, String, Option<u64>)>) -> Vec<PromotionSource> {
    wanted
        .into_iter()
        .filter_map(|(label, sha, number)| {
            let parent = format!("{sha}^1");
            let diff = checkout.diff(&parent, &sha).ok()?;
            let context_differs = match checkout.changed_paths(&checkout.merge_base, &parent) {
                Ok(paths) => paths.into_iter().collect(),
                Err(_) => changes_paths(&diff),
            };
            (!diff.is_empty()).then_some(PromotionSource {
                label,
                sha,
                pull: number,
                diff,
                context_differs,
            })
        })
        .collect()
}

/// The paths a diff touches (its `+++ b/` and `--- a/` lines).
fn changes_paths(diff: &str) -> HashSet<String> {
    diff.lines()
        .filter_map(|line| line.strip_prefix("+++ b/").or_else(|| line.strip_prefix("--- a/")))
        .map(str::to_string)
        .collect()
}

/// Keep only unified-diff file sections whose path appears in `allowed`, so an incremental
/// `last..head` diff after merging the base branch never drags unrelated base-branch files into a PR review.
fn filter_diff_by_paths(diff: &str, allowed: &HashSet<String>) -> String {
    if diff.is_empty() || allowed.is_empty() {
        return String::new();
    }
    let mut kept = String::new();
    let mut section = String::new();
    let mut section_matches = false;
    let flush = |out: &mut String, buf: &mut String, matched: bool| {
        if matched && !buf.is_empty() {
            out.push_str(buf);
        }
        buf.clear();
    };
    for line in diff.split_inclusive('\n') {
        if line.starts_with("diff --git ") {
            flush(&mut kept, &mut section, section_matches);
            section_matches = false;
        }
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if let Some(path) = trimmed
            .strip_prefix("+++ b/")
            .or_else(|| trimmed.strip_prefix("--- a/"))
            && allowed.contains(path)
        {
            section_matches = true;
        }
        section.push_str(line);
    }
    flush(&mut kept, &mut section, section_matches);
    kept
}

/// A file of the head as lines, for what a cherry-pick left out; `None` outside the worktree or when absent.
fn head_lines(work_dir: &str, path: &str) -> Option<Vec<String>> {
    let relative = std::path::Path::new(path);
    if relative.is_absolute()
        || relative
            .components()
            .any(|part| !matches!(part, std::path::Component::Normal(_)))
    {
        return None;
    }
    let text = std::fs::read_to_string(std::path::Path::new(work_dir).join(relative)).ok()?;
    Some(text.split('\n').map(str::to_string).collect())
}

pub(super) struct PreparedDiffs {
    pub(super) diff_path: String,
    pub(super) post_diff_path: String,
    pub(super) earlier_diff_path: String,
    pub(super) has_earlier_diff: bool,
    pub(super) since_sha: Option<String>,
    pub(super) fresh_lines: Option<indexmap::IndexMap<String, Vec<(i64, i64)>>>,
    pub(super) promotion: Option<PromotionDelta>,
    pub(super) promotion_inputs: Vec<PromotionSource>,
}

struct RawDiffs {
    full_diff: String,
    review_diff: String,
    earlier_diff: Option<String>,
    since_sha: Option<String>,
}

fn compute_raw_diffs(
    github: &GitHub,
    r: &PullRef,
    checkout: Option<&Checkout>,
    head: &str,
    last_sha: Option<&str>,
) -> Result<RawDiffs, Error> {
    let Some(checkout) = checkout else {
        let full_diff = github.pull_diff(r)?;
        let earlier_diff = (last_sha == Some(head)).then(String::new);
        return Ok(RawDiffs {
            review_diff: full_diff.clone(),
            full_diff,
            earlier_diff,
            since_sha: None,
        });
    };
    let full_diff = checkout.diff(&checkout.merge_base, head)?;
    if let Some(last) = last_sha.filter(|last| *last != head)
        && checkout.is_ancestor(last, head)
    {
        let incremental = checkout.diff(last, head)?;
        let pr_paths = changes_paths(&full_diff);
        let review_diff = filter_diff_by_paths(&incremental, &pr_paths);
        return Ok(RawDiffs {
            full_diff,
            earlier_diff: Some(review_diff.clone()),
            review_diff,
            since_sha: Some(last.to_string()),
        });
    }
    let earlier_diff = (last_sha == Some(head)).then(String::new);
    Ok(RawDiffs {
        review_diff: full_diff.clone(),
        full_diff,
        earlier_diff,
        since_sha: None,
    })
}

fn compute_promotion(
    deps: &ReviewerDeps,
    github: &GitHub,
    r: &PullRef,
    pull: &PullRequest,
    checkout: &Checkout,
    review_diff: &mut String,
    name: &str,
) -> (Option<PromotionDelta>, Vec<PromotionSource>) {
    let inputs = promotion_sources(github, r, pull, checkout);
    if inputs.is_empty() {
        return (None, inputs);
    }
    let delta = promotion_delta(review_diff, &inputs, &|path| head_lines(&checkout.work_dir, path));
    if delta.sources.is_empty() {
        return (None, inputs);
    }
    (deps.log)(&format!(
        "{name}: carries {}: reading {} of {} changed lines ({} files carried over unchanged, {} read in full \
         for other code around them, {} with lines left out)",
        delta.sources.join(", "),
        changed_lines(&delta.diff),
        changed_lines(review_diff),
        delta.carried_files,
        delta.context_files,
        delta.missing.len()
    ));
    *review_diff = delta.diff.clone();
    (Some(delta), inputs)
}

pub(super) fn prepare_diffs(
    deps: &ReviewerDeps,
    github: &GitHub,
    prepared: &Prepared,
    checkout: Option<&Checkout>,
    scratch: &str,
    name: &str,
) -> Result<PreparedDiffs, Error> {
    let r = &prepared.candidate.pull;
    let pull = &prepared.pull;
    let head = &pull.head_sha;
    let io_err = |err: std::io::Error| Error::Other(err.to_string());
    let mut raw = compute_raw_diffs(github, r, checkout, head, prepared.last_sha.as_deref())?;
    let fresh_lines = if prepared.forced {
        None
    } else if prepared.last_sha.as_deref() == Some(head.as_str()) {
        Some(indexmap::IndexMap::new())
    } else {
        raw.since_sha
            .as_ref()
            .and(raw.earlier_diff.as_deref())
            .map(changed_new_lines)
    };
    if prepared.recheck_only {
        (deps.log)(&format!(
            "{name}: {} was reviewed in full: re-checking the earlier findings only",
            short(head)
        ));
        raw.review_diff = String::new();
    }
    let (promotion, promotion_inputs) = match checkout.filter(|_| !prepared.recheck_only) {
        Some(checkout) => compute_promotion(deps, github, r, pull, checkout, &mut raw.review_diff, name),
        None => (None, Vec::new()),
    };
    let diff_path = jsrt::path::join(&[scratch, "review.diff"]);
    let post_diff_path = jsrt::path::join(&[scratch, "pull.diff"]);
    let earlier_diff_path = jsrt::path::join(&[scratch, "earlier.diff"]);
    std::fs::write(&diff_path, &raw.review_diff).map_err(io_err)?;
    std::fs::write(&post_diff_path, &raw.full_diff).map_err(io_err)?;
    if let Some(earlier_diff) = &raw.earlier_diff {
        std::fs::write(&earlier_diff_path, earlier_diff).map_err(io_err)?;
    }
    Ok(PreparedDiffs {
        diff_path,
        post_diff_path,
        earlier_diff_path,
        has_earlier_diff: raw.earlier_diff.is_some(),
        since_sha: raw.since_sha,
        fresh_lines,
        promotion,
        promotion_inputs,
    })
}
