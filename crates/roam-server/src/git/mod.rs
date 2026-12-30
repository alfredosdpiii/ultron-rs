pub mod anchors;
pub mod backend;
pub mod http;
pub mod parser;
pub mod types;

pub use anchors::{CreateCommentInput, HandoffInput, ReviewCommentStore, remap_anchor};
pub use backend::{GitVcsBackend, VcsBackend, normalize_remote_path, validate_relative_path};
pub use http::{
    GitReviewService, VCS_COMMENTS_PATH, VCS_DELIVERIES_PATH, VCS_DIFF_PATH, VCS_GRANTS_PATH, VCS_HANDOFF_PATH,
    VCS_HEALTH_PATH, VCS_STACK_PATH, register_git_review_routes,
};
pub use parser::{hash_line_content, parse_unified_diff, synthesize_untracked_file_diff};
pub use types::{
    AnchorSide, AnchorStatus, BaseResolution, CommentAnchor, ConversationDelivery, DEFAULT_MAX_PATCH_BYTES,
    DEFAULT_MAX_PATCH_LINES, FileChangeStatus, FileDiff, GitReviewError, RepoStack, RepoTarget, ReviewComment,
    RevisionQuery, STACK_MAX, VcsBackendKind, VcsDiffHunk, VcsDiffLine, VcsDiffLineKind, VcsRevisionKind,
    WorkingSummary,
};
