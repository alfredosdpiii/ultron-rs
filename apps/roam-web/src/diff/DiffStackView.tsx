import { type ReactNode, useCallback, useMemo, useRef, useState } from "react";
import { useMountEffect } from "../boot/hooks.ts";
import { buildHandoffIdempotencyKey, countAnchorStatuses } from "./anchors.ts";
import { detectLanguage, highlightLine, type HighlightTokenKind } from "./highlight.ts";
import { flattenFileDiff } from "./patch.ts";
import type {
	ConversationDelivery,
	FileDiff,
	FlattenedDiffRow,
	RepoStack,
	ReviewComment,
	VcsDiffLine,
} from "./types.ts";
import { computeDiffWindow } from "./virtualizer.ts";

const ROW_HEIGHT_PX = 24;
const VIEWPORT_HEIGHT_PX = 480;
const CARD_STYLE = { border: "1px solid rgba(148, 163, 184, 0.3)", borderRadius: "6px", padding: "8px" } as const;
const CARD_HEAD_STYLE = { display: "flex", justifyContent: "space-between", gap: "8px", fontSize: "12px" } as const;

const TOKEN_COLORS: Readonly<Record<HighlightTokenKind, string>> = {
	plain: "inherit",
	keyword: "#c678dd",
	string: "#98c379",
	comment: "#7f848e",
	number: "#d19a66",
	type: "#e5c07b",
};

interface DiffPerfSnapshot {
	readonly openDurationMs: number;
	readonly totalRows: number;
	readonly renderedRows: number;
	readonly filePath: string;
}

interface BootParams {
	readonly repo: string;
	readonly rev: string;
	readonly token: string;
	readonly conversationId: string;
	readonly remote: string;
}

declare global {
	interface Window {
		__ROAM_VCS_TOKEN__?: string;
		__ROAM_DIFF_PERF__?: DiffPerfSnapshot;
	}
}

function readBootParams(): BootParams {
	if (typeof window === "undefined") {
		return { repo: "", rev: "working", token: "", conversationId: "conv-default", remote: "" };
	}
	const params = new URLSearchParams(window.location.search);
	const stored =
		(typeof sessionStorage !== "undefined" ? sessionStorage.getItem("roam.bearer.token") : null) ??
		(typeof localStorage !== "undefined" ? localStorage.getItem("ultron.roam.token") : null) ??
		(typeof localStorage !== "undefined" ? localStorage.getItem("roam_bearer_token") : null) ??
		"";
	return {
		repo: params.get("repo") ?? "",
		rev: params.get("rev") ?? "working",
		token: params.get("token") ?? window.__ROAM_VCS_TOKEN__ ?? stored,
		conversationId: params.get("conversation") ?? "conv-default",
		remote: params.get("remote") ?? "",
	};
}

function buildAuthHeaders(token: string): Record<string, string> {
	return token
		? { "Content-Type": "application/json", Authorization: `Bearer ${token}` }
		: { "Content-Type": "application/json" };
}

function buildQuery(entries: Readonly<Record<string, string>>): string {
	const params = new URLSearchParams();
	for (const [k, v] of Object.entries(entries)) {
		if (v) params.set(k, v);
	}
	const qs = params.toString();
	return qs ? `?${qs}` : "";
}

async function fetchJsonOrThrow<T>(url: string, headers: Record<string, string>, label: string): Promise<T> {
	const res = await fetch(url, { headers });
	if (!res.ok) throw new Error(`${label} HTTP ${res.status}`);
	return (await res.json()) as T;
}

async function fetchReviewSnapshot(
	boot: BootParams,
	rev: string,
): Promise<{
	readonly stack: RepoStack;
	readonly files: readonly FileDiff[];
	readonly comments: readonly ReviewComment[];
}> {
	const headers = buildAuthHeaders(boot.token);
	const diffQs = buildQuery({ repo: boot.repo, rev });
	const [stack, diffData, commentsData] = await Promise.all([
		fetchJsonOrThrow<RepoStack>(`/_ultron-roam/vcs/stack${buildQuery({ repo: boot.repo, remote: boot.remote })}`, headers, "stack"),
		fetchJsonOrThrow<{ readonly files: readonly FileDiff[] }>(`/_ultron-roam/vcs/diff${diffQs}`, headers, "diff"),
		fetchJsonOrThrow<{ readonly comments: readonly ReviewComment[] }>(`/_ultron-roam/vcs/comments${diffQs}`, headers, "comments"),
	]);
	return { stack, files: diffData.files, comments: commentsData.comments };
}

function recordDiffOpenPerf(file: FileDiff, openStartMs: number, renderedRows: number, totalRows: number): void {
	if (typeof performance === "undefined") return;
	performance.mark("roam-diff-first-hunk");
	const duration = Math.max(0, performance.now() - openStartMs);
	if (performance.getEntriesByName("roam-diff-open-start").length > 0) {
		performance.measure("roam-diff-open", "roam-diff-open-start", "roam-diff-first-hunk");
	}
	if (typeof window !== "undefined") {
		window.__ROAM_DIFF_PERF__ = {
			openDurationMs: Number(duration.toFixed(2)),
			totalRows,
			renderedRows,
			filePath: file.path,
		};
	}
}

function HighlightedCode({ content, filePath }: { readonly content: string; readonly filePath: string }): ReactNode {
	const tokens = highlightLine(content, detectLanguage(filePath));
	let offset = 0;
	const keyed = tokens.map((tok) => {
		const start = offset;
		offset += tok.text.length;
		return { tok, key: `${tok.kind}-${start}` };
	});
	return (
		<span style={{ whiteSpace: "pre", fontFamily: "ui-monospace, SFMono-Regular, Menlo, monospace", fontSize: "12px" }}>
			{keyed.map(({ tok, key }) => (
				<span key={key} style={{ color: TOKEN_COLORS[tok.kind] }}>
					{tok.text}
				</span>
			))}
		</span>
	);
}

function DiffRowView({
	row,
	filePath,
	onSelectLine,
}: {
	readonly row: FlattenedDiffRow;
	readonly filePath: string;
	readonly onSelectLine: (line: VcsDiffLine) => void;
}): ReactNode {
	if (row.rowType === "hunk") {
		return (
			<div
				data-testid="vcs-hunk-header"
				style={{
					height: `${ROW_HEIGHT_PX}px`,
					lineHeight: `${ROW_HEIGHT_PX}px`,
					padding: "0 8px",
					background: "rgba(96, 165, 250, 0.14)",
					fontFamily: "ui-monospace, monospace",
					fontSize: "12px",
					overflow: "hidden",
					textOverflow: "ellipsis",
					whiteSpace: "nowrap",
				}}
			>
				{row.header}
			</div>
		);
	}
	const { line } = row;
	const lineNum = line.newLine ?? line.oldLine ?? 0;
	const bg =
		line.kind === "added"
			? "rgba(34, 197, 94, 0.14)"
			: line.kind === "removed"
				? "rgba(239, 68, 68, 0.14)"
				: "transparent";
	return (
		<div
			data-testid="vcs-diff-row"
			data-line-kind={line.kind}
			data-line-number={lineNum}
			style={{
				display: "flex",
				alignItems: "center",
				gap: "6px",
				height: `${ROW_HEIGHT_PX}px`,
				lineHeight: `${ROW_HEIGHT_PX}px`,
				padding: "0 6px",
				background: bg,
				overflow: "hidden",
			}}
		>
			<button
				type="button"
				data-testid="vcs-line-comment-btn"
				data-line-number={lineNum}
				aria-label={`Comment on line ${lineNum}`}
				onClick={() => onSelectLine(line)}
				style={{ minWidth: "24px", height: "20px", padding: "0 4px", fontSize: "11px", cursor: "pointer", flexShrink: 0 }}
			>
				+
			</button>
			<span style={{ width: "44px", textAlign: "right", opacity: 0.65, fontSize: "11px", flexShrink: 0 }}>
				{line.newLine ?? line.oldLine ?? ""}
			</span>
			<span style={{ width: "12px", flexShrink: 0, fontFamily: "ui-monospace, monospace" }}>
				{line.kind === "added" ? "+" : line.kind === "removed" ? "-" : " "}
			</span>
			<span style={{ overflow: "hidden", textOverflow: "ellipsis", whiteSpace: "nowrap" }}>
				<HighlightedCode content={line.content} filePath={filePath} />
			</span>
		</div>
	);
}

function StackNav(props: {
	readonly stack: RepoStack | null;
	readonly selectedRev: string;
	readonly onSelectRev: (rev: string) => void;
}): ReactNode {
	return (
		<nav aria-label="Revision stack" data-testid="vcs-stack-nav" style={{ display: "flex", flexWrap: "wrap", gap: "6px" }}>
			<button type="button" data-testid="vcs-rev-working" aria-pressed={props.selectedRev === "working"} onClick={() => props.onSelectRev("working")}>
				Working ({props.stack?.working.fileCount ?? 0})
			</button>
			<button type="button" data-testid="vcs-rev-staged" aria-pressed={props.selectedRev === "staged"} onClick={() => props.onSelectRev("staged")}>
				Staged ({props.stack?.staged.fileCount ?? 0})
			</button>
			{props.stack?.commits.map((c) => (
				<button key={c.id} type="button" data-testid={`vcs-rev-${c.short}`} aria-pressed={props.selectedRev === c.id} onClick={() => props.onSelectRev(c.id)}>
					{c.short} {c.title}
				</button>
			))}
		</nav>
	);
}

function CommentCard({ comment }: { readonly comment: ReviewComment }): ReactNode {
	const { anchor } = comment;
	const label = anchor.status === "current" ? "Current" : "Outdated";
	return (
		<article data-testid="vcs-comment-item" data-comment-id={comment.id} data-anchor-status={anchor.status} style={CARD_STYLE}>
			<div style={CARD_HEAD_STYLE}>
				<span>{anchor.filePath}:{anchor.remappedLine ?? anchor.line}</span>
				<span data-testid="vcs-anchor-badge" data-status={anchor.status}>{label}</span>
			</div>
			<p>{comment.body}</p>
		</article>
	);
}

function CommentsPanel(props: {
	readonly comments: readonly ReviewComment[];
	readonly delivery: ConversationDelivery | null;
	readonly onHandoff: () => void;
}): ReactNode {
	const counts = useMemo(() => countAnchorStatuses(props.comments), [props.comments]);
	return (
		<div data-testid="vcs-comments-panel" style={{ display: "flex", flexDirection: "column", gap: "6px" }}>
			<div style={{ display: "flex", flexWrap: "wrap", justifyContent: "space-between", alignItems: "center", gap: "8px" }}>
				<strong>
					Review Comments ({counts.current} current, {counts.outdated} outdated)
				</strong>
				<button type="button" data-testid="vcs-handoff-btn" disabled={props.comments.length === 0} onClick={props.onHandoff}>
					Send Review to Conversation
				</button>
			</div>
			{props.delivery ? (
				<div data-testid="vcs-handoff-status" data-delivery-id={props.delivery.deliveryId}>
					Delivered to {props.delivery.conversationId} ({props.delivery.duplicate ? "idempotent duplicate" : "sent"})
				</div>
			) : null}
			{props.comments.map((c) => (
				<CommentCard key={c.id} comment={c} />
			))}
		</div>
	);
}

function VirtualizedDiffBody({
	activeFile,
	scrollTop,
	onScrollTop,
	onSelectLine,
}: {
	readonly activeFile: FileDiff | null;
	readonly scrollTop: number;
	readonly onScrollTop: (y: number) => void;
	readonly onSelectLine: (line: VcsDiffLine) => void;
}): ReactNode {
	const flatRows = useMemo(() => (activeFile ? flattenFileDiff(activeFile) : []), [activeFile]);
	const win = useMemo(
		() => computeDiffWindow({ totalRows: flatRows.length, scrollTop, viewportHeight: VIEWPORT_HEIGHT_PX, rowHeight: ROW_HEIGHT_PX, overscan: 8 }),
		[flatRows.length, scrollTop],
	);
	const visibleRows = useMemo(() => flatRows.slice(win.startIndex, win.endIndex), [flatRows, win.endIndex, win.startIndex]);

	if (activeFile?.isBinary) {
		return <div data-testid="vcs-binary-banner">Binary file changed ({activeFile.totalBytes} bytes)</div>;
	}
	return (
		<div
			data-testid="vcs-diff-viewport"
			data-total-rows={flatRows.length}
			data-rendered-rows={visibleRows.length}
			onScroll={(e) => onScrollTop(e.currentTarget.scrollTop)}
			style={{
				height: `${VIEWPORT_HEIGHT_PX}px`,
				overflowY: "auto",
				border: "1px solid rgba(148, 163, 184, 0.3)",
				borderRadius: "6px",
				position: "relative",
			}}
		>
			<div style={{ height: `${win.totalHeightPx}px`, position: "relative" }}>
				<div style={{ transform: `translateY(${win.offsetTopPx}px)` }}>
					{visibleRows.map((row) => (
						<DiffRowView key={row.key} row={row} filePath={activeFile?.path ?? ""} onSelectLine={onSelectLine} />
					))}
				</div>
			</div>
		</div>
	);
}

export function DiffStackView(): ReactNode {
	const boot = useMemo(() => readBootParams(), []);
	const [stack, setStack] = useState<RepoStack | null>(null);
	const [selectedRev, setSelectedRev] = useState<string>(boot.rev);
	const [files, setFiles] = useState<readonly FileDiff[]>([]);
	const [selectedPath, setSelectedPath] = useState<string>("");
	const [comments, setComments] = useState<readonly ReviewComment[]>([]);
	const [draftTarget, setDraftTarget] = useState<VcsDiffLine | null>(null);
	const [draftBody, setDraftBody] = useState<string>("");
	const [delivery, setDelivery] = useState<ConversationDelivery | null>(null);
	const [error, setError] = useState<string | null>(null);
	const [scrollTop, setScrollTop] = useState<number>(0);
	const openStartRef = useRef<number>(0);

	const loadAll = useCallback(
		async (rev: string) => {
			setError(null);
			openStartRef.current = typeof performance !== "undefined" ? performance.now() : 0;
			if (typeof performance !== "undefined") performance.mark("roam-diff-open-start");
			try {
				const snap = await fetchReviewSnapshot(boot, rev);
				setStack(snap.stack);
				setFiles(snap.files);
				setComments(snap.comments);
				const nextPath = snap.files.some((f) => f.path === selectedPath) ? selectedPath : (snap.files[0]?.path ?? "");
				setSelectedPath(nextPath);
				setScrollTop(0);
				const firstFile = snap.files.find((f) => f.path === nextPath) ?? snap.files[0] ?? null;
				if (firstFile) {
					const total = flattenFileDiff(firstFile).length;
					const win = computeDiffWindow({ totalRows: total, scrollTop: 0, viewportHeight: VIEWPORT_HEIGHT_PX, rowHeight: ROW_HEIGHT_PX, overscan: 8 });
					requestAnimationFrame(() => recordDiffOpenPerf(firstFile, openStartRef.current, win.visibleCount, total));
				}
			} catch (err) {
				setError(err instanceof Error ? err.message : String(err));
			}
		},
		[boot, selectedPath],
	);

	useMountEffect(() => {
		void loadAll(boot.rev);
	});

	const selectRev = (rev: string): void => {
		setSelectedRev(rev);
		void loadAll(rev);
	};

	const activeFile = useMemo(() => files.find((f) => f.path === selectedPath) ?? files[0] ?? null, [files, selectedPath]);

	const submitComment = async (): Promise<void> => {
		if (!activeFile || !draftTarget || !draftBody.trim()) return;
		const res = await fetch("/_ultron-roam/vcs/comments", {
			method: "POST",
			headers: buildAuthHeaders(boot.token),
			body: JSON.stringify({
				repo: boot.repo || undefined,
				filePath: activeFile.path,
				line: draftTarget.newLine ?? draftTarget.oldLine ?? 1,
				side: draftTarget.newLine !== null ? "new" : "old",
				lineContent: draftTarget.content,
				revisionId: selectedRev,
				body: draftBody.trim(),
			}),
		});
		if (!res.ok) {
			setError(`create comment HTTP ${res.status}`);
			return;
		}
		const created = (await res.json()) as ReviewComment;
		setComments((prev) => [...prev, created]);
		setDraftBody("");
		setDraftTarget(null);
	};

	const handoffReview = async (): Promise<void> => {
		if (comments.length === 0) return;
		const ids = comments.map((c) => c.id);
		const res = await fetch("/_ultron-roam/vcs/comments/handoff", {
			method: "POST",
			headers: buildAuthHeaders(boot.token),
			body: JSON.stringify({
				repo: boot.repo || undefined,
				conversationId: boot.conversationId,
				commentIds: ids,
				idempotencyKey: buildHandoffIdempotencyKey(stack?.repoRoot ?? boot.repo, boot.conversationId, ids),
			}),
		});
		if (!res.ok) {
			setError(`handoff HTTP ${res.status}`);
			return;
		}
		setDelivery((await res.json()) as ConversationDelivery);
	};

	return (
		<section className="roam-card" data-testid="diff-stack-view" style={{ maxWidth: "100%", overflowX: "hidden", display: "flex", flexDirection: "column", gap: "12px" }}>
			<header style={{ display: "flex", flexWrap: "wrap", alignItems: "center", justifyContent: "space-between", gap: "8px" }}>
				<h1 className="roam-route-heading" tabIndex={-1} data-roam-route-heading="true" style={{ margin: 0, fontSize: "18px" }}>
					Git Changes Stack {stack?.branch ? `(${stack.branch})` : stack?.detachedHead ? "(detached HEAD)" : ""}
				</h1>
				<div style={{ display: "flex", flexWrap: "wrap", gap: "6px", alignItems: "center" }}>
					{stack?.remotePath ? <span data-testid="vcs-remote-badge">{stack.remotePath}</span> : null}
					{stack?.base.missing ? <span data-testid="vcs-missing-base-badge">Missing base</span> : null}
					{stack?.worktreeChanged ? <span data-testid="vcs-dirty-badge">Worktree changed</span> : null}
					<button type="button" data-testid="vcs-reload-btn" onClick={() => void loadAll(selectedRev)}>
						Reload
					</button>
				</div>
			</header>

			{error ? <div role="alert" data-testid="vcs-error" style={{ color: "#ef4444" }}>{error}</div> : null}

			<StackNav stack={stack} selectedRev={selectedRev} onSelectRev={selectRev} />

			<div style={{ display: "flex", flexWrap: "wrap", gap: "6px" }} data-testid="vcs-file-list">
				{files.map((file) => (
					<button
						key={file.path}
						type="button"
						data-testid="vcs-file-item"
						data-file-path={file.path}
						aria-pressed={activeFile?.path === file.path}
						onClick={() => {
							setSelectedPath(file.path);
							setScrollTop(0);
						}}
					>
						{file.oldPath ? `${file.oldPath} -> ${file.path}` : file.path} [{file.status}]
						{file.isBinary ? " [binary]" : ""}
						{file.isWhitespaceOnly ? " [ws]" : ""}
						{file.truncated ? " [truncated]" : ""}
					</button>
				))}
			</div>

			{activeFile?.truncated ? (
				<div data-testid="vcs-truncated-banner" style={{ color: "#f59e0b", fontSize: "13px" }}>
					{activeFile.truncationReason ?? "Patch truncated"}
				</div>
			) : null}

			<VirtualizedDiffBody activeFile={activeFile} scrollTop={scrollTop} onScrollTop={setScrollTop} onSelectLine={setDraftTarget} />

			{draftTarget && activeFile ? (
				<div data-testid="vcs-comment-composer" style={{ display: "flex", flexDirection: "column", gap: "6px" }}>
					<strong>
						Comment on {activeFile.path}:{draftTarget.newLine ?? draftTarget.oldLine ?? 1}
					</strong>
					<textarea data-testid="vcs-comment-input" rows={2} value={draftBody} onChange={(e) => setDraftBody(e.target.value)} placeholder="Write a review comment..." />
					<div style={{ display: "flex", gap: "8px" }}>
						<button type="button" data-testid="vcs-comment-submit" onClick={() => void submitComment()}>
							Add Comment
						</button>
						<button type="button" onClick={() => setDraftTarget(null)}>
							Cancel
						</button>
					</div>
				</div>
			) : null}

			<CommentsPanel comments={comments} delivery={delivery} onHandoff={() => void handoffReview()} />
		</section>
	);
}
