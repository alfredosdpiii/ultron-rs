use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use proc_shim::command::Command;

use ultron_hash::{Sha256, hex};

use crate::model::Error;
use crate::review::types::{
    DiffHunk, DiffLine, DiffLineKind, ReviewAvailability, ReviewCommit, ReviewRefOption,
    ReviewScopeKind, ReviewScopeOption, ReviewScopeRequest, ReviewScopeResolved,
    WorktreeChangeState,
};

const MAX_COMMITS_FETCHED: usize = 300;
const MAX_DIFF_LINES_PER_FILE: usize = 1200;
const MAX_REF_OPTIONS: usize = 80;
const GIT_REV_PARSE: &str = "rev-parse";

/// Raw changed file entry from `git diff --numstat` + `--name-status`.
#[derive(Clone, Debug)]
pub struct RawChangedFile {
    pub path: String,
    pub old_path: Option<String>,
    pub status: String,
    pub additions: usize,
    pub deletions: usize,
    pub is_binary: bool,
    pub worktree_state: Option<WorktreeChangeState>,
}

/// Output of resolving a review scope against a repository.
#[derive(Clone, Debug)]
pub struct ResolvedGitScope {
    pub availability: ReviewAvailability,
    pub unavailable_reason: Option<String>,
    pub hint: Option<String>,
    pub scope: ReviewScopeResolved,
    pub available_scopes: Vec<ReviewScopeOption>,
    pub available_refs: Vec<ReviewRefOption>,
    pub commits: Vec<ReviewCommit>,
    pub total_commit_count: usize,
    pub changed_files: Vec<RawChangedFile>,
}

#[derive(Clone, Copy, Default)]
struct WorktreeCounts {
    staged: usize,
    unstaged: usize,
    untracked: usize,
}

struct RepoGitMeta {
    head_sha: String,
    current_branch: Option<String>,
    default_base_ref: Option<String>,
    merge_base: Option<String>,
    parent_sha: Option<String>,
    wt_counts: WorktreeCounts,
    available_refs: Vec<ReviewRefOption>,
    available_scopes: Vec<ReviewScopeOption>,
}

struct RangeDescriptor<'a> {
    kind: ReviewScopeKind,
    label: String,
    base_ref: &'a str,
    head_ref: &'a str,
    base_sha: &'a str,
    head_sha: &'a str,
}

/// Runs a read-only git command in `repo_root` and returns trimmed stdout if it succeeded.
pub fn git_stdout(repo_root: &Path, args: &[&str]) -> Option<String> {
    let output = Command::new("git")
        .args(args)
        .current_dir(repo_root)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    String::from_utf8(output.stdout)
        .ok()
        .map(|s| s.trim_end().to_string())
}

/// Runs a read-only git command and returns raw stdout without trimming leading spaces.
pub fn git_stdout_raw(repo_root: &Path, args: &[&str]) -> Option<String> {
    let output = Command::new("git")
        .args(args)
        .current_dir(repo_root)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    String::from_utf8(output.stdout).ok()
}

/// Stable identity for a checkout: its display name plus a hash of the canonical path and root commit,
/// so two repositories that share a basename never share review progress.
pub fn repo_identity(repo_root: &Path) -> String {
    let name = repo_root
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("repo");
    let canonical = std::fs::canonicalize(repo_root).unwrap_or_else(|_| repo_root.to_path_buf());
    let root_commit =
        git_stdout(repo_root, &["rev-list", "--max-parents=0", "HEAD"]).unwrap_or_default();
    let mut hasher = Sha256::new();
    hasher.update(canonical.to_string_lossy().as_bytes());
    hasher.update(b"\0");
    hasher.update(root_commit.as_bytes());
    let digest = hex(&hasher.finalize());
    format!("{name}@{}", &digest[..12])
}

/// Hashes the tracked working-tree revision: each changed path with its staging state and current bytes.
pub fn working_tree_fingerprint(repo_root: &Path, changed_files: &[RawChangedFile]) -> String {
    let mut files: Vec<&RawChangedFile> = changed_files.iter().collect();
    files.sort_by(|a, b| a.path.cmp(&b.path));
    let mut hasher = Sha256::new();
    for file in files {
        hasher.update(file.path.as_bytes());
        hasher.update(format!("\0{}\0{:?}\0", file.status, file.worktree_state).as_bytes());
        let contents = std::fs::read(repo_root.join(&file.path)).unwrap_or_default();
        hasher.update(&contents);
        hasher.update(b"\n");
    }
    hex(&hasher.finalize())[..16].to_string()
}

pub fn short_sha(full: &str) -> String {
    full.chars().take(7).collect()
}

/// Discovers the default base branch ref, preferring `refs/remotes/origin/HEAD`.
pub fn discover_default_base_ref(repo_root: &Path) -> Option<String> {
    if let Some(sym) =
        git_stdout(repo_root, &["symbolic-ref", "--quiet", "refs/remotes/origin/HEAD"])
    {
        let candidate = sym.trim().strip_prefix("refs/remotes/").unwrap_or(sym.trim());
        if verify_rev(repo_root, candidate).is_some() {
            return Some(candidate.to_string());
        }
    }
    for candidate in ["origin/main", "origin/master", "main", "master"] {
        if verify_rev(repo_root, candidate).is_some() {
            return Some(candidate.to_string());
        }
    }
    None
}

pub fn verify_rev(repo_root: &Path, rev: &str) -> Option<String> {
    let trimmed = rev.trim();
    if trimmed.is_empty() || trimmed.starts_with('-') || trimmed.contains('\0') {
        return None;
    }
    git_stdout(
        repo_root,
        &[
            GIT_REV_PARSE,
            "--verify",
            "--quiet",
            &format!("{trimmed}^{{commit}}"),
        ],
    )
}

/// Resolves the requested (or automatically defaulted) review scope and its changed files.
pub fn resolve_git_scope(repo_root: &Path, request: &ReviewScopeRequest) -> ResolvedGitScope {
    let fallback_kind = request.kind.unwrap_or(ReviewScopeKind::Branch);
    if git_stdout(repo_root, &[GIT_REV_PARSE, "--is-inside-work-tree"]).as_deref() != Some("true") {
        return unavailable_scope(
            fallback_kind,
            "Directory is not a Git repository",
            Some(
                "Open a Git repository to review branch, commit, or working-tree changes."
                    .to_string(),
            ),
            Vec::new(),
            Vec::new(),
        );
    }
    let Some(meta) = collect_repo_git_meta(repo_root) else {
        return unavailable_scope(
            fallback_kind,
            "Repository has no commits yet (unborn HEAD)",
            Some("Create an initial commit to enable revision-based review.".to_string()),
            Vec::new(),
            Vec::new(),
        );
    };
    let chosen_kind = request
        .kind
        .unwrap_or_else(|| pick_default_scope_kind(&meta));
    resolve_chosen_scope(repo_root, meta, chosen_kind, request)
}

fn collect_repo_git_meta(repo_root: &Path) -> Option<RepoGitMeta> {
    let head_sha = verify_rev(repo_root, "HEAD")?;
    let default_base_ref = discover_default_base_ref(repo_root);
    let merge_base = default_base_ref
        .as_deref()
        .and_then(|base_ref| git_stdout(repo_root, &["merge-base", base_ref, "HEAD"]));
    let parent_sha = verify_rev(repo_root, "HEAD~1");
    let wt_counts = inspect_worktree_counts(repo_root);
    let available_refs = list_available_refs(repo_root);
    let mut meta = RepoGitMeta {
        head_sha,
        current_branch: git_stdout(repo_root, &[GIT_REV_PARSE, "--abbrev-ref", "HEAD"]),
        default_base_ref,
        merge_base,
        parent_sha,
        wt_counts,
        available_refs,
        available_scopes: Vec::new(),
    };
    meta.available_scopes = build_scope_options(&meta);
    Some(meta)
}

fn pick_default_scope_kind(meta: &RepoGitMeta) -> ReviewScopeKind {
    if meta.merge_base.as_deref().is_some_and(|mb| mb != meta.head_sha) {
        return ReviewScopeKind::Branch;
    }
    if meta.wt_counts.staged > 0 || meta.wt_counts.unstaged > 0 {
        return ReviewScopeKind::WorkingTree;
    }
    if meta.parent_sha.is_some() {
        return ReviewScopeKind::Latest;
    }
    ReviewScopeKind::Branch
}

fn resolve_chosen_scope(
    repo_root: &Path,
    meta: RepoGitMeta,
    kind: ReviewScopeKind,
    request: &ReviewScopeRequest,
) -> ResolvedGitScope {
    match kind {
        ReviewScopeKind::Branch => resolve_branch_scope(repo_root, meta),
        ReviewScopeKind::Latest => resolve_latest_scope(repo_root, meta),
        ReviewScopeKind::WorkingTree => resolve_working_tree_scope(repo_root, meta),
        ReviewScopeKind::LocalRef => resolve_local_ref_scope(repo_root, meta, request),
        ReviewScopeKind::Custom => resolve_custom_scope(repo_root, meta, request),
    }
}

fn resolve_branch_scope(repo_root: &Path, meta: RepoGitMeta) -> ResolvedGitScope {
    let Some(base_ref) = meta.default_base_ref.clone() else {
        return unavailable_scope(
            ReviewScopeKind::Branch,
            "No base branch found (origin/HEAD, origin/main, or main missing)",
            Some(
                "Choose Latest commit, Working tree, or Custom range in the scope selector."
                    .to_string(),
            ),
            meta.available_scopes,
            meta.available_refs,
        );
    };
    let Some(base_sha) = meta.merge_base.clone() else {
        return unavailable_scope(
            ReviewScopeKind::Branch,
            &format!("Could not compute merge-base between {base_ref} and HEAD"),
            Some(
                "Branches may have unrelated histories; try Custom range or Latest commit."
                    .to_string(),
            ),
            meta.available_scopes,
            meta.available_refs,
        );
    };
    let head_sha = meta.head_sha.clone();
    let desc = RangeDescriptor {
        kind: ReviewScopeKind::Branch,
        label: format!("Branch vs {base_ref}"),
        base_ref: &base_ref,
        head_ref: "HEAD",
        base_sha: &base_sha,
        head_sha: &head_sha,
    };
    finalize_revision_range(repo_root, meta, desc)
}

fn resolve_latest_scope(repo_root: &Path, meta: RepoGitMeta) -> ResolvedGitScope {
    let Some(parent) = meta.parent_sha.clone() else {
        return unavailable_scope(
            ReviewScopeKind::Latest,
            "HEAD has no parent commit (initial commit only)",
            Some("Switch to Working tree after making edits, or add a second commit.".to_string()),
            meta.available_scopes,
            meta.available_refs,
        );
    };
    let head_sha = meta.head_sha.clone();
    let desc = RangeDescriptor {
        kind: ReviewScopeKind::Latest,
        label: "Latest commit (HEAD~1..HEAD)".to_string(),
        base_ref: "HEAD~1",
        head_ref: "HEAD",
        base_sha: &parent,
        head_sha: &head_sha,
    };
    finalize_revision_range(repo_root, meta, desc)
}

fn resolve_working_tree_scope(repo_root: &Path, meta: RepoGitMeta) -> ResolvedGitScope {
    let changed_files = list_worktree_changed_files(repo_root);
    let availability = if changed_files.is_empty() {
        ReviewAvailability::Empty
    } else {
        ReviewAvailability::Available
    };
    let hint = changed_files.is_empty().then(|| {
        "Working tree has no tracked staged or unstaged edits; switch to Branch or Latest commit."
            .to_string()
    });
    let scope = ReviewScopeResolved {
        kind: ReviewScopeKind::WorkingTree,
        label: "Working tree (HEAD vs tracked changes)".to_string(),
        base_ref: "HEAD".to_string(),
        head_ref: "WORKING_TREE".to_string(),
        resolved_base_sha: Some(meta.head_sha.clone()),
        resolved_head_sha: Some("WORKING_TREE".to_string()),
        short_base_sha: Some(short_sha(&meta.head_sha)),
        short_head_sha: Some("worktree".to_string()),
        default_base_ref: meta.default_base_ref,
        current_branch: meta.current_branch,
        untracked_file_count: meta.wt_counts.untracked,
        staged_file_count: meta.wt_counts.staged,
        unstaged_file_count: meta.wt_counts.unstaged,
    };
    ResolvedGitScope {
        availability,
        unavailable_reason: None,
        hint,
        scope,
        available_scopes: meta.available_scopes,
        available_refs: meta.available_refs,
        commits: Vec::new(),
        total_commit_count: 0,
        changed_files,
    }
}

fn resolve_local_ref_scope(
    repo_root: &Path,
    meta: RepoGitMeta,
    request: &ReviewScopeRequest,
) -> ResolvedGitScope {
    let head_ref = non_empty_opt(request.head_rev.as_deref()).unwrap_or("HEAD");
    let Some(head_sha) = verify_rev(repo_root, head_ref) else {
        return unavailable_scope(
            ReviewScopeKind::LocalRef,
            &format!("Local ref `{head_ref}` could not be resolved"),
            Some(
                "Pick a local branch, remote ref, or refs/pull/* ref from the selector."
                    .to_string(),
            ),
            meta.available_scopes,
            meta.available_refs,
        );
    };
    let base_ref = non_empty_opt(request.base_rev.as_deref())
        .or(meta.default_base_ref.as_deref())
        .unwrap_or("HEAD~1")
        .to_string();
    let base_sha = git_stdout(repo_root, &["merge-base", &base_ref, &head_sha])
        .or_else(|| verify_rev(repo_root, &base_ref));
    let Some(resolved_base) = base_sha else {
        return unavailable_scope(
            ReviewScopeKind::LocalRef,
            &format!("Base ref `{base_ref}` could not be resolved"),
            Some("Provide a valid local base ref or SHA.".to_string()),
            meta.available_scopes,
            meta.available_refs,
        );
    };
    let desc = RangeDescriptor {
        kind: ReviewScopeKind::LocalRef,
        label: format!("Ref {head_ref} vs {base_ref}"),
        base_ref: &base_ref,
        head_ref,
        base_sha: &resolved_base,
        head_sha: &head_sha,
    };
    finalize_revision_range(repo_root, meta, desc)
}

fn resolve_custom_scope(
    repo_root: &Path,
    meta: RepoGitMeta,
    request: &ReviewScopeRequest,
) -> ResolvedGitScope {
    let base_ref = non_empty_opt(request.base_rev.as_deref())
        .or(meta.default_base_ref.as_deref())
        .unwrap_or("HEAD~1")
        .to_string();
    let head_ref = non_empty_opt(request.head_rev.as_deref()).unwrap_or("HEAD");
    let Some(base_sha) = verify_rev(repo_root, &base_ref) else {
        return unavailable_scope(
            ReviewScopeKind::Custom,
            &format!("Base revision `{base_ref}` is not a valid commit"),
            Some("Enter a valid commit SHA, tag, or branch ref for Base.".to_string()),
            meta.available_scopes,
            meta.available_refs,
        );
    };
    let Some(head_sha) = verify_rev(repo_root, head_ref) else {
        return unavailable_scope(
            ReviewScopeKind::Custom,
            &format!("Head revision `{head_ref}` is not a valid commit"),
            Some("Enter a valid commit SHA, tag, or branch ref for Head.".to_string()),
            meta.available_scopes,
            meta.available_refs,
        );
    };
    let desc = RangeDescriptor {
        kind: ReviewScopeKind::Custom,
        label: format!("Custom {base_ref}..{head_ref}"),
        base_ref: &base_ref,
        head_ref,
        base_sha: &base_sha,
        head_sha: &head_sha,
    };
    finalize_revision_range(repo_root, meta, desc)
}

fn non_empty_opt(raw: Option<&str>) -> Option<&str> {
    raw.map(str::trim).filter(|s| !s.is_empty())
}

fn finalize_revision_range(
    repo_root: &Path,
    meta: RepoGitMeta,
    desc: RangeDescriptor<'_>,
) -> ResolvedGitScope {
    let changed_files = list_revision_changed_files(repo_root, desc.base_sha, desc.head_sha);
    let (commits, total_commit_count) = list_range_commits(repo_root, desc.base_sha, desc.head_sha);
    let is_empty = changed_files.is_empty() && commits.is_empty();
    let scope = ReviewScopeResolved {
        kind: desc.kind,
        label: desc.label,
        base_ref: desc.base_ref.to_string(),
        head_ref: desc.head_ref.to_string(),
        resolved_base_sha: Some(desc.base_sha.to_string()),
        resolved_head_sha: Some(desc.head_sha.to_string()),
        short_base_sha: Some(short_sha(desc.base_sha)),
        short_head_sha: Some(short_sha(desc.head_sha)),
        default_base_ref: meta.default_base_ref,
        current_branch: meta.current_branch,
        untracked_file_count: meta.wt_counts.untracked,
        staged_file_count: meta.wt_counts.staged,
        unstaged_file_count: meta.wt_counts.unstaged,
    };
    ResolvedGitScope {
        availability: if is_empty {
            ReviewAvailability::Empty
        } else {
            ReviewAvailability::Available
        },
        unavailable_reason: None,
        hint: is_empty.then(|| {
            "No changes between resolved base and head; try Latest commit or Working tree."
                .to_string()
        }),
        scope,
        available_scopes: meta.available_scopes,
        available_refs: meta.available_refs,
        commits,
        total_commit_count,
        changed_files,
    }
}

fn unavailable_scope(
    kind: ReviewScopeKind,
    reason: &str,
    hint: Option<String>,
    available_scopes: Vec<ReviewScopeOption>,
    available_refs: Vec<ReviewRefOption>,
) -> ResolvedGitScope {
    ResolvedGitScope {
        availability: ReviewAvailability::Unavailable,
        unavailable_reason: Some(reason.to_string()),
        hint,
        scope: ReviewScopeResolved {
            kind,
            label: format!("{} (unavailable)", kind.as_str()),
            base_ref: String::new(),
            head_ref: String::new(),
            resolved_base_sha: None,
            resolved_head_sha: None,
            short_base_sha: None,
            short_head_sha: None,
            default_base_ref: None,
            current_branch: None,
            untracked_file_count: 0,
            staged_file_count: 0,
            unstaged_file_count: 0,
        },
        available_scopes,
        available_refs,
        commits: Vec::new(),
        total_commit_count: 0,
        changed_files: Vec::new(),
    }
}

fn build_scope_options(meta: &RepoGitMeta) -> Vec<ReviewScopeOption> {
    vec![
        branch_scope_option(meta),
        latest_scope_option(meta),
        worktree_scope_option(&meta.wt_counts),
        local_ref_scope_option(meta),
        custom_scope_option(meta.default_base_ref.as_deref()),
    ]
}

fn branch_scope_option(meta: &RepoGitMeta) -> ReviewScopeOption {
    let detail = match (meta.default_base_ref.as_deref(), meta.merge_base.as_deref()) {
        (Some(base), Some(mb)) if mb == meta.head_sha => {
            format!("0 commits ahead of {base} ({})", short_sha(mb))
        }
        (Some(base), Some(mb)) => format!(
            "{}..{} (merge-base of {base})",
            short_sha(mb),
            short_sha(&meta.head_sha)
        ),
        _ => "No default base branch detected".to_string(),
    };
    ReviewScopeOption {
        kind: ReviewScopeKind::Branch,
        label: match meta.default_base_ref.as_deref() {
            Some(base) => format!("Branch vs {base}"),
            None => "Branch vs base".to_string(),
        },
        detail,
        available: meta.merge_base.is_some(),
        base_ref: meta.default_base_ref.clone(),
        head_ref: Some("HEAD".to_string()),
    }
}

fn latest_scope_option(meta: &RepoGitMeta) -> ReviewScopeOption {
    let detail = match meta.parent_sha.as_deref() {
        Some(parent) => format!("{}..{}", short_sha(parent), short_sha(&meta.head_sha)),
        None => "Initial commit only".to_string(),
    };
    ReviewScopeOption {
        kind: ReviewScopeKind::Latest,
        label: "Latest commit".to_string(),
        detail,
        available: meta.parent_sha.is_some(),
        base_ref: Some("HEAD~1".to_string()),
        head_ref: Some("HEAD".to_string()),
    }
}

fn worktree_scope_option(wt: &WorktreeCounts) -> ReviewScopeOption {
    let detail = if wt.staged + wt.unstaged > 0 {
        format!("{} staged · {} unstaged", wt.staged, wt.unstaged)
    } else if wt.untracked > 0 {
        format!("Clean tracked tree ({} untracked ignored)", wt.untracked)
    } else {
        "Clean tracked working tree".to_string()
    };
    ReviewScopeOption {
        kind: ReviewScopeKind::WorkingTree,
        label: "Working tree".to_string(),
        detail,
        available: true,
        base_ref: Some("HEAD".to_string()),
        head_ref: Some("WORKING_TREE".to_string()),
    }
}

fn local_ref_scope_option(meta: &RepoGitMeta) -> ReviewScopeOption {
    let pr_count = meta
        .available_refs
        .iter()
        .filter(|r| r.category == "pr")
        .count();
    let detail = if pr_count > 0 {
        format!(
            "{pr_count} local PR refs · {} total refs",
            meta.available_refs.len()
        )
    } else {
        format!("{} local/remote refs", meta.available_refs.len())
    };
    ReviewScopeOption {
        kind: ReviewScopeKind::LocalRef,
        label: "PR / Local ref".to_string(),
        detail,
        available: !meta.available_refs.is_empty(),
        base_ref: meta.default_base_ref.clone(),
        head_ref: meta.available_refs.first().map(|r| r.ref_name.clone()),
    }
}

fn custom_scope_option(default_base_ref: Option<&str>) -> ReviewScopeOption {
    ReviewScopeOption {
        kind: ReviewScopeKind::Custom,
        label: "Custom range".to_string(),
        detail: "Explicit base..head refs or SHAs".to_string(),
        available: true,
        base_ref: default_base_ref
            .map(str::to_string)
            .or_else(|| Some("HEAD~1".to_string())),
        head_ref: Some("HEAD".to_string()),
    }
}

fn inspect_worktree_counts(repo_root: &Path) -> WorktreeCounts {
    let Some(raw) = git_stdout_raw(repo_root, &["status", "--porcelain=v1"]) else {
        return WorktreeCounts::default();
    };
    let mut counts = WorktreeCounts::default();
    for line in raw.lines() {
        let bytes = line.as_bytes();
        if bytes.len() < 3 {
            continue;
        }
        if bytes[0] == b'?' && bytes[1] == b'?' {
            counts.untracked += 1;
            continue;
        }
        if bytes[0] != b' ' {
            counts.staged += 1;
        }
        if bytes[1] != b' ' {
            counts.unstaged += 1;
        }
    }
    counts
}

fn list_available_refs(repo_root: &Path) -> Vec<ReviewRefOption> {
    let Some(raw) = git_stdout(
        repo_root,
        &[
            "for-each-ref",
            "--sort=-committerdate",
            "--format=%(refname:short)\t%(refname)\t%(objectname:short)",
            "refs/pull",
            "refs/heads",
            "refs/remotes",
        ],
    ) else {
        return Vec::new();
    };
    raw.lines()
        .filter_map(parse_ref_option_line)
        .take(MAX_REF_OPTIONS)
        .collect()
}

fn parse_ref_option_line(line: &str) -> Option<ReviewRefOption> {
    let mut parts = line.split('\t');
    let short_name = parts.next()?;
    let ref_name = parts.next()?;
    let sha = parts.next()?;
    if ref_name.ends_with("/HEAD") {
        return None;
    }
    let category = if ref_name.starts_with("refs/pull/") {
        "pr"
    } else if ref_name.starts_with("refs/heads/") {
        "branch"
    } else {
        "remote"
    };
    Some(ReviewRefOption {
        short_name: short_name.to_string(),
        ref_name: ref_name.to_string(),
        short_sha: sha.to_string(),
        category: category.to_string(),
    })
}

fn list_range_commits(
    repo_root: &Path,
    base_sha: &str,
    head_sha: &str,
) -> (Vec<ReviewCommit>, usize) {
    let range = format!("{base_sha}..{head_sha}");
    let total = git_stdout(repo_root, &["rev-list", "--count", &range])
        .and_then(|s| s.trim().parse::<usize>().ok())
        .unwrap_or(0);
    if total == 0 {
        return (Vec::new(), 0);
    }
    let limit = format!("-n{MAX_COMMITS_FETCHED}");
    let format = "--format=\x1e%H\x1f%h\x1f%s\x1f%b\x1f%an\x1f%ct\x1f";
    let Some(raw) = git_stdout_raw(
        repo_root,
        &["log", "--reverse", &limit, format, "--name-only", &range],
    ) else {
        return (Vec::new(), total);
    };
    let commits = raw.split('\x1e').filter_map(parse_commit_chunk).collect();
    (commits, total)
}

fn parse_commit_chunk(chunk: &str) -> Option<ReviewCommit> {
    if chunk.trim().is_empty() {
        return None;
    }
    let fields: Vec<&str> = chunk.split('\x1f').collect();
    if fields.len() < 7 {
        return None;
    }
    let files = fields[6]
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_string)
        .collect();
    Some(ReviewCommit {
        sha: fields[0].trim().to_string(),
        short_sha: fields[1].trim().to_string(),
        subject: fields[2].trim().to_string(),
        body: fields[3].trim().to_string(),
        author: fields[4].trim().to_string(),
        timestamp: fields[5].trim().parse::<i64>().unwrap_or(0),
        files,
    })
}

fn list_revision_changed_files(
    repo_root: &Path,
    base_sha: &str,
    head_sha: &str,
) -> Vec<RawChangedFile> {
    let status_raw =
        git_stdout(repo_root, &["diff", "--name-status", "-M", base_sha, head_sha])
            .unwrap_or_default();
    let numstat_raw =
        git_stdout(repo_root, &["diff", "--numstat", "-M", base_sha, head_sha]).unwrap_or_default();
    merge_diff_lists(&status_raw, &numstat_raw, None)
}

fn list_worktree_changed_files(repo_root: &Path) -> Vec<RawChangedFile> {
    let status_raw =
        git_stdout(repo_root, &["diff", "--name-status", "-M", "HEAD"]).unwrap_or_default();
    let numstat_raw =
        git_stdout(repo_root, &["diff", "--numstat", "-M", "HEAD"]).unwrap_or_default();
    let staged_raw =
        git_stdout(repo_root, &["diff", "--cached", "--name-only", "-M"]).unwrap_or_default();
    let unstaged_raw =
        git_stdout(repo_root, &["diff", "--name-only", "-M"]).unwrap_or_default();
    let staged: BTreeSet<&str> = staged_raw.lines().filter(|l| !l.is_empty()).collect();
    let unstaged: BTreeSet<&str> = unstaged_raw.lines().filter(|l| !l.is_empty()).collect();
    merge_diff_lists(&status_raw, &numstat_raw, Some((&staged, &unstaged)))
}

fn parse_name_status_map(status_raw: &str) -> BTreeMap<String, (String, Option<String>)> {
    let mut statuses = BTreeMap::new();
    for line in status_raw.lines().filter(|l| !l.trim().is_empty()) {
        let cols: Vec<&str> = line.split('\t').collect();
        if cols.len() < 2 {
            continue;
        }
        let code = cols[0].chars().next().unwrap_or('M').to_string();
        if (code == "R" || code == "C") && cols.len() >= 3 {
            statuses.insert(cols[2].to_string(), (code, Some(cols[1].to_string())));
        } else {
            statuses.insert(cols[1].to_string(), (code, None));
        }
    }
    statuses
}

fn parse_numstat_map(numstat_raw: &str) -> BTreeMap<String, (usize, usize, bool)> {
    let mut counts = BTreeMap::new();
    for line in numstat_raw.lines().filter(|l| !l.trim().is_empty()) {
        let cols: Vec<&str> = line.split('\t').collect();
        if cols.len() < 3 {
            continue;
        }
        let is_binary = cols[0] == "-" || cols[1] == "-";
        let additions = cols[0].parse::<usize>().unwrap_or(0);
        let deletions = cols[1].parse::<usize>().unwrap_or(0);
        counts.insert(
            resolve_numstat_path(cols[2]),
            (additions, deletions, is_binary),
        );
    }
    counts
}

fn worktree_change_state(
    path: &str,
    wt_sets: Option<(&BTreeSet<&str>, &BTreeSet<&str>)>,
) -> Option<WorktreeChangeState> {
    let (staged, unstaged) = wt_sets?;
    let state = match (staged.contains(path), unstaged.contains(path)) {
        (true, true) => WorktreeChangeState::StagedAndUnstaged,
        (true, false) => WorktreeChangeState::Staged,
        _ => WorktreeChangeState::Unstaged,
    };
    Some(state)
}

fn merge_diff_lists(
    status_raw: &str,
    numstat_raw: &str,
    wt_sets: Option<(&BTreeSet<&str>, &BTreeSet<&str>)>,
) -> Vec<RawChangedFile> {
    let statuses = parse_name_status_map(status_raw);
    let counts = parse_numstat_map(numstat_raw);
    statuses
        .into_iter()
        .map(|(path, (status, old_path))| {
            let (additions, deletions, is_binary) =
                counts.get(&path).copied().unwrap_or((0, 0, false));
            let worktree_state = worktree_change_state(&path, wt_sets);
            RawChangedFile {
                path,
                old_path,
                status,
                additions,
                deletions,
                is_binary,
                worktree_state,
            }
        })
        .collect()
}

fn resolve_numstat_path(raw: &str) -> String {
    if let Some(open) = raw.find('{')
        && let Some(close) = raw[open..].find('}')
    {
        let inner = &raw[open + 1..open + close];
        if let Some((_, new_part)) = inner.split_once(" => ") {
            let prefix = &raw[..open];
            let suffix = &raw[open + close + 1..];
            return format!("{prefix}{new_part}{suffix}").replace("//", "/");
        }
    }
    if let Some((_, rhs)) = raw.split_once(" => ") {
        return rhs.to_string();
    }
    raw.to_string()
}

/// Reads a single changed file's unified diff hunks cleanly with bounded line count.
pub fn read_file_unified_hunks(
    repo_root: &Path,
    base_sha: &str,
    head_sha: &str,
    rel_path: &str,
    old_path: Option<&str>,
) -> (Vec<DiffHunk>, bool) {
    let mut args = vec!["diff", "-U3", "-M", "--no-color"];
    if head_sha == "WORKING_TREE" {
        args.push("HEAD");
    } else {
        args.push(base_sha);
        args.push(head_sha);
    }
    args.push("--");
    if let Some(old) = old_path {
        args.push(old);
    }
    args.push(rel_path);
    match git_stdout_raw(repo_root, &args) {
        Some(raw) => parse_unified_diff_hunks(&raw, MAX_DIFF_LINES_PER_FILE),
        None => (Vec::new(), false),
    }
}

struct HunkParserState {
    hunks: Vec<DiffHunk>,
    current: Option<DiffHunk>,
    old_cursor: i64,
    new_cursor: i64,
    total_lines: usize,
    truncated: bool,
}

impl HunkParserState {
    fn start_hunk(&mut self, line: &str, os: i64, ol: i64, ns: i64, nl: i64) {
        if let Some(prev) = self.current.take() {
            self.hunks.push(prev);
        }
        self.old_cursor = os;
        self.new_cursor = ns;
        self.current = Some(DiffHunk {
            index: self.hunks.len(),
            header: line.to_string(),
            old_start: os,
            old_lines: ol,
            new_start: ns,
            new_lines: nl,
            symbol_names: Vec::new(),
            lines: Vec::new(),
        });
    }

    fn push_body_line(&mut self, line: &str, max_lines: usize) -> bool {
        let Some(hunk) = self.current.as_mut() else {
            return true;
        };
        if line.starts_with("\\ No newline") {
            return true;
        }
        if self.total_lines >= max_lines {
            self.truncated = true;
            return false;
        }
        let (kind, old_line, new_line) = match line.as_bytes().first().copied() {
            Some(b'+') => {
                self.new_cursor += 1;
                (DiffLineKind::Add, None, Some(self.new_cursor - 1))
            }
            Some(b'-') => {
                self.old_cursor += 1;
                (DiffLineKind::Del, Some(self.old_cursor - 1), None)
            }
            Some(b' ') => {
                self.old_cursor += 1;
                self.new_cursor += 1;
                (
                    DiffLineKind::Context,
                    Some(self.old_cursor - 1),
                    Some(self.new_cursor - 1),
                )
            }
            _ => return true,
        };
        hunk.lines.push(DiffLine {
            kind,
            old_line,
            new_line,
            text: line[1..].to_string(),
        });
        self.total_lines += 1;
        true
    }
}

/// Parses standard `git diff -U3` text into structured hunks with exact old/new line numbers.
pub fn parse_unified_diff_hunks(raw: &str, max_lines: usize) -> (Vec<DiffHunk>, bool) {
    let mut parser = HunkParserState {
        hunks: Vec::new(),
        current: None,
        old_cursor: 0,
        new_cursor: 0,
        total_lines: 0,
        truncated: false,
    };
    for line in raw.lines() {
        if let Some((os, ol, ns, nl)) = parse_hunk_header(line) {
            parser.start_hunk(line, os, ol, ns, nl);
            continue;
        }
        if !parser.push_body_line(line, max_lines) {
            break;
        }
    }
    if let Some(last) = parser.current {
        parser.hunks.push(last);
    }
    (parser.hunks, parser.truncated)
}

fn parse_hunk_header(line: &str) -> Option<(i64, i64, i64, i64)> {
    let rest = line.strip_prefix("@@ -")?;
    let (ranges, _) = rest.split_once(" @@")?;
    let (old_part, new_part) = ranges.split_once(" +")?;
    let (os, ol) = parse_hunk_span(old_part)?;
    let (ns, nl) = parse_hunk_span(new_part)?;
    Some((os, ol, ns, nl))
}

fn parse_hunk_span(part: &str) -> Option<(i64, i64)> {
    match part.split_once(',') {
        Some((s, l)) => Some((s.parse().ok()?, l.parse().ok()?)),
        None => Some((part.parse().ok()?, 1)),
    }
}

/// Reads file text at `rev` (or confined working tree when `rev == "WORKING_TREE"`).
pub fn read_file_at_rev(repo_root: &Path, rev: &str, rel_path: &str) -> Option<String> {
    if rel_path.contains('\0')
        || rel_path.starts_with('/')
        || rel_path.split('/').any(|seg| seg == "..")
    {
        return None;
    }
    if rev == "WORKING_TREE" {
        let canon_repo = std::fs::canonicalize(repo_root).ok()?;
        let target = std::fs::canonicalize(repo_root.join(rel_path)).ok()?;
        if !target.starts_with(&canon_repo) {
            return None;
        }
        return std::fs::read_to_string(target).ok();
    }
    let spec = format!("{rev}:{rel_path}");
    git_stdout_raw(repo_root, &["show", &spec])
}

/// Returns the Git blob SHA for `rel_path` at `rev`, or `None` if absent / working tree.
pub fn blob_sha_at_rev(repo_root: &Path, rev: &str, rel_path: &str) -> Option<String> {
    if rev == "WORKING_TREE" || rel_path.contains('\0') {
        return None;
    }
    git_stdout(
        repo_root,
        &[
            GIT_REV_PARSE,
            "--quiet",
            "--verify",
            &format!("{rev}:{rel_path}"),
        ],
    )
}

/// Checks if a file exists in a git tree at `rev`.
pub fn path_exists_in_rev(repo_root: &Path, rev: &str, rel_path: &str) -> bool {
    if rev == "WORKING_TREE" || rev.is_empty() {
        return false;
    }
    git_stdout(repo_root, &["ls-tree", "--name-only", rev, "--", rel_path])
        .is_some_and(|out| !out.trim().is_empty())
}

/// Returns recent commit subjects touching `rel_path` up to `head_rev` for grounded history Q&A.
pub fn file_commit_history(
    repo_root: &Path,
    head_rev: &str,
    rel_path: &str,
    limit: usize,
) -> Vec<(String, String)> {
    let rev = if head_rev == "WORKING_TREE" {
        "HEAD"
    } else {
        head_rev
    };
    let limit_arg = format!("-n{limit}");
    let Some(raw) = git_stdout(
        repo_root,
        &["log", &limit_arg, "--format=%h\t%s", rev, "--", rel_path],
    ) else {
        return Vec::new();
    };
    raw.lines()
        .filter_map(|line| {
            let (sha, subj) = line.split_once('\t')?;
            Some((sha.to_string(), subj.to_string()))
        })
        .collect()
}

/// Validates that `rel_path` is confined and belongs to the resolved diff set.
pub fn validate_diff_path<'a>(
    changed_files: &'a [RawChangedFile],
    rel_path: &str,
) -> Result<&'a RawChangedFile, Error> {
    if rel_path.contains('\0')
        || rel_path.starts_with('/')
        || rel_path.split('/').any(|seg| seg == "..")
    {
        return Err(Error("invalid review file path".to_string()));
    }
    changed_files
        .iter()
        .find(|f| f.path == rel_path)
        .ok_or_else(|| Error(format!("file `{rel_path}` is not part of the active review scope")))
}
