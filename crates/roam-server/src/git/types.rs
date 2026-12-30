use serde::{Deserialize, Serialize};
use std::fmt;
use std::path::PathBuf;

pub const STACK_MAX: usize = 200;
pub const DEFAULT_MAX_PATCH_BYTES: usize = 1024 * 1024;
pub const DEFAULT_MAX_PATCH_LINES: usize = 12_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VcsBackendKind {
    Git,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VcsRevisionKind {
    Commit,
    Staged,
    Working,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RevisionEntry {
    pub id: String,
    pub short: String,
    pub kind: VcsRevisionKind,
    pub title: String,
    pub author: String,
    pub timestamp_ms: u64,
    pub is_merge: bool,
    pub parents: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BaseResolution {
    pub requested: Option<String>,
    pub resolved_ref: Option<String>,
    pub merge_base_oid: Option<String>,
    pub missing: bool,
    pub warning: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkingSummary {
    pub file_count: usize,
    pub has_changes: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RepoStack {
    pub backend: VcsBackendKind,
    pub repo_root: String,
    pub remote_path: Option<String>,
    pub branch: String,
    pub head_oid: Option<String>,
    pub unborn_head: bool,
    pub detached_head: bool,
    pub has_merge_commits: bool,
    pub worktree_changed: bool,
    pub worktree_fingerprint: String,
    pub base: BaseResolution,
    pub commits: Vec<RevisionEntry>,
    pub cut: bool,
    pub staged: WorkingSummary,
    pub working: WorkingSummary,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileChangeStatus {
    Added,
    Modified,
    Deleted,
    Renamed,
    Copied,
    Untracked,
    TypeChanged,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VcsDiffLineKind {
    Context,
    Added,
    Removed,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VcsDiffLine {
    pub old_line: Option<u32>,
    pub new_line: Option<u32>,
    pub kind: VcsDiffLineKind,
    pub content: String,
    pub line_hash: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VcsDiffHunk {
    pub header: String,
    pub old_start: u32,
    pub old_count: u32,
    pub new_start: u32,
    pub new_count: u32,
    pub lines: Vec<VcsDiffLine>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileDiff {
    pub path: String,
    pub old_path: Option<String>,
    pub status: FileChangeStatus,
    pub is_binary: bool,
    pub is_whitespace_only: bool,
    pub truncated: bool,
    pub truncation_reason: Option<String>,
    pub total_bytes: usize,
    pub total_lines: usize,
    pub hunks: Vec<VcsDiffHunk>,
    pub revision_id: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AnchorSide {
    Old,
    New,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AnchorStatus {
    Current,
    Outdated,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommentAnchor {
    pub file_path: String,
    pub line: u32,
    pub side: AnchorSide,
    pub line_hash: String,
    pub revision_id: String,
    pub status: AnchorStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remapped_line: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReviewComment {
    pub id: String,
    pub repo_id: String,
    pub author_id: String,
    pub body: String,
    pub anchor: CommentAnchor,
    pub created_at_ms: u64,
    pub updated_at_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivered_to_conversation: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConversationDelivery {
    pub delivery_id: String,
    pub conversation_id: String,
    pub comment_ids: Vec<String>,
    pub idempotency_key: String,
    pub payload: String,
    pub delivered_at_ms: u64,
    pub duplicate: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RepoTarget {
    pub local_path: PathBuf,
    pub remote_path: Option<String>,
    pub base_ref: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RevisionQuery {
    pub revision: String,
    pub file_path: Option<String>,
    pub max_bytes: usize,
    pub max_lines: usize,
}

impl RevisionQuery {
    pub fn new(revision: impl Into<String>) -> Self {
        Self {
            revision: revision.into(),
            file_path: None,
            max_bytes: DEFAULT_MAX_PATCH_BYTES,
            max_lines: DEFAULT_MAX_PATCH_LINES,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GitReviewError {
    Unauthorized(String),
    Forbidden(String),
    InvalidRequest(String),
    NotFound(String),
    GitFailed(String),
    Internal(String),
}

impl GitReviewError {
    pub const fn status_code(&self) -> u16 {
        match self {
            Self::Unauthorized(_) => 401,
            Self::Forbidden(_) => 403,
            Self::InvalidRequest(_) => 400,
            Self::NotFound(_) => 404,
            Self::GitFailed(_) => 422,
            Self::Internal(_) => 500,
        }
    }

    pub const fn code_str(&self) -> &'static str {
        match self {
            Self::Unauthorized(_) => "unauthorized",
            Self::Forbidden(_) => "forbidden",
            Self::InvalidRequest(_) => "invalid_request",
            Self::NotFound(_) => "not_found",
            Self::GitFailed(_) => "git_failed",
            Self::Internal(_) => "internal",
        }
    }
}

impl fmt::Display for GitReviewError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unauthorized(m)
            | Self::Forbidden(m)
            | Self::InvalidRequest(m)
            | Self::NotFound(m)
            | Self::GitFailed(m)
            | Self::Internal(m) => f.write_str(m),
        }
    }
}

impl std::error::Error for GitReviewError {}
