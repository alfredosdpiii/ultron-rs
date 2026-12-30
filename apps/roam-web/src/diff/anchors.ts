import { hashLineContent } from "./patch.ts";
import type { CommentAnchor, ReviewComment } from "./types.ts";

export function remapAnchor(anchor: CommentAnchor, currentFileLines: readonly string[] | null): CommentAnchor {
	if (!currentFileLines || anchor.line < 1) {
		return { ...anchor, status: "outdated", remappedLine: null };
	}
	const exact = currentFileLines[anchor.line - 1];
	if (exact !== undefined && hashLineContent(exact) === anchor.lineHash) {
		return { ...anchor, status: "current", remappedLine: anchor.line };
	}
	const matches: number[] = [];
	for (let i = 0; i < currentFileLines.length; i++) {
		if (hashLineContent(currentFileLines[i] ?? "") === anchor.lineHash) {
			matches.push(i + 1);
		}
	}
	if (matches.length === 1) {
		return { ...anchor, status: "current", remappedLine: matches[0] ?? anchor.line };
	}
	return { ...anchor, status: "outdated", remappedLine: null };
}

export function buildHandoffIdempotencyKey(
	repoId: string,
	conversationId: string,
	commentIds: readonly string[],
): string {
	const sorted = [...new Set(commentIds)].sort();
	return `${repoId}::${conversationId}::${sorted.join(",")}`;
}

export function formatReviewSummary(comments: readonly ReviewComment[]): string {
	return comments
		.map((c) => {
			const line = c.anchor.remappedLine ?? c.anchor.line;
			return `- ${c.anchor.filePath}:${line} [${c.anchor.status} @ ${c.anchor.revisionId}]: ${c.body}`;
		})
		.join("\n");
}

export function countAnchorStatuses(comments: readonly ReviewComment[]): { readonly current: number; readonly outdated: number } {
	let current = 0;
	let outdated = 0;
	for (const c of comments) {
		if (c.anchor.status === "current") current += 1;
		else outdated += 1;
	}
	return { current, outdated };
}
