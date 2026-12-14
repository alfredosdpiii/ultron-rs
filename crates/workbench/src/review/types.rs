use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::model::{CaptureMode, OverlayKind, Provenance};

/// Scope category selectable in the Review scope dropdown.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewScopeKind {
    Branch,
    Latest,
    WorkingTree,
    LocalRef,
    Custom,
}

impl ReviewScopeKind {
    /// Stable wire identifier used in scope keys and UI options.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Branch => "branch",
            Self::Latest => "latest",
            Self::WorkingTree => "working_tree",
            Self::LocalRef => "local_ref",
            Self::Custom => "custom",
        }
    }

    /// Parses a scope kind string from RPC or UI parameters.
    #[must_use]
    pub fn from_str_opt(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "branch" => Some(Self::Branch),
            "latest" => Some(Self::Latest),
            "working_tree" | "worktree" => Some(Self::WorkingTree),
            "local_ref" | "pr_ref" | "ref" => Some(Self::LocalRef),
            "custom" => Some(Self::Custom),
            _ => None,
        }
    }
}

/// Request payload specifying which git scope to review.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewScopeRequest {
    pub kind: Option<ReviewScopeKind>,
    pub base_rev: Option<String>,
    pub head_rev: Option<String>,
}

/// Availability state of the review session (no fabricated fallback data).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewAvailability {
    Available,
    Empty,
    Unavailable,
}

/// Describes one selectable scope option in the dropdown.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewScopeOption {
    pub kind: ReviewScopeKind,
    pub label: String,
    pub detail: String,
    pub available: bool,
    pub base_ref: Option<String>,
    pub head_ref: Option<String>,
}

/// Local branch, remote branch, or local PR ref (`refs/pull/*`) discoverable without network calls.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewRefOption {
    pub short_name: String,
    pub ref_name: String,
    pub short_sha: String,
    pub category: String,
}

/// Resolved git scope metadata with explicit base/head SHAs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewScopeResolved {
    pub kind: ReviewScopeKind,
    pub label: String,
    pub base_ref: String,
    pub head_ref: String,
    pub resolved_base_sha: Option<String>,
    pub resolved_head_sha: Option<String>,
    pub short_base_sha: Option<String>,
    pub short_head_sha: Option<String>,
    pub default_base_ref: Option<String>,
    pub current_branch: Option<String>,
    pub untracked_file_count: usize,
    pub staged_file_count: usize,
    pub unstaged_file_count: usize,
}

/// Single commit inside the resolved review range.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewCommit {
    pub sha: String,
    pub short_sha: String,
    pub subject: String,
    pub body: String,
    pub author: String,
    pub timestamp: i64,
    pub files: Vec<String>,
}

/// Staged/unstaged breakdown for tracked files in `working_tree` scope.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorktreeChangeState {
    Staged,
    Unstaged,
    StagedAndUnstaged,
}

/// Lightweight metadata for a changed file inside a story (no hunk bodies upfront).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewFileSummary {
    pub path: String,
    pub old_path: Option<String>,
    pub status: String,
    pub additions: usize,
    pub deletions: usize,
    pub is_binary: bool,
    pub is_test: bool,
    pub language: Option<String>,
    pub component_id: String,
    pub worktree_state: Option<WorktreeChangeState>,
    pub changed_since_last_review: bool,
}

/// Logical change story (grouped by commit intent or coupled code changes, never raw folders).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewStory {
    pub id: String,
    pub title: String,
    pub intent: String,
    pub intent_source: String,
    pub intent_provenance: Provenance,
    pub grouping_reason: String,
    pub commits: Vec<ReviewCommit>,
    pub files: Vec<ReviewFileSummary>,
    pub total_additions: usize,
    pub total_deletions: usize,
    pub changed_since_last_review: bool,
}

/// Persisted revision-keyed review progress state.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewProgressState {
    pub progress_key: String,
    pub scope_key: String,
    pub reviewed_story_ids: Vec<String>,
    pub reviewed_file_paths: Vec<String>,
    pub notes: BTreeMap<String, String>,
}

/// Delta between the last reviewed head checkpoint and the current head.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SinceLastReview {
    pub previous_head_sha: String,
    pub previous_short_sha: String,
    pub current_head_sha: String,
    pub current_short_sha: String,
    pub new_commit_count: usize,
    pub changed_files: Vec<String>,
    pub changed_story_ids: Vec<String>,
}

/// Top-level bounded session returned by `load_review_session`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewSession {
    pub repo_name: String,
    pub availability: ReviewAvailability,
    pub unavailable_reason: Option<String>,
    pub hint: Option<String>,
    pub scope: ReviewScopeResolved,
    pub available_scopes: Vec<ReviewScopeOption>,
    pub available_refs: Vec<ReviewRefOption>,
    pub commits: Vec<ReviewCommit>,
    pub total_commit_count: usize,
    pub changed_file_count: usize,
    pub total_additions: usize,
    pub total_deletions: usize,
    pub stories: Vec<ReviewStory>,
    pub active_story_id: Option<String>,
    pub initial_detail: Option<ReviewStoryDetail>,
    pub progress: ReviewProgressState,
    pub since_last_review: Option<SinceLastReview>,
}

/// Line classification inside a unified diff hunk.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiffLineKind {
    Context,
    Add,
    Del,
}

/// Single line inside a unified diff hunk with exact old/new line numbers.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffLine {
    pub kind: DiffLineKind,
    pub old_line: Option<i64>,
    pub new_line: Option<i64>,
    pub text: String,
}

/// Unified diff hunk annotated with intersecting changed symbols.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffHunk {
    pub index: usize,
    pub header: String,
    pub old_start: i64,
    pub old_lines: i64,
    pub new_start: i64,
    pub new_lines: i64,
    pub symbol_names: Vec<String>,
    pub lines: Vec<DiffLine>,
}

/// Change classification for symbols, effects, and trace edges.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeltaKind {
    Added,
    Modified,
    Removed,
}

/// Precise symbol whose line range intersects an actual changed hunk.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewSymbolChange {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub file: String,
    pub line: i64,
    pub end_line: i64,
    pub change_kind: DeltaKind,
    pub before_signature: Option<String>,
    pub after_signature: Option<String>,
    pub hunk_indices: Vec<usize>,
    pub component_id: String,
}

/// Inline before/after diff for one changed file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewFileDiff {
    pub path: String,
    pub old_path: Option<String>,
    pub status: String,
    pub additions: usize,
    pub deletions: usize,
    pub is_binary: bool,
    pub truncated: bool,
    pub worktree_state: Option<WorktreeChangeState>,
    pub component_id: String,
    pub changed_symbols: Vec<ReviewSymbolChange>,
    pub hunks: Vec<DiffHunk>,
    pub effect_deltas: Vec<EffectDelta>,
}

/// Direction of a connected path edge relative to the changed story.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TraceDirection {
    Caller,
    Callee,
    Boundary,
}

/// Connected caller, callee, or component boundary edge with provenance.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TraceEdge {
    pub direction: TraceDirection,
    pub source_symbol: String,
    pub source_file: String,
    pub source_line: i64,
    pub target_symbol: String,
    pub target_file: String,
    pub target_line: i64,
    pub component_from: String,
    pub component_to: String,
    pub provenance: Provenance,
    pub source_detail: String,
}

/// Side-effect or failure-handling delta computed from actual base vs head blobs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EffectDelta {
    pub category: String,
    pub change_kind: DeltaKind,
    pub target: String,
    pub file: String,
    pub line: i64,
    pub before_snippet: Option<String>,
    pub after_snippet: Option<String>,
    pub provenance: Provenance,
}

/// Honest test execution status (test existence never means passed).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TestExecutionStatus {
    NotRun,
}

/// Test file bound to a story via diff membership or explicit import/symbol reference.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinkedTest {
    pub path: String,
    pub changed_in_diff: bool,
    pub binding_evidence: Vec<String>,
    pub provenance: Provenance,
    pub execution_status: TestExecutionStatus,
    pub status_note: String,
}

/// How the working-copy AEL spec relates to the reviewed revisions.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AelRevisionStatus {
    Absent,
    LocalOnly,
    InHead,
    InBaseAndHead,
    WorkingCopyModified,
    Unavailable,
}

/// Whether a contract is bound directly to the story's code or reached through a graph edge.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AelContractRole {
    Bound,
    Linked,
}

/// Graph edge connecting a contract to an entity bound to the story (for example an invariant's `scope`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AelLink {
    pub rel: String,
    pub kind: String,
    pub id: String,
    pub outgoing: bool,
}

/// Verifier reference declared on a contract binding; existence never implies it passed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AelVerifier {
    pub kind: String,
    pub name: String,
    pub file: String,
}

/// AEL entity/contract tied to the story by binding evidence or a graph edge.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MatchedAelContract {
    pub kind: String,
    pub entity_id: String,
    pub title: String,
    pub statement: String,
    pub role: AelContractRole,
    pub binding_evidence: Vec<String>,
    pub links: Vec<AelLink>,
    pub verified_by: Vec<AelVerifier>,
    pub source: Option<String>,
    pub provenance: Provenance,
}

/// Applicable AEL context for a story, distinguishing local-only vs committed specs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewAelContext {
    pub revision_status: AelRevisionStatus,
    pub status_note: String,
    pub spec_paths: Vec<String>,
    pub matched_contracts: Vec<MatchedAelContract>,
}

/// Verification status of a visual/behavior capture relative to the reviewed head blob.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CaptureRevisionStatus {
    VerifiedForRevision,
    StaleBlob,
    Unverified,
}

/// Grounded capture evidence linked to the story.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewCaptureEvidence {
    pub id: String,
    pub title: String,
    pub kind: OverlayKind,
    pub route_or_command: String,
    pub asset_path: Option<String>,
    pub capture_mode: Option<CaptureMode>,
    pub revision_status: CaptureRevisionStatus,
    pub status_note: String,
    pub provenance: Provenance,
}

/// Explicit missing evidence or limitation for the selected story.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvidenceGap {
    pub kind: String,
    pub summary: String,
    pub detail: String,
}

/// Bounded lazy detail payload for one selected story.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewStoryDetail {
    pub story_id: String,
    pub changed_symbols: Vec<ReviewSymbolChange>,
    pub file_diffs: Vec<ReviewFileDiff>,
    pub omitted_file_paths: Vec<String>,
    pub trace_edges: Vec<TraceEdge>,
    pub effect_deltas: Vec<EffectDelta>,
    pub linked_tests: Vec<LinkedTest>,
    pub ael: ReviewAelContext,
    pub captures: Vec<ReviewCaptureEvidence>,
    pub evidence_gaps: Vec<EvidenceGap>,
}

/// Progress item kind for persistence.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewProgressItemKind {
    Story,
    File,
}

impl ReviewProgressItemKind {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Story => "story",
            Self::File => "file",
        }
    }

    #[must_use]
    pub fn from_str_opt(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "story" => Some(Self::Story),
            "file" => Some(Self::File),
            _ => None,
        }
    }
}

/// Request to persist a reviewed toggle or reviewer note.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SaveReviewProgressRequest {
    pub progress_key: String,
    pub scope_key: String,
    pub base_sha: String,
    pub head_sha: String,
    pub item_kind: ReviewProgressItemKind,
    pub item_id: String,
    pub reviewed: bool,
    pub note: Option<String>,
}

/// Grounded citation backing a local-evidence context answer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewCitation {
    pub kind: String,
    pub label: String,
    pub file: Option<String>,
    pub line: Option<i64>,
    pub commit_sha: Option<String>,
    pub snippet: String,
    pub provenance: Provenance,
}

/// Deterministic answer to a reviewer context question using local evidence and git history.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewQuestionAnswer {
    pub question: String,
    pub answer: String,
    pub citations: Vec<ReviewCitation>,
    pub gaps: Vec<String>,
}
