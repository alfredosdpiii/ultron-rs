pub mod analysis;
pub mod contracts;
pub mod evidence;
pub mod git;
pub mod qa;
pub mod stories;
pub mod types;

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::model::Error;
use crate::spec::{ArchitectureSpec, load_spec};
use crate::store::{ReviewProgressWrite, WorkbenchStore, default_db_path};

pub use types::*;

const MAX_INLINE_STORY_FILES: usize = 20;

struct ReviewEnv<'a> {
    repo_root: &'a Path,
    repo_name: String,
    repo_key: String,
    resolved: git::ResolvedGitScope,
    spec: Option<ArchitectureSpec>,
    store: WorkbenchStore,
}

impl<'a> ReviewEnv<'a> {
    fn open(
        repo_root: &'a Path,
        agent_dir: &Path,
        request: &ReviewScopeRequest,
    ) -> Result<Self, Error> {
        Ok(Self {
            repo_root,
            repo_name: repo_name_for(repo_root),
            repo_key: git::repo_identity(repo_root),
            resolved: git::resolve_git_scope(repo_root, request),
            spec: load_spec(repo_root).ok().flatten(),
            store: WorkbenchStore::open(&default_db_path(agent_dir))?,
        })
    }

    fn base_sha(&self) -> &str {
        self.resolved.scope.resolved_base_sha.as_deref().unwrap_or("")
    }

    fn head_sha(&self) -> &str {
        self.resolved.scope.resolved_head_sha.as_deref().unwrap_or("")
    }

    /// Revision component of the progress key; working-tree reviews are pinned to their content.
    fn revision_key(&self) -> String {
        if self.resolved.scope.kind == ReviewScopeKind::WorkingTree {
            let fingerprint =
                git::working_tree_fingerprint(self.repo_root, &self.resolved.changed_files);
            return format!("worktree:{fingerprint}");
        }
        self.head_sha().to_string()
    }

    fn build_stories(&self, since_changed: &BTreeSet<String>) -> Vec<ReviewStory> {
        stories::build_stories(&stories::StoryBuildContext {
            repo_root: self.repo_root,
            scope_kind: self.resolved.scope.kind,
            head_sha: self.head_sha(),
            commits: &self.resolved.commits,
            changed_files: &self.resolved.changed_files,
            since_changed,
            spec: self.spec.as_ref(),
        })
    }

    fn build_detail(&self, story: &ReviewStory) -> ReviewStoryDetail {
        let (file_diffs, omitted_file_paths) = self.collect_inline_diffs(story);
        let changed_symbols: Vec<ReviewSymbolChange> = file_diffs
            .iter()
            .flat_map(|d| d.changed_symbols.iter().cloned())
            .collect();
        let effect_deltas: Vec<EffectDelta> = file_diffs
            .iter()
            .flat_map(|d| d.effect_deltas.iter().cloned())
            .collect();
        let trace_edges = {
            let paths: Vec<String> = story.files.iter().map(|f| f.path.clone()).collect();
            analysis::extract_trace_edges(
                self.repo_root,
                &paths,
                &changed_symbols,
                &file_diffs,
                self.spec.as_ref(),
            )
        };
        let (linked_tests, ael, captures, evidence_gaps) =
            self.collect_story_evidence(story, &changed_symbols, omitted_file_paths.len());
        ReviewStoryDetail {
            story_id: story.id.clone(),
            changed_symbols,
            file_diffs,
            omitted_file_paths,
            trace_edges,
            effect_deltas,
            linked_tests,
            ael,
            captures,
            evidence_gaps,
        }
    }

    fn collect_story_evidence(
        &self,
        story: &ReviewStory,
        changed_symbols: &[ReviewSymbolChange],
        omitted_count: usize,
    ) -> (
        Vec<LinkedTest>,
        ReviewAelContext,
        Vec<ReviewCaptureEvidence>,
        Vec<EvidenceGap>,
    ) {
        let linked_tests =
            evidence::find_linked_tests(self.repo_root, &story.files, changed_symbols);
        let ael = contracts::resolve_story_ael(
            self.repo_root,
            self.base_sha(),
            self.head_sha(),
            &story.files,
            changed_symbols,
        );
        let captures = evidence::resolve_story_captures(
            self.repo_root,
            &self.repo_name,
            self.head_sha(),
            &story.files,
            &self.store,
        );
        let gaps = evidence::build_evidence_gaps(
            self.head_sha(),
            &story.files,
            omitted_count,
            &linked_tests,
            &ael,
            &captures,
        );
        (linked_tests, ael, captures, gaps)
    }

    fn collect_inline_diffs(&self, story: &ReviewStory) -> (Vec<ReviewFileDiff>, Vec<String>) {
        let raw_by_path: BTreeMap<&str, &git::RawChangedFile> = self
            .resolved
            .changed_files
            .iter()
            .map(|f| (f.path.as_str(), f))
            .collect();
        let mut file_diffs = Vec::new();
        let mut omitted = Vec::new();
        for (idx, summary) in story.files.iter().enumerate() {
            if idx >= MAX_INLINE_STORY_FILES {
                omitted.push(summary.path.clone());
                continue;
            }
            let Some(&raw) = raw_by_path.get(summary.path.as_str()) else {
                continue;
            };
            let diff = analysis::analyze_file_diff(
                self.repo_root,
                self.base_sha(),
                self.head_sha(),
                raw,
                self.spec.as_ref(),
            );
            file_diffs.push(diff);
        }
        (file_diffs, omitted)
    }
}

/// Loads the bounded top-level review session for `repo_root` without mutating the repository.
pub fn load_review_session(
    repo_root: &Path,
    agent_dir: &Path,
    request: ReviewScopeRequest,
) -> Result<ReviewSession, Error> {
    let env = ReviewEnv::open(repo_root, agent_dir, &request)?;
    let scope_key = build_scope_key(&env.resolved.scope);
    let progress_key = format!(
        "{}|{}|{}|{}",
        env.repo_key,
        scope_key,
        env.base_sha(),
        env.revision_key()
    );
    let progress = load_progress_state(&env.store, &progress_key, &scope_key)?;

    let (mut since_review, since_set) = compute_since_last_review(&env, &scope_key)?;
    let stories = env.build_stories(&since_set);
    if let Some(ref mut since) = since_review {
        since.changed_story_ids = stories
            .iter()
            .filter(|s| s.changed_since_last_review)
            .map(|s| s.id.clone())
            .collect();
    }

    let initial_detail = stories.first().map(|first| env.build_detail(first));
    let total_additions = env.resolved.changed_files.iter().map(|f| f.additions).sum();
    let total_deletions = env.resolved.changed_files.iter().map(|f| f.deletions).sum();
    let changed_file_count = env.resolved.changed_files.len();
    let active_story_id = stories.first().map(|s| s.id.clone());

    Ok(ReviewSession {
        repo_name: env.repo_name,
        availability: env.resolved.availability,
        unavailable_reason: env.resolved.unavailable_reason,
        hint: env.resolved.hint,
        scope: env.resolved.scope,
        available_scopes: env.resolved.available_scopes,
        available_refs: env.resolved.available_refs,
        commits: env.resolved.commits,
        total_commit_count: env.resolved.total_commit_count,
        changed_file_count,
        total_additions,
        total_deletions,
        stories,
        active_story_id,
        initial_detail,
        progress,
        since_last_review: since_review,
    })
}

/// Lazily loads detailed symbols, inline hunks, callers, effects, tests, AEL, captures, and gaps for one story.
pub fn load_review_story_detail(
    repo_root: &Path,
    agent_dir: &Path,
    request: ReviewScopeRequest,
    story_id: &str,
) -> Result<ReviewStoryDetail, Error> {
    let env = ReviewEnv::open(repo_root, agent_dir, &request)?;
    if env.resolved.availability != ReviewAvailability::Available {
        return Err(Error(
            env.resolved
                .unavailable_reason
                .unwrap_or_else(|| "review scope is unavailable or empty".to_string()),
        ));
    }
    let empty_since = BTreeSet::new();
    let story_list = env.build_stories(&empty_since);
    let story = story_list
        .iter()
        .find(|s| s.id == story_id)
        .ok_or_else(|| Error(format!("review story `{story_id}` not found in active scope")))?;
    Ok(env.build_detail(story))
}

/// Lazily loads unified diff hunks, changed symbols, and effect deltas for a single validated diff file.
pub fn load_review_file_diff(
    repo_root: &Path,
    agent_dir: &Path,
    request: ReviewScopeRequest,
    rel_path: &str,
) -> Result<ReviewFileDiff, Error> {
    let env = ReviewEnv::open(repo_root, agent_dir, &request)?;
    if env.resolved.availability != ReviewAvailability::Available {
        return Err(Error(
            env.resolved
                .unavailable_reason
                .unwrap_or_else(|| "review scope is unavailable or empty".to_string()),
        ));
    }
    let raw_file = git::validate_diff_path(&env.resolved.changed_files, rel_path)?;
    Ok(analysis::analyze_file_diff(
        env.repo_root,
        env.base_sha(),
        env.head_sha(),
        raw_file,
        env.spec.as_ref(),
    ))
}

/// Persists a reviewed story/file mark or reviewer note keyed to the exact revision range.
pub fn save_review_progress(
    repo_root: &Path,
    agent_dir: &Path,
    req: SaveReviewProgressRequest,
) -> Result<ReviewProgressState, Error> {
    let repo_key = git::repo_identity(repo_root);
    let store = WorkbenchStore::open(&default_db_path(agent_dir))?;
    let write = ReviewProgressWrite {
        repo_key: &repo_key,
        scope_key: &req.scope_key,
        base_sha: &req.base_sha,
        head_sha: &req.head_sha,
        progress_key: &req.progress_key,
        item_kind: req.item_kind.as_str(),
        item_id: &req.item_id,
        reviewed: req.reviewed,
        note: req.note.as_deref(),
        now_unix: unix_now(),
    };
    store.save_review_progress_item(&write)?;
    load_progress_state(&store, &req.progress_key, &req.scope_key)
}

/// Answers a reviewer context question strictly from local evidence and Git history (no model calls).
pub fn ask_review_question(
    repo_root: &Path,
    agent_dir: &Path,
    request: ReviewScopeRequest,
    story_id: Option<&str>,
    file_path: Option<&str>,
    question: &str,
) -> Result<ReviewQuestionAnswer, Error> {
    let session = load_review_session(repo_root, agent_dir, request.clone())?;
    if session.availability != ReviewAvailability::Available {
        return Ok(ReviewQuestionAnswer {
            question: question.to_string(),
            answer: session
                .unavailable_reason
                .unwrap_or_else(|| "No active review changes available to inspect.".to_string()),
            citations: Vec::new(),
            gaps: vec!["Switch to a review scope with changes to query local evidence.".to_string()],
        });
    }
    let chosen_id = story_id
        .or(session.active_story_id.as_deref())
        .ok_or_else(|| Error("no story available in review session".to_string()))?;
    let story = session
        .stories
        .iter()
        .find(|s| s.id == chosen_id)
        .or_else(|| session.stories.first())
        .ok_or_else(|| Error("no story available in review session".to_string()))?;
    let detail = match session.initial_detail.as_ref() {
        Some(init) if init.story_id == story.id => init.clone(),
        _ => load_review_story_detail(repo_root, agent_dir, request, &story.id)?,
    };
    let head_sha = session.scope.resolved_head_sha.as_deref().unwrap_or("HEAD");
    Ok(qa::answer_review_question(
        repo_root, head_sha, story, &detail, file_path, question,
    ))
}

fn repo_name_for(repo_root: &Path) -> String {
    repo_root
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("repo")
        .to_string()
}

fn build_scope_key(scope: &ReviewScopeResolved) -> String {
    match scope.kind {
        ReviewScopeKind::Branch => format!(
            "branch:{}:{}",
            scope.current_branch.as_deref().unwrap_or("detached"),
            scope.base_ref
        ),
        ReviewScopeKind::Latest => "latest".to_string(),
        ReviewScopeKind::WorkingTree => "working_tree".to_string(),
        ReviewScopeKind::LocalRef => format!("ref:{}:{}", scope.base_ref, scope.head_ref),
        ReviewScopeKind::Custom => format!("custom:{}:{}", scope.base_ref, scope.head_ref),
    }
}

fn load_progress_state(
    store: &WorkbenchStore,
    progress_key: &str,
    scope_key: &str,
) -> Result<ReviewProgressState, Error> {
    let rows = store.load_review_progress(progress_key)?;
    let mut state = ReviewProgressState {
        progress_key: progress_key.to_string(),
        scope_key: scope_key.to_string(),
        ..Default::default()
    };
    for row in rows {
        if row.reviewed {
            if row.item_kind == "story" {
                state.reviewed_story_ids.push(row.item_id.clone());
            } else if row.item_kind == "file" {
                state.reviewed_file_paths.push(row.item_id.clone());
            }
        }
        if let Some(note) = row.note {
            state.notes.insert(row.item_id, note);
        }
    }
    Ok(state)
}

fn compute_since_last_review(
    env: &ReviewEnv<'_>,
    scope_key: &str,
) -> Result<(Option<SinceLastReview>, BTreeSet<String>), Error> {
    let current_head = env.head_sha();
    if current_head.is_empty() || current_head == "WORKING_TREE" {
        return Ok((None, BTreeSet::new()));
    }
    let Some(cp) = env.store.latest_review_checkpoint(&env.repo_key, scope_key)? else {
        return Ok((None, BTreeSet::new()));
    };
    if cp.head_sha == current_head || git::verify_rev(env.repo_root, &cp.head_sha).is_none() {
        return Ok((None, BTreeSet::new()));
    }
    let changed_files: Vec<String> = git::git_stdout(
        env.repo_root,
        &["diff", "--name-only", &cp.head_sha, current_head],
    )
    .unwrap_or_default()
    .lines()
    .map(str::trim)
    .filter(|l| !l.is_empty())
    .map(str::to_string)
    .collect();
    let new_commit_count = git::git_stdout(
        env.repo_root,
        &[
            "rev-list",
            "--count",
            &format!("{}..{current_head}", cp.head_sha),
        ],
    )
    .and_then(|s| s.trim().parse::<usize>().ok())
    .unwrap_or(0);
    let changed_set: BTreeSet<String> = changed_files.iter().cloned().collect();
    let since = SinceLastReview {
        previous_short_sha: git::short_sha(&cp.head_sha),
        previous_head_sha: cp.head_sha,
        current_short_sha: git::short_sha(current_head),
        current_head_sha: current_head.to_string(),
        new_commit_count,
        changed_files,
        changed_story_ids: Vec::new(),
    };
    Ok((Some(since), changed_set))
}

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}
