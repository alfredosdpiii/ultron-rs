export { buildHandoffIdempotencyKey, countAnchorStatuses, formatReviewSummary, remapAnchor } from "./anchors.ts";
export { DiffStackView } from "./DiffStackView.tsx";
export { classifyToken, detectLanguage, highlightLine, type HighlightToken, type HighlightTokenKind, type SupportedLanguage } from "./highlight.ts";
export { flattenFileDiff, hashLineContent, parseHunkHeader, parseUnifiedDiff } from "./patch.ts";
export type {
	AnchorSide,
	AnchorStatus,
	BaseResolution,
	CommentAnchor,
	ConversationDelivery,
	FileChangeStatus,
	FileDiff,
	FlattenedDiffRow,
	RepoStack,
	ReviewComment,
	RevisionEntry,
	VcsBackendKind,
	VcsDiffHunk,
	VcsDiffLine,
	VcsDiffLineKind,
	VcsRevisionKind,
	WorkingSummary,
} from "./types.ts";
export { computeDiffWindow, type DiffVirtualWindow, type DiffVirtualWindowInput } from "./virtualizer.ts";
