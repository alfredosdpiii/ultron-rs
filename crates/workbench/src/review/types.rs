use std::collections::BTreeMap;

use ultron_json::{impl_json_string_enum, impl_json_struct};

use crate::model::{CaptureMode, OverlayKind, Provenance};

/// Scope category selectable in the Review scope dropdown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReviewScopeKind {
    Branch,
    Latest,
    WorkingTree,
    LocalRef,
    Custom,
}

impl_json_string_enum!(ReviewScopeKind {
    Branch => "branch",
    Latest => "latest",
    WorkingTree => "working_tree",
    LocalRef => "local_ref",
    Custom => "custom",
});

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
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReviewScopeRequest {
    pub kind: Option<ReviewScopeKind>,
    pub base_rev: Option<String>,
    pub head_rev: Option<String>,
}

impl_json_struct!(ReviewScopeRequest {
    default kind: "kind" = None,
    default base_rev: "base_rev" = None,
    default head_rev: "head_rev" = None,
});

/// Availability state of the review session (no fabricated fallback data).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReviewAvailability {
    Available,
    Empty,
    Unavailable,
}

impl_json_string_enum!(ReviewAvailability {
    Available => "available",
    Empty => "empty",
    Unavailable => "unavailable",
});

/// Describes one selectable scope option in the dropdown.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReviewScopeOption {
    pub kind: ReviewScopeKind,
    pub label: String,
    pub detail: String,
    pub available: bool,
    pub base_ref: Option<String>,
    pub head_ref: Option<String>,
}

impl_json_struct!(ReviewScopeOption {
    required kind: "kind",
    required label: "label",
    required detail: "detail",
    required available: "available",
    default base_ref: "base_ref" = None,
    default head_ref: "head_ref" = None,
});

/// Local branch, remote branch, or local PR ref (`refs/pull/*`) discoverable without network calls.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReviewRefOption {
    pub short_name: String,
    pub ref_name: String,
    pub short_sha: String,
    pub category: String,
}

impl_json_struct!(ReviewRefOption {
    required short_name: "short_name",
    required ref_name: "ref_name",
    required short_sha: "short_sha",
    required category: "category",
});

/// Resolved git scope metadata with explicit base/head SHAs.
#[derive(Clone, Debug, PartialEq, Eq)]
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

impl_json_struct!(ReviewScopeResolved {
    required kind: "kind",
    required label: "label",
    required base_ref: "base_ref",
    required head_ref: "head_ref",
    default resolved_base_sha: "resolved_base_sha" = None,
    default resolved_head_sha: "resolved_head_sha" = None,
    default short_base_sha: "short_base_sha" = None,
    default short_head_sha: "short_head_sha" = None,
    default default_base_ref: "default_base_ref" = None,
    default current_branch: "current_branch" = None,
    required untracked_file_count: "untracked_file_count",
    required staged_file_count: "staged_file_count",
    required unstaged_file_count: "unstaged_file_count",
});

/// Single commit inside the resolved review range.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReviewCommit {
    pub sha: String,
    pub short_sha: String,
    pub subject: String,
    pub body: String,
    pub author: String,
    pub timestamp: i64,
    pub files: Vec<String>,
}

impl_json_struct!(ReviewCommit {
    required sha: "sha",
    required short_sha: "short_sha",
    required subject: "subject",
    required body: "body",
    required author: "author",
    required timestamp: "timestamp",
    required files: "files",
});

/// Staged/unstaged breakdown for tracked files in `working_tree` scope.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorktreeChangeState {
    Staged,
    Unstaged,
    StagedAndUnstaged,
}

impl_json_string_enum!(WorktreeChangeState {
    Staged => "staged",
    Unstaged => "unstaged",
    StagedAndUnstaged => "staged_and_unstaged",
});

/// Lightweight metadata for a changed file inside a story (no hunk bodies upfront).
#[derive(Clone, Debug, PartialEq, Eq)]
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

impl_json_struct!(ReviewFileSummary {
    required path: "path",
    default old_path: "old_path" = None,
    required status: "status",
    required additions: "additions",
    required deletions: "deletions",
    required is_binary: "is_binary",
    required is_test: "is_test",
    default language: "language" = None,
    required component_id: "component_id",
    default worktree_state: "worktree_state" = None,
    required changed_since_last_review: "changed_since_last_review",
});

/// Logical change story (grouped by commit intent or coupled code changes, never raw folders).
#[derive(Clone, Debug, PartialEq, Eq)]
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

impl_json_struct!(ReviewStory {
    required id: "id",
    required title: "title",
    required intent: "intent",
    required intent_source: "intent_source",
    required intent_provenance: "intent_provenance",
    required grouping_reason: "grouping_reason",
    required commits: "commits",
    required files: "files",
    required total_additions: "total_additions",
    required total_deletions: "total_deletions",
    required changed_since_last_review: "changed_since_last_review",
});

/// Persisted revision-keyed review progress state.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReviewProgressState {
    pub progress_key: String,
    pub scope_key: String,
    pub reviewed_story_ids: Vec<String>,
    pub reviewed_file_paths: Vec<String>,
    pub notes: BTreeMap<String, String>,
}

impl_json_struct!(ReviewProgressState {
    required progress_key: "progress_key",
    required scope_key: "scope_key",
    required reviewed_story_ids: "reviewed_story_ids",
    required reviewed_file_paths: "reviewed_file_paths",
    required notes: "notes",
});

/// Delta between the last reviewed head checkpoint and the current head.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SinceLastReview {
    pub previous_head_sha: String,
    pub previous_short_sha: String,
    pub current_head_sha: String,
    pub current_short_sha: String,
    pub new_commit_count: usize,
    pub changed_files: Vec<String>,
    pub changed_story_ids: Vec<String>,
}

impl_json_struct!(SinceLastReview {
    required previous_head_sha: "previous_head_sha",
    required previous_short_sha: "previous_short_sha",
    required current_head_sha: "current_head_sha",
    required current_short_sha: "current_short_sha",
    required new_commit_count: "new_commit_count",
    required changed_files: "changed_files",
    required changed_story_ids: "changed_story_ids",
});

/// Top-level bounded session returned by `load_review_session`.
#[derive(Clone, Debug, PartialEq, Eq)]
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

impl_json_struct!(ReviewSession {
    required repo_name: "repo_name",
    required availability: "availability",
    default unavailable_reason: "unavailable_reason" = None,
    default hint: "hint" = None,
    required scope: "scope",
    required available_scopes: "available_scopes",
    required available_refs: "available_refs",
    required commits: "commits",
    required total_commit_count: "total_commit_count",
    required changed_file_count: "changed_file_count",
    required total_additions: "total_additions",
    required total_deletions: "total_deletions",
    required stories: "stories",
    default active_story_id: "active_story_id" = None,
    default initial_detail: "initial_detail" = None,
    required progress: "progress",
    default since_last_review: "since_last_review" = None,
});

/// Line classification inside a unified diff hunk.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiffLineKind {
    Context,
    Add,
    Del,
}

impl_json_string_enum!(DiffLineKind {
    Context => "context",
    Add => "add",
    Del => "del",
});

/// Single line inside a unified diff hunk with exact old/new line numbers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiffLine {
    pub kind: DiffLineKind,
    pub old_line: Option<i64>,
    pub new_line: Option<i64>,
    pub text: String,
}

impl_json_struct!(DiffLine {
    required kind: "kind",
    default old_line: "old_line" = None,
    default new_line: "new_line" = None,
    required text: "text",
});

/// Unified diff hunk annotated with intersecting changed symbols.
#[derive(Clone, Debug, PartialEq, Eq)]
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

impl_json_struct!(DiffHunk {
    required index: "index",
    required header: "header",
    required old_start: "old_start",
    required old_lines: "old_lines",
    required new_start: "new_start",
    required new_lines: "new_lines",
    required symbol_names: "symbol_names",
    required lines: "lines",
});

/// Change classification for symbols, effects, and trace edges.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeltaKind {
    Added,
    Modified,
    Removed,
}

impl_json_string_enum!(DeltaKind {
    Added => "added",
    Modified => "modified",
    Removed => "removed",
});

/// Precise symbol whose line range intersects an actual changed hunk.
#[derive(Clone, Debug, PartialEq, Eq)]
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

impl_json_struct!(ReviewSymbolChange {
    required id: "id",
    required name: "name",
    required kind: "kind",
    required file: "file",
    required line: "line",
    required end_line: "end_line",
    required change_kind: "change_kind",
    default before_signature: "before_signature" = None,
    default after_signature: "after_signature" = None,
    required hunk_indices: "hunk_indices",
    required component_id: "component_id",
});

/// Inline before/after diff for one changed file.
#[derive(Clone, Debug, PartialEq, Eq)]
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

impl_json_struct!(ReviewFileDiff {
    required path: "path",
    default old_path: "old_path" = None,
    required status: "status",
    required additions: "additions",
    required deletions: "deletions",
    required is_binary: "is_binary",
    required truncated: "truncated",
    default worktree_state: "worktree_state" = None,
    required component_id: "component_id",
    required changed_symbols: "changed_symbols",
    required hunks: "hunks",
    required effect_deltas: "effect_deltas",
});

/// Direction of a connected path edge relative to the changed story.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TraceDirection {
    Caller,
    Callee,
    Boundary,
}

impl_json_string_enum!(TraceDirection {
    Caller => "caller",
    Callee => "callee",
    Boundary => "boundary",
});

/// Connected caller, callee, or component boundary edge with provenance.
#[derive(Clone, Debug, PartialEq, Eq)]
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

impl_json_struct!(TraceEdge {
    required direction: "direction",
    required source_symbol: "source_symbol",
    required source_file: "source_file",
    required source_line: "source_line",
    required target_symbol: "target_symbol",
    required target_file: "target_file",
    required target_line: "target_line",
    required component_from: "component_from",
    required component_to: "component_to",
    required provenance: "provenance",
    required source_detail: "source_detail",
});

/// Side-effect or failure-handling delta computed from actual base vs head blobs.
#[derive(Clone, Debug, PartialEq, Eq)]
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

impl_json_struct!(EffectDelta {
    required category: "category",
    required change_kind: "change_kind",
    required target: "target",
    required file: "file",
    required line: "line",
    default before_snippet: "before_snippet" = None,
    default after_snippet: "after_snippet" = None,
    required provenance: "provenance",
});

/// Honest test execution status (test existence never means passed).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TestExecutionStatus {
    NotRun,
}

impl_json_string_enum!(TestExecutionStatus {
    NotRun => "not_run",
});

/// Test file bound to a story via diff membership or explicit import/symbol reference.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkedTest {
    pub path: String,
    pub changed_in_diff: bool,
    pub binding_evidence: Vec<String>,
    pub provenance: Provenance,
    pub execution_status: TestExecutionStatus,
    pub status_note: String,
}

impl_json_struct!(LinkedTest {
    required path: "path",
    required changed_in_diff: "changed_in_diff",
    required binding_evidence: "binding_evidence",
    required provenance: "provenance",
    required execution_status: "execution_status",
    required status_note: "status_note",
});

/// How the working-copy AEL spec relates to the reviewed revisions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AelRevisionStatus {
    Absent,
    LocalOnly,
    InHead,
    InBaseAndHead,
    WorkingCopyModified,
    Unavailable,
}

impl_json_string_enum!(AelRevisionStatus {
    Absent => "absent",
    LocalOnly => "local_only",
    InHead => "in_head",
    InBaseAndHead => "in_base_and_head",
    WorkingCopyModified => "working_copy_modified",
    Unavailable => "unavailable",
});

/// Whether a contract is bound directly to the story's code or reached through a graph edge.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum AelContractRole {
    Bound,
    Linked,
}

impl_json_string_enum!(AelContractRole {
    Bound => "bound",
    Linked => "linked",
});

/// Graph edge connecting a contract to an entity bound to the story (for example an invariant's `scope`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AelLink {
    pub rel: String,
    pub kind: String,
    pub id: String,
    pub outgoing: bool,
}

impl_json_struct!(AelLink {
    required rel: "rel",
    required kind: "kind",
    required id: "id",
    required outgoing: "outgoing",
});

/// Verifier reference declared on a contract binding; existence never implies it passed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AelVerifier {
    pub kind: String,
    pub name: String,
    pub file: String,
}

impl_json_struct!(AelVerifier {
    required kind: "kind",
    required name: "name",
    required file: "file",
});

/// AEL entity/contract tied to the story by binding evidence or a graph edge.
#[derive(Clone, Debug, PartialEq, Eq)]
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

impl_json_struct!(MatchedAelContract {
    required kind: "kind",
    required entity_id: "entity_id",
    required title: "title",
    required statement: "statement",
    required role: "role",
    required binding_evidence: "binding_evidence",
    required links: "links",
    required verified_by: "verified_by",
    default source: "source" = None,
    required provenance: "provenance",
});

/// Applicable AEL context for a story, distinguishing local-only vs committed specs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReviewAelContext {
    pub revision_status: AelRevisionStatus,
    pub status_note: String,
    pub spec_paths: Vec<String>,
    pub matched_contracts: Vec<MatchedAelContract>,
}

impl_json_struct!(ReviewAelContext {
    required revision_status: "revision_status",
    required status_note: "status_note",
    required spec_paths: "spec_paths",
    required matched_contracts: "matched_contracts",
});

/// Verification status of a visual/behavior capture relative to the reviewed head blob.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CaptureRevisionStatus {
    VerifiedForRevision,
    StaleBlob,
    Unverified,
}

impl_json_string_enum!(CaptureRevisionStatus {
    VerifiedForRevision => "verified_for_revision",
    StaleBlob => "stale_blob",
    Unverified => "unverified",
});

/// Grounded capture evidence linked to the story.
#[derive(Clone, Debug, PartialEq, Eq)]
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

impl_json_struct!(ReviewCaptureEvidence {
    required id: "id",
    required title: "title",
    required kind: "kind",
    required route_or_command: "route_or_command",
    default asset_path: "asset_path" = None,
    default capture_mode: "capture_mode" = None,
    required revision_status: "revision_status",
    required status_note: "status_note",
    required provenance: "provenance",
});

/// Explicit missing evidence or limitation for the selected story.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EvidenceGap {
    pub kind: String,
    pub summary: String,
    pub detail: String,
}

impl_json_struct!(EvidenceGap {
    required kind: "kind",
    required summary: "summary",
    required detail: "detail",
});

/// Bounded lazy detail payload for one selected story.
#[derive(Clone, Debug, PartialEq, Eq)]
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

impl_json_struct!(ReviewStoryDetail {
    required story_id: "story_id",
    required changed_symbols: "changed_symbols",
    required file_diffs: "file_diffs",
    required omitted_file_paths: "omitted_file_paths",
    required trace_edges: "trace_edges",
    required effect_deltas: "effect_deltas",
    required linked_tests: "linked_tests",
    required ael: "ael",
    required captures: "captures",
    required evidence_gaps: "evidence_gaps",
});

/// Progress item kind for persistence.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReviewProgressItemKind {
    Story,
    File,
}

impl_json_string_enum!(ReviewProgressItemKind {
    Story => "story",
    File => "file",
});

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
#[derive(Clone, Debug, PartialEq, Eq)]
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

impl_json_struct!(SaveReviewProgressRequest {
    required progress_key: "progress_key",
    required scope_key: "scope_key",
    required base_sha: "base_sha",
    required head_sha: "head_sha",
    required item_kind: "item_kind",
    required item_id: "item_id",
    required reviewed: "reviewed",
    default note: "note" = None,
});

/// Grounded citation backing a local-evidence context answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReviewCitation {
    pub kind: String,
    pub label: String,
    pub file: Option<String>,
    pub line: Option<i64>,
    pub commit_sha: Option<String>,
    pub snippet: String,
    pub provenance: Provenance,
}

impl_json_struct!(ReviewCitation {
    required kind: "kind",
    required label: "label",
    default file: "file" = None,
    default line: "line" = None,
    default commit_sha: "commit_sha" = None,
    required snippet: "snippet",
    required provenance: "provenance",
});

/// Deterministic answer to a reviewer context question using local evidence and git history.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReviewQuestionAnswer {
    pub question: String,
    pub answer: String,
    pub citations: Vec<ReviewCitation>,
    pub gaps: Vec<String>,
}

impl_json_struct!(ReviewQuestionAnswer {
    required question: "question",
    required answer: "answer",
    required citations: "citations",
    required gaps: "gaps",
});
