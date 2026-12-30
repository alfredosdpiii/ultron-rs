export type VcsBackendKind = "git";
export type VcsRevisionKind = "commit" | "staged" | "working";
export type FileChangeStatus = "added" | "modified" | "deleted" | "renamed" | "copied" | "untracked" | "type_changed";
export type VcsDiffLineKind = "context" | "added" | "removed";
export type AnchorSide = "old" | "new";
export type AnchorStatus = "current" | "outdated";

export interface RevisionEntry {
	readonly id: string;
	readonly short: string;
	readonly kind: VcsRevisionKind;
	readonly title: string;
	readonly author: string;
	readonly timestampMs: number;
	readonly isMerge: boolean;
	readonly parents: readonly string[];
}

export interface BaseResolution {
	readonly requested: string | null;
	readonly resolvedRef: string | null;
	readonly mergeBaseOid: string | null;
	readonly missing: boolean;
	readonly warning: string | null;
}

export interface WorkingSummary {
	readonly fileCount: number;
	readonly hasChanges: boolean;
}

export interface RepoStack {
	readonly backend: VcsBackendKind;
	readonly repoRoot: string;
	readonly remotePath: string | null;
	readonly branch: string;
	readonly headOid: string | null;
	readonly unbornHead: boolean;
	readonly detachedHead: boolean;
	readonly hasMergeCommits: boolean;
	readonly worktreeChanged: boolean;
	readonly worktreeFingerprint: string;
	readonly base: BaseResolution;
	readonly commits: readonly RevisionEntry[];
	readonly cut: boolean;
	readonly staged: WorkingSummary;
	readonly working: WorkingSummary;
}

export interface VcsDiffLine {
	readonly oldLine: number | null;
	readonly newLine: number | null;
	readonly kind: VcsDiffLineKind;
	readonly content: string;
	readonly lineHash: string;
}

export interface VcsDiffHunk {
	readonly header: string;
	readonly oldStart: number;
	readonly oldCount: number;
	readonly newStart: number;
	readonly newCount: number;
	readonly lines: readonly VcsDiffLine[];
}

export interface FileDiff {
	readonly path: string;
	readonly oldPath: string | null;
	readonly status: FileChangeStatus;
	readonly isBinary: boolean;
	readonly isWhitespaceOnly: boolean;
	readonly truncated: boolean;
	readonly truncationReason: string | null;
	readonly totalBytes: number;
	readonly totalLines: number;
	readonly hunks: readonly VcsDiffHunk[];
	readonly revisionId: string;
}

export interface CommentAnchor {
	readonly filePath: string;
	readonly line: number;
	readonly side: AnchorSide;
	readonly lineHash: string;
	readonly revisionId: string;
	readonly status: AnchorStatus;
	readonly remappedLine?: number | null;
}

export interface ReviewComment {
	readonly id: string;
	readonly repoId: string;
	readonly authorId: string;
	readonly body: string;
	readonly anchor: CommentAnchor;
	readonly createdAtMs: number;
	readonly updatedAtMs: number;
	readonly deliveredToConversation?: string | null;
}

export interface ConversationDelivery {
	readonly deliveryId: string;
	readonly conversationId: string;
	readonly commentIds: readonly string[];
	readonly idempotencyKey: string;
	readonly payload: string;
	readonly deliveredAtMs: number;
	readonly duplicate: boolean;
}

export type FlattenedDiffRow =
	| {
			readonly rowType: "hunk";
			readonly key: string;
			readonly hunkIndex: number;
			readonly header: string;
	  }
	| {
			readonly rowType: "line";
			readonly key: string;
			readonly hunkIndex: number;
			readonly line: VcsDiffLine;
	  };
