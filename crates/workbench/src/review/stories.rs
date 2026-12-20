use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use knowledge::extract::language;
use ultron_hash::{Sha256, hex};

use crate::model::Provenance;
use crate::review::git::{RawChangedFile, read_file_at_rev};
use crate::review::types::{
    ReviewCommit, ReviewFileSummary, ReviewScopeKind, ReviewStory, WorktreeChangeState,
};
use crate::spec::ArchitectureSpec;

const LARGE_COMMIT_THRESHOLD: usize = 16;

/// Context for grouping changed files into logical review stories.
pub struct StoryBuildContext<'a> {
    pub repo_root: &'a Path,
    pub scope_kind: ReviewScopeKind,
    pub head_sha: &'a str,
    pub commits: &'a [ReviewCommit],
    pub changed_files: &'a [RawChangedFile],
    pub since_changed: &'a BTreeSet<String>,
    pub spec: Option<&'a ArchitectureSpec>,
}

/// Builds logical review stories covering 100% of `ctx.changed_files`.
pub fn build_stories(ctx: &StoryBuildContext<'_>) -> Vec<ReviewStory> {
    if ctx.changed_files.is_empty() {
        return Vec::new();
    }
    let summaries = build_summary_map(ctx);
    if ctx.scope_kind == ReviewScopeKind::WorkingTree || ctx.commits.is_empty() {
        return build_worktree_stories(&summaries);
    }
    if ctx.commits.len() == 1 {
        return build_single_commit_stories(
            ctx.repo_root,
            ctx.head_sha,
            &ctx.commits[0],
            &summaries,
        );
    }
    if ctx.commits.len() <= LARGE_COMMIT_THRESHOLD {
        return build_per_commit_stories(ctx.commits, &summaries);
    }
    build_topic_grouped_stories(ctx.commits, &summaries)
}

pub(crate) fn build_summary_map(
    ctx: &StoryBuildContext<'_>,
) -> BTreeMap<String, ReviewFileSummary> {
    let mut map = BTreeMap::new();
    for raw in ctx.changed_files {
        let lang = language(&raw.path).map(|l| format!("{l:?}").to_ascii_lowercase());
        let summary = ReviewFileSummary {
            path: raw.path.clone(),
            old_path: raw.old_path.clone(),
            status: raw.status.clone(),
            additions: raw.additions,
            deletions: raw.deletions,
            is_binary: raw.is_binary,
            is_test: is_test_path(&raw.path),
            language: lang,
            component_id: infer_component_id(&raw.path, ctx.spec),
            worktree_state: raw.worktree_state,
            changed_since_last_review: ctx.since_changed.contains(&raw.path),
        };
        map.insert(raw.path.clone(), summary);
    }
    map
}

/// Identifies whether a repository-relative path is a unit, integration, or E2E test file.
#[must_use]
pub fn is_test_path(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    lower.contains(".test.")
        || lower.contains(".spec.")
        || lower.contains("_test.")
        || lower.starts_with("tests/")
        || lower.starts_with("test/")
        || lower.starts_with("e2e/")
        || lower.contains("/tests/")
        || lower.contains("/__tests__/")
        || lower.contains("/e2e/")
}

/// Resolves the workbench component ID for `rel_path` using `.ultron/architecture.toml` or fallback grouping.
#[must_use]
pub fn infer_component_id(rel_path: &str, spec: Option<&ArchitectureSpec>) -> String {
    if let Some(arch) = spec {
        for rule in &arch.components {
            if rule
                .paths
                .iter()
                .any(|glob| crate::discover::path_matches_glob(rel_path, glob))
            {
                return rule.id.clone();
            }
        }
    }
    let parts: Vec<&str> = rel_path.split('/').collect();
    let group =
        if parts.len() >= 2 && matches!(parts[0], "crates" | "packages" | "apps" | "services") {
            parts[1]
        } else if parts.len() >= 2 {
            parts[0]
        } else {
            "root"
        };
    let slug: String = group
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() {
                ch.to_ascii_lowercase()
            } else {
                '_'
            }
        })
        .collect();
    format!("component.{slug}")
}

struct StorySpec<'a> {
    seed: &'a str,
    title: String,
    intent: String,
    source: String,
    prov: Provenance,
    reason: &'a str,
}

fn new_story(
    spec: StorySpec<'_>,
    commits: Vec<ReviewCommit>,
    mut files: Vec<ReviewFileSummary>,
) -> ReviewStory {
    files.sort_by(|a, b| {
        a.is_test
            .cmp(&b.is_test)
            .then_with(|| (b.additions + b.deletions).cmp(&(a.additions + a.deletions)))
    });
    let total_additions = files.iter().map(|f| f.additions).sum();
    let total_deletions = files.iter().map(|f| f.deletions).sum();
    let changed_recently = files.iter().any(|f| f.changed_since_last_review);

    let mut hasher = Sha256::new();
    hasher.update(spec.seed.as_bytes());
    for file in files.iter().take(8) {
        hasher.update(b"\0");
        hasher.update(file.path.as_bytes());
    }
    let digest = hex(&hasher.finalize());

    ReviewStory {
        id: format!("story:{}", &digest[..10]),
        title: spec.title,
        intent: spec.intent,
        intent_source: spec.source,
        intent_provenance: spec.prov,
        grouping_reason: spec.reason.to_string(),
        commits,
        files,
        total_additions,
        total_deletions,
        changed_since_last_review: changed_recently,
    }
}

pub(crate) fn build_worktree_stories(
    summaries: &BTreeMap<String, ReviewFileSummary>,
) -> Vec<ReviewStory> {
    let mut stories = Vec::new();
    let (staged, unstaged): (Vec<_>, Vec<_>) = summaries
        .values()
        .cloned()
        .partition(|f| f.worktree_state == Some(WorktreeChangeState::Staged));
    if !staged.is_empty() {
        stories.push(make_worktree_bucket(true, staged));
    }
    if !unstaged.is_empty() {
        stories.push(make_worktree_bucket(false, unstaged));
    }
    stories
}

fn make_worktree_bucket(is_staged: bool, files: Vec<ReviewFileSummary>) -> ReviewStory {
    let (seed, kind, intent, reason) = if is_staged {
        (
            "worktree-staged",
            "Staged",
            "Tracked changes staged in the Git index relative to HEAD.",
            "Grouped by index staging state",
        )
    } else {
        (
            "worktree-unstaged",
            "Unstaged",
            "Tracked edits in the working tree not yet staged relative to HEAD.",
            "Grouped by working-tree state",
        )
    };
    let spec = StorySpec {
        seed,
        title: format!("{kind} changes ({} files)", files.len()),
        intent: intent.to_string(),
        source: format!("working tree ({})", kind.to_ascii_lowercase()),
        prov: Provenance::Observed,
        reason,
    };
    new_story(spec, Vec::new(), files)
}

pub(crate) fn build_single_commit_stories(
    repo_root: &Path,
    head_sha: &str,
    commit: &ReviewCommit,
    summaries: &BTreeMap<String, ReviewFileSummary>,
) -> Vec<ReviewStory> {
    let all_files: Vec<ReviewFileSummary> = summaries.values().cloned().collect();
    if all_files.len() <= 4 {
        return vec![commit_story(
            commit,
            commit.subject.clone(),
            "Single commit logical change",
            all_files,
            "",
        )];
    }
    let (code_files, verify_files): (Vec<_>, Vec<_>) =
        all_files.into_iter().partition(|f| !is_verify_file(f));
    if code_files.is_empty() {
        return vec![commit_story(
            commit,
            commit.subject.clone(),
            "Test and configuration commit",
            verify_files,
            "-v",
        )];
    }
    let mut stories = Vec::new();
    for (idx, cluster) in cluster_coupled_files(repo_root, head_sha, &code_files)
        .into_iter()
        .enumerate()
    {
        let title = if idx == 0 {
            commit.subject.clone()
        } else {
            format!("{} (related change {})", commit.subject, idx + 1)
        };
        let reason = if cluster.len() > 1 {
            "Coupled by shared imports/references across files"
        } else {
            "Independent file changed in commit"
        };
        stories.push(commit_story(
            commit,
            title,
            reason,
            cluster,
            &format!("-c{idx}"),
        ));
    }
    if !verify_files.is_empty() {
        let title = format!("Tests & config ({} files)", verify_files.len());
        let intent = extract_verification_bullet(&commit.body).unwrap_or_else(|| {
            format!(
                "Tests and tooling configuration accompanying {}",
                commit.short_sha
            )
        });
        let seed = format!("commit-{}-verify", commit.short_sha);
        let spec = StorySpec {
            seed: &seed,
            title,
            intent,
            source: format!("commit {}", commit.short_sha),
            prov: Provenance::Declared,
            reason: "Grouped test suites and test-runner configuration",
        };
        stories.push(new_story(spec, vec![commit.clone()], verify_files));
    }
    stories
}

fn commit_story(
    commit: &ReviewCommit,
    title: String,
    reason: &str,
    files: Vec<ReviewFileSummary>,
    suffix: &str,
) -> ReviewStory {
    let seed = format!("commit-{}{suffix}", commit.short_sha);
    let spec = StorySpec {
        seed: &seed,
        title,
        intent: format_commit_intent(commit),
        source: format!("commit {}", commit.short_sha),
        prov: Provenance::Declared,
        reason,
    };
    new_story(spec, vec![commit.clone()], files)
}

fn is_verify_file(file: &ReviewFileSummary) -> bool {
    let lower = file.path.to_ascii_lowercase();
    file.is_test
        || lower.ends_with("bunfig.toml")
        || lower.contains("playwright.config")
        || lower.contains("vitest.config")
        || lower.contains("jest.config")
}

pub(crate) fn cluster_coupled_files(
    repo_root: &Path,
    head_sha: &str,
    files: &[ReviewFileSummary],
) -> Vec<Vec<ReviewFileSummary>> {
    if files.len() <= 1 {
        return vec![files.to_vec()];
    }
    let stems: Vec<String> = files.iter().map(|f| file_stem_lower(&f.path)).collect();
    let contents: Vec<String> = files
        .iter()
        .map(|f| {
            read_file_at_rev(repo_root, head_sha, &f.path)
                .unwrap_or_default()
                .to_ascii_lowercase()
        })
        .collect();
    let mut parent: Vec<usize> = (0..files.len()).collect();
    for i in 0..files.len() {
        for j in (i + 1)..files.len() {
            if !files_are_coupled(&stems[i], &contents[i], &stems[j], &contents[j]) {
                continue;
            }
            let ra = find_root(&mut parent, i);
            let rb = find_root(&mut parent, j);
            if ra != rb {
                parent[rb] = ra;
            }
        }
    }
    let mut groups: BTreeMap<usize, Vec<ReviewFileSummary>> = BTreeMap::new();
    for (idx, file) in files.iter().enumerate() {
        groups
            .entry(find_root(&mut parent, idx))
            .or_default()
            .push(file.clone());
    }
    let mut result: Vec<Vec<ReviewFileSummary>> = groups.into_values().collect();
    result.sort_by_key(|a| std::cmp::Reverse(a.len()));
    result
}

fn files_are_coupled(stem_a: &str, body_a: &str, stem_b: &str, body_b: &str) -> bool {
    if (stem_b.len() >= 4 && body_a.contains(stem_b))
        || (stem_a.len() >= 4 && body_b.contains(stem_a))
    {
        return true;
    }
    let a_tokens: BTreeSet<&str> = stem_a.split(['-', '_']).filter(|t| t.len() >= 4).collect();
    stem_b
        .split(['-', '_'])
        .filter(|t| t.len() >= 4)
        .any(|t| a_tokens.contains(t))
}

fn find_root(parent: &mut [usize], mut x: usize) -> usize {
    while parent[x] != x {
        parent[x] = parent[parent[x]];
        x = parent[x];
    }
    x
}

fn file_stem_lower(path: &str) -> String {
    Path::new(path)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
}

pub(crate) fn build_per_commit_stories(
    commits: &[ReviewCommit],
    summaries: &BTreeMap<String, ReviewFileSummary>,
) -> Vec<ReviewStory> {
    let mut owner_by_file: BTreeMap<&str, usize> = BTreeMap::new();
    for (idx, commit) in commits.iter().enumerate() {
        for path in &commit.files {
            if summaries.contains_key(path) {
                owner_by_file.insert(path.as_str(), idx);
            }
        }
    }
    let mut files_by_commit: BTreeMap<usize, Vec<ReviewFileSummary>> = BTreeMap::new();
    let mut unclaimed = Vec::new();
    for (path, summary) in summaries {
        match owner_by_file.get(path.as_str()) {
            Some(&idx) => files_by_commit.entry(idx).or_default().push(summary.clone()),
            None => unclaimed.push(summary.clone()),
        }
    }
    let mut stories = Vec::new();
    for (idx, commit) in commits.iter().enumerate().rev() {
        if let Some(files) = files_by_commit.remove(&idx) {
            stories.push(commit_story(
                commit,
                commit.subject.clone(),
                "Commit-scoped logical change",
                files,
                "",
            ));
        }
    }
    if !unclaimed.is_empty() {
        stories.push(unclaimed_story("unmatched-net-files", unclaimed));
    }
    stories
}

struct TopicBucket {
    label: String,
    commits: Vec<ReviewCommit>,
    file_paths: BTreeSet<String>,
}

pub(crate) fn build_topic_grouped_stories(
    commits: &[ReviewCommit],
    summaries: &BTreeMap<String, ReviewFileSummary>,
) -> Vec<ReviewStory> {
    let (buckets, file_owner) = collect_topic_buckets(commits, summaries);

    let mut stories: Vec<ReviewStory> = buckets
        .into_iter()
        .filter(|(_, b)| !b.file_paths.is_empty())
        .map(|(key, b)| build_topic_story(&key, b, summaries))
        .collect();

    stories.sort_by(|a, b| {
        let a_ts = a.commits.iter().map(|c| c.timestamp).max().unwrap_or(0);
        let b_ts = b.commits.iter().map(|c| c.timestamp).max().unwrap_or(0);
        b_ts.cmp(&a_ts).then_with(|| b.files.len().cmp(&a.files.len()))
    });

    let unclaimed: Vec<_> = summaries
        .iter()
        .filter(|(p, _)| !file_owner.contains_key(*p))
        .map(|(_, s)| s.clone())
        .collect();

    if !unclaimed.is_empty() {
        stories.push(unclaimed_story("topic-remaining", unclaimed));
    }

    stories
}

fn collect_topic_buckets(
    commits: &[ReviewCommit],
    summaries: &BTreeMap<String, ReviewFileSummary>,
) -> (BTreeMap<String, TopicBucket>, BTreeMap<String, String>) {
    let mut buckets: BTreeMap<String, TopicBucket> = BTreeMap::new();
    let mut file_owner: BTreeMap<String, String> = BTreeMap::new();
    for commit in commits {
        let (key, label) = extract_commit_topic(&commit.subject);
        let bucket = buckets.entry(key.clone()).or_insert_with(|| TopicBucket {
            label,
            commits: Vec::new(),
            file_paths: BTreeSet::new(),
        });
        bucket.commits.push(commit.clone());
        for path in &commit.files {
            if summaries.contains_key(path) {
                file_owner.insert(path.clone(), key.clone());
            }
        }
    }
    for (path, key) in &file_owner {
        if let Some(bucket) = buckets.get_mut(key) {
            bucket.file_paths.insert(path.clone());
        }
    }
    (buckets, file_owner)
}

fn unclaimed_story(seed: &str, files: Vec<ReviewFileSummary>) -> ReviewStory {
    let count = files.len();
    let spec = StorySpec {
        seed,
        title: format!("Remaining changed files ({count})"),
        intent: "Files in the net diff outside the bounded commit log window.".to_string(),
        source: "git diff".to_string(),
        prov: Provenance::Resolved,
        reason: "Guarantees every changed file remains reachable",
    };
    new_story(spec, Vec::new(), files)
}

fn build_topic_story(
    key: &str,
    bucket: TopicBucket,
    summaries: &BTreeMap<String, ReviewFileSummary>,
) -> ReviewStory {
    let files: Vec<ReviewFileSummary> = bucket
        .file_paths
        .iter()
        .filter_map(|p| summaries.get(p).cloned())
        .collect();
    let newest = bucket
        .commits
        .last()
        .map_or(bucket.label.as_str(), |c| c.subject.as_str());
    let title = if bucket.commits.len() == 1 {
        newest.to_string()
    } else {
        format!("{}: {}", bucket.label, strip_conventional_prefix(newest))
    };
    let intent = bucket
        .commits
        .iter()
        .rev()
        .take(4)
        .map(|c| format!("• {} ({})", c.subject, c.short_sha))
        .collect::<Vec<_>>()
        .join("\n");
    let source = format!("{} commits ({})", bucket.commits.len(), bucket.label);
    let seed = format!("topic-{key}");
    let spec = StorySpec {
        seed: &seed,
        title,
        intent,
        source,
        prov: Provenance::Declared,
        reason: "Grouped by commit intent topic across large branch",
    };
    new_story(spec, bucket.commits.into_iter().rev().collect(), files)
}

fn extract_commit_topic(subject: &str) -> (String, String) {
    if let Some(open) = subject.find('(')
        && let Some(close) = subject[open..].find("):")
        && open <= 12
    {
        let scope = subject[open + 1..open + close].trim();
        if !scope.is_empty() {
            let primary = scope.split(',').next().unwrap_or(scope).trim();
            return (slugify(primary), primary.to_string());
        }
    }
    let words: Vec<&str> = strip_conventional_prefix(subject)
        .split_whitespace()
        .filter(|w| {
            w.len() >= 3
                && !matches!(
                    w.to_ascii_lowercase().as_str(),
                    "add" | "fix" | "update" | "the" | "for" | "and" | "with" | "from" | "use"
                )
        })
        .take(2)
        .collect();
    if words.is_empty() {
        return ("general".to_string(), "General changes".to_string());
    }
    let label = words.join(" ");
    (slugify(&label), label)
}

fn strip_conventional_prefix(subject: &str) -> &str {
    subject
        .split_once(": ")
        .map_or(subject.trim(), |(_, rest)| rest.trim())
}

fn format_commit_intent(commit: &ReviewCommit) -> String {
    if commit.body.trim().is_empty() {
        return commit.subject.clone();
    }
    let body_preview = commit.body.lines().take(8).collect::<Vec<_>>().join("\n");
    format!("{}\n\n{}", commit.subject, body_preview)
}

fn extract_verification_bullet(body: &str) -> Option<String> {
    body.lines()
        .map(str::trim)
        .find(|line| {
            let l = line.to_ascii_lowercase();
            l.contains("test")
                || l.contains("e2e")
                || l.contains("playwright")
                || l.contains("bunfig")
        })
        .map(str::to_string)
}

fn slugify(raw: &str) -> String {
    raw.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect::<String>()
        .trim_matches('-')
        .to_string()
}
