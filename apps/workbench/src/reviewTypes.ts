import type { CaptureMode, OverlayKind, Provenance } from "./types";

export type ReviewScopeKind = "branch" | "latest" | "working_tree" | "local_ref" | "custom";

export interface ReviewScopeRequest {
  scopeKind?: ReviewScopeKind;
  baseRev?: string;
  headRev?: string;
}

export type ReviewAvailability = "available" | "empty" | "unavailable";

export interface ReviewScopeOption {
  kind: ReviewScopeKind;
  label: string;
  detail: string;
  available: boolean;
  base_ref: string | null;
  head_ref: string | null;
}

export interface ReviewRefOption {
  short_name: string;
  ref_name: string;
  short_sha: string;
  category: string;
}

export interface ReviewScopeResolved {
  kind: ReviewScopeKind;
  label: string;
  base_ref: string;
  head_ref: string;
  resolved_base_sha: string | null;
  resolved_head_sha: string | null;
  short_base_sha: string | null;
  short_head_sha: string | null;
  default_base_ref: string | null;
  current_branch: string | null;
  untracked_file_count: number;
  staged_file_count: number;
  unstaged_file_count: number;
}

export interface ReviewCommit {
  sha: string;
  short_sha: string;
  subject: string;
  body: string;
  author: string;
  timestamp: number;
  files: string[];
}

export type WorktreeChangeState = "staged" | "unstaged" | "staged_and_unstaged";

export interface ReviewFileSummary {
  path: string;
  old_path: string | null;
  status: string;
  additions: number;
  deletions: number;
  is_binary: boolean;
  is_test: boolean;
  language: string | null;
  component_id: string;
  worktree_state: WorktreeChangeState | null;
  changed_since_last_review: boolean;
}

export interface ReviewStory {
  id: string;
  title: string;
  intent: string;
  intent_source: string;
  intent_provenance: Provenance;
  grouping_reason: string;
  commits: ReviewCommit[];
  files: ReviewFileSummary[];
  total_additions: number;
  total_deletions: number;
  changed_since_last_review: boolean;
}

export interface ReviewProgressState {
  progress_key: string;
  scope_key: string;
  reviewed_story_ids: string[];
  reviewed_file_paths: string[];
  notes: Record<string, string>;
}

export interface SinceLastReview {
  previous_head_sha: string;
  previous_short_sha: string;
  current_head_sha: string;
  current_short_sha: string;
  new_commit_count: number;
  changed_files: string[];
  changed_story_ids: string[];
}

export type DiffLineKind = "context" | "add" | "del";

export interface DiffLine {
  kind: DiffLineKind;
  old_line: number | null;
  new_line: number | null;
  text: string;
}

export interface DiffHunk {
  index: number;
  header: string;
  old_start: number;
  old_lines: number;
  new_start: number;
  new_lines: number;
  symbol_names: string[];
  lines: DiffLine[];
}

export type DeltaKind = "added" | "modified" | "removed";

export interface ReviewSymbolChange {
  id: string;
  name: string;
  kind: string;
  file: string;
  line: number;
  end_line: number;
  change_kind: DeltaKind;
  before_signature: string | null;
  after_signature: string | null;
  hunk_indices: number[];
  component_id: string;
}

export interface EffectDelta {
  category: string;
  change_kind: DeltaKind;
  target: string;
  file: string;
  line: number;
  before_snippet: string | null;
  after_snippet: string | null;
  provenance: Provenance;
}

export interface ReviewFileDiff {
  path: string;
  old_path: string | null;
  status: string;
  additions: number;
  deletions: number;
  is_binary: boolean;
  truncated: boolean;
  worktree_state: WorktreeChangeState | null;
  component_id: string;
  changed_symbols: ReviewSymbolChange[];
  hunks: DiffHunk[];
  effect_deltas: EffectDelta[];
}

export type TraceDirection = "caller" | "callee" | "boundary";

export interface TraceEdge {
  direction: TraceDirection;
  source_symbol: string;
  source_file: string;
  source_line: number;
  target_symbol: string;
  target_file: string;
  target_line: number;
  component_from: string;
  component_to: string;
  provenance: Provenance;
  source_detail: string;
}

export interface LinkedTest {
  path: string;
  changed_in_diff: boolean;
  binding_evidence: string[];
  provenance: Provenance;
  execution_status: "not_run";
  status_note: string;
}

export type AelRevisionStatus =
  | "absent"
  | "local_only"
  | "in_head"
  | "in_base_and_head"
  | "working_copy_modified"
  | "unavailable";

export type AelContractRole = "bound" | "linked";

export interface AelLink {
  rel: string;
  kind: string;
  id: string;
  outgoing: boolean;
}

export interface AelVerifier {
  kind: string;
  name: string;
  file: string;
}

export interface MatchedAelContract {
  kind: string;
  entity_id: string;
  title: string;
  statement: string;
  role: AelContractRole;
  binding_evidence: string[];
  links: AelLink[];
  verified_by: AelVerifier[];
  source: string | null;
  provenance: Provenance;
}

export interface ReviewAelContext {
  revision_status: AelRevisionStatus;
  status_note: string;
  spec_paths: string[];
  matched_contracts: MatchedAelContract[];
}

export type CaptureRevisionStatus = "verified_for_revision" | "stale_blob" | "unverified";

export interface ReviewCaptureEvidence {
  id: string;
  title: string;
  kind: OverlayKind;
  route_or_command: string;
  asset_path: string | null;
  capture_mode: CaptureMode | null;
  revision_status: CaptureRevisionStatus;
  status_note: string;
  provenance: Provenance;
}

export interface EvidenceGap {
  kind: string;
  summary: string;
  detail: string;
}

export interface ReviewStoryDetail {
  story_id: string;
  changed_symbols: ReviewSymbolChange[];
  file_diffs: ReviewFileDiff[];
  omitted_file_paths: string[];
  trace_edges: TraceEdge[];
  effect_deltas: EffectDelta[];
  linked_tests: LinkedTest[];
  ael: ReviewAelContext;
  captures: ReviewCaptureEvidence[];
  evidence_gaps: EvidenceGap[];
}

export interface ReviewSession {
  repo_name: string;
  availability: ReviewAvailability;
  unavailable_reason: string | null;
  hint: string | null;
  scope: ReviewScopeResolved;
  available_scopes: ReviewScopeOption[];
  available_refs: ReviewRefOption[];
  commits: ReviewCommit[];
  total_commit_count: number;
  changed_file_count: number;
  total_additions: number;
  total_deletions: number;
  stories: ReviewStory[];
  active_story_id: string | null;
  initial_detail: ReviewStoryDetail | null;
  progress: ReviewProgressState;
  since_last_review: SinceLastReview | null;
}

export type ReviewProgressItemKind = "story" | "file";

export interface SaveReviewProgressInput {
  progressKey: string;
  scopeKey: string;
  baseSha: string;
  headSha: string;
  itemKind: ReviewProgressItemKind;
  itemId: string;
  reviewed: boolean;
  note?: string;
}

export interface ReviewCitation {
  kind: string;
  label: string;
  file: string | null;
  line: number | null;
  commit_sha: string | null;
  snippet: string;
  provenance: Provenance;
}

export interface ReviewQuestionAnswer {
  question: string;
  answer: string;
  citations: ReviewCitation[];
  gaps: string[];
}
