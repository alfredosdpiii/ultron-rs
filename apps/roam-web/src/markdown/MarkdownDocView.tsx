import { Button } from "@base-ui/react/button";
import { type CSSProperties, type ReactNode, useCallback, useMemo, useRef, useState } from "react";
import { useMountEffect } from "../boot/hooks.ts";
import { focusRouteHeading } from "../router/index.ts";
import { type ArticulatedOp, docText } from "./articulated.ts";
import { MarkdownCommentsSidebar } from "./MarkdownCommentsSidebar.tsx";
import { MarkdownHistoryDrawer } from "./MarkdownHistoryDrawer.tsx";
import { MarkdownPreview } from "./MarkdownPreview.tsx";
import {
	type DocumentRole,
	type MarkdownDocState,
	addInlineComment,
	applyLocalTextEdit,
	applyRemoteComment,
	applyRemoteHandoff,
	applyRemoteOp,
	createMarkdownDocState,
	handoffCommentToAgent,
	restoreRevision,
	setCompositionState,
	setDocumentRole,
	setFocusState,
	setOnlineState,
	upsertPeerPresence,
} from "./model.ts";
import { renderSafeMarkdownToNodes } from "./sanitizer.ts";
import { type MarkdownSyncMessage, type MarkdownSyncTransport, createBroadcastTransport } from "./transport.ts";

const DEFAULT_MARKDOWN = "# Architecture Notes\n\nCollaborate on this paragraph with humans and agents.\n";

const CONTAINER_STYLE: CSSProperties = {
	maxWidth: "100%",
	overflowX: "hidden",
	boxSizing: "border-box",
	display: "flex",
	flexDirection: "column",
	gap: "0.75rem",
};

const TOOLBAR_STYLE: CSSProperties = {
	display: "flex",
	flexWrap: "wrap",
	gap: "0.4rem",
	alignItems: "center",
	justifyContent: "space-between",
};

const SPLIT_STYLE: CSSProperties = {
	display: "grid",
	gridTemplateColumns: "repeat(auto-fit, minmax(260px, 1fr))",
	gap: "0.75rem",
	alignItems: "start",
};

const TEXTAREA_STYLE: CSSProperties = {
	width: "100%",
	minHeight: "220px",
	boxSizing: "border-box",
	fontFamily: "monospace",
	fontSize: "0.9rem",
	padding: "0.6rem",
	borderRadius: "6px",
	border: "1px solid var(--roam-border, #333)",
	background: "var(--roam-surface, #111)",
	color: "inherit",
};

const PILL_ROW_STYLE: CSSProperties = {
	display: "flex",
	flexWrap: "wrap",
	gap: "0.35rem",
	alignItems: "center",
};

const PILL_STYLE: CSSProperties = {
	padding: "0.15rem 0.5rem",
	borderRadius: "999px",
	fontSize: "0.8rem",
	border: "1px solid var(--roam-border, #444)",
};

declare global {
	interface Window {
		__roamMarkdownPerf?: {
			lastRemoteOpReceivedMs: number;
			remotePaintLatenciesMs: number[];
			lastOpId: string;
		};
		__roamMarkdownDebug?: {
			setDocumentText: (nextText: string) => void;
			getText: () => string;
			getRevisionCount: () => number;
		};
	}
}

function readQueryConfig(): { readonly docId: string; readonly clientId: string; readonly role: DocumentRole } {
	const params = new URLSearchParams(window.location.search);
	const docId = params.get("doc")?.trim() || "default-doc";
	const clientId = params.get("client")?.trim() || `client-${Math.random().toString(36).slice(2, 8)}`;
	const role: DocumentRole = params.get("role")?.trim() === "readonly" ? "readonly" : "editor";
	return { docId, clientId, role };
}

function recordRemotePaint(sentAtMs: number, receivedAt: number, opId: string): void {
	requestAnimationFrame(() => {
		const paintMs = Math.max(0, Date.now() - sentAtMs);
		if (typeof performance !== "undefined") {
			performance.mark("roam-md-remote-paint");
		}
		if (window.__roamMarkdownPerf) {
			window.__roamMarkdownPerf.lastRemoteOpReceivedMs = receivedAt;
			window.__roamMarkdownPerf.lastOpId = opId;
			window.__roamMarkdownPerf.remotePaintLatenciesMs.push(paintMs);
		}
	});
}

function handleInboundSyncMessage(
	cur: MarkdownDocState,
	msg: MarkdownSyncMessage,
	tx: MarkdownSyncTransport,
): MarkdownDocState | null {
	if (msg.kind === "op") {
		const now = Date.now();
		recordRemotePaint(msg.sentAtMs, now, msg.op.opId);
		return applyRemoteOp(cur, msg.op, now, msg.restoredFromRev);
	}
	if (msg.kind === "sync_request") {
		const missing = cur.doc.appliedOps.filter((op) => !msg.knownOpIds.includes(op.opId));
		tx.send({
			kind: "sync_response",
			from: cur.clientId,
			ops: missing,
			comments: cur.comments,
			handoffMessages: cur.handoffMessages,
		});
		return null;
	}
	if (msg.kind === "sync_response") {
		let next = cur;
		for (const op of msg.ops) next = applyRemoteOp(next, op);
		for (const comment of msg.comments) next = applyRemoteComment(next, comment);
		for (const handoff of msg.handoffMessages) next = applyRemoteHandoff(next, handoff);
		return next;
	}
	if (msg.kind === "comment") return applyRemoteComment(cur, msg.comment);
	if (msg.kind === "handoff") return applyRemoteHandoff(cur, msg.message);
	return upsertPeerPresence(cur, msg.peer);
}

export function MarkdownDocView(): ReactNode {
	const config = useMemo(() => readQueryConfig(), []);
	const [docState, setDocState] = useState<MarkdownDocState>(() =>
		createMarkdownDocState({
			docId: config.docId,
			title: "Versioned Markdown Document",
			initialText: DEFAULT_MARKDOWN,
			clientId: config.clientId,
			clientName: config.clientId,
			role: config.role,
		}),
	);
	const [commentBody, setCommentBody] = useState("");
	const [selectionRange, setSelectionRange] = useState<{ from: number; to: number }>({ from: 0, to: 0 });
	const [historyOpen, setHistoryOpen] = useState(false);
	const [compareRev, setCompareRev] = useState<number>(1);
	const [statusNote, setStatusNote] = useState("");

	const stateRef = useRef(docState);
	stateRef.current = docState;
	const transportRef = useRef<MarkdownSyncTransport | null>(null);
	const textareaRef = useRef<HTMLTextAreaElement | null>(null);

	const commitState = useCallback((next: MarkdownDocState) => {
		stateRef.current = next;
		setDocState(next);
	}, []);

	const broadcastOps = useCallback((ops: readonly ArticulatedOp[], restoredFromRev?: number) => {
		const tx = transportRef.current;
		if (!tx || ops.length === 0) return;
		const now = Date.now();
		for (const op of ops) {
			tx.send({ kind: "op", from: stateRef.current.clientId, op, sentAtMs: now, restoredFromRev });
		}
	}, []);

	const handleTextChange = useCallback(
		(nextText: string) => {
			if (typeof performance !== "undefined") performance.mark("roam-md-local-edit");
			const result = applyLocalTextEdit(stateRef.current, nextText);
			if (result.blocked) {
				setStatusNote("Document is read-only; local edits are blocked.");
				return;
			}
			commitState(result.state);
			broadcastOps(result.outboundOps);
		},
		[broadcastOps, commitState],
	);

	useMountEffect(() => {
		focusRouteHeading();
		window.__roamMarkdownPerf = { lastRemoteOpReceivedMs: 0, remotePaintLatenciesMs: [], lastOpId: "" };
		window.__roamMarkdownDebug = {
			setDocumentText: (nextText: string) => handleTextChange(nextText),
			getText: () => docText(stateRef.current.doc),
			getRevisionCount: () => stateRef.current.revisions.length,
		};

		const tx = createBroadcastTransport(config.docId, config.clientId);
		transportRef.current = tx;
		const unsub = tx.onMessage((msg) => {
			const next = handleInboundSyncMessage(stateRef.current, msg, tx);
			if (next) commitState(next);
		});

		tx.send({ kind: "sync_request", from: config.clientId, knownOpIds: Array.from(stateRef.current.doc.knownOpIds) });
		tx.send({
			kind: "presence",
			from: config.clientId,
			peer: {
				clientId: config.clientId,
				name: config.clientId,
				actorKind: "human",
				role: config.role,
				cursorUtf16: 0,
				selectionEndUtf16: 0,
				updatedAtMs: Date.now(),
			},
		});

		return () => {
			unsub();
			tx.close();
			transportRef.current = null;
			delete window.__roamMarkdownDebug;
		};
	});

	const currentText = docText(docState.doc);
	const previewNodes = useMemo(() => renderSafeMarkdownToNodes(currentText), [currentText]);

	const handleSelectionSync = useCallback(() => {
		const el = textareaRef.current;
		if (!el) return;
		const from = el.selectionStart ?? 0;
		const to = el.selectionEnd ?? from;
		setSelectionRange({ from, to });
		transportRef.current?.send({
			kind: "presence",
			from: stateRef.current.clientId,
			peer: {
				clientId: stateRef.current.clientId,
				name: stateRef.current.clientName,
				actorKind: "human",
				role: stateRef.current.role,
				cursorUtf16: from,
				selectionEndUtf16: to,
				updatedAtMs: Date.now(),
			},
		});
	}, []);

	const handleToggleOnline = useCallback(() => {
		const tx = transportRef.current;
		if (stateRef.current.online) {
			tx?.disconnect();
			commitState(setOnlineState(stateRef.current, false).state);
			setStatusNote("Offline mode: local edits are buffered.");
			return;
		}
		tx?.reconnect();
		const res = setOnlineState(stateRef.current, true);
		commitState(res.state);
		broadcastOps(res.flushedOps);
		tx?.send({ kind: "sync_request", from: res.state.clientId, knownOpIds: Array.from(res.state.doc.knownOpIds) });
		setStatusNote("Reconnected and synchronized.");
	}, [broadcastOps, commitState]);

	const handleToggleRole = useCallback(() => {
		const nextRole: DocumentRole = stateRef.current.role === "editor" ? "readonly" : "editor";
		commitState(setDocumentRole(stateRef.current, nextRole));
	}, [commitState]);

	const handleAddComment = useCallback(() => {
		const trimmed = commentBody.trim();
		const textLen = docText(stateRef.current.doc).length;
		const from = selectionRange.to > selectionRange.from ? selectionRange.from : 0;
		const to = selectionRange.to > selectionRange.from ? selectionRange.to : Math.min(textLen, 24);
		if (!trimmed || to <= from) return;
		const id = `c-${stateRef.current.clientId}-${Date.now()}-${stateRef.current.comments.length + 1}`;
		const res = addInlineComment(stateRef.current, { id, fromUtf16: from, toUtf16: to, body: trimmed });
		if (!res.comment) return;
		commitState(res.state);
		setCommentBody("");
		transportRef.current?.send({ kind: "comment", from: res.state.clientId, comment: res.comment });
	}, [commentBody, commitState, selectionRange]);

	const handleHandoff = useCallback(
		(commentId: string) => {
			const res = handoffCommentToAgent(stateRef.current, commentId);
			if (!res.message) return;
			commitState(res.state);
			if (res.created) transportRef.current?.send({ kind: "handoff", from: res.state.clientId, message: res.message });
		},
		[commitState],
	);

	const handleRestore = useCallback(
		(rev: number) => {
			const res = restoreRevision(stateRef.current, rev);
			if (res.blocked) return;
			commitState(res.state);
			broadcastOps(res.outboundOps, rev);
		},
		[broadcastOps, commitState],
	);

	return (
		<section className="roam-card" style={CONTAINER_STYLE} data-testid="markdown-doc-view" data-doc-id={docState.docId}>
			<div style={TOOLBAR_STYLE}>
				<h1 className="roam-route-heading" tabIndex={-1} data-roam-route-heading="true">
					{docState.title}
				</h1>
				<div style={PILL_ROW_STYLE}>
					<span style={PILL_STYLE} data-testid="markdown-role-badge">
						{docState.role === "readonly" ? "Read-Only" : "Editor"}
					</span>
					<span style={PILL_STYLE} data-testid="markdown-rev-badge">
						r{docState.revisions.length}
					</span>
					<span style={PILL_STYLE} data-testid="markdown-online-badge">
						{docState.online ? "Online" : `Offline (${docState.offlineQueue.length} queued)`}
					</span>
					<Button className="roam-btn" data-testid="markdown-toggle-online-btn" onClick={handleToggleOnline}>
						{docState.online ? "Go Offline" : "Reconnect"}
					</Button>
					<Button className="roam-btn" data-testid="markdown-toggle-role-btn" onClick={handleToggleRole}>
						{docState.role === "readonly" ? "Enable Edit" : "Read-Only"}
					</Button>
					<Button className="roam-btn" data-testid="markdown-history-btn" onClick={() => setHistoryOpen((v) => !v)}>
						{historyOpen ? "Hide History" : `History (${docState.revisions.length})`}
					</Button>
				</div>
			</div>

			<div style={PILL_ROW_STYLE} data-testid="markdown-presence-bar">
				<span style={PILL_STYLE} data-testid="presence-self">
					You: {docState.clientName} ({selectionRange.from})
				</span>
				{Object.values(docState.presence).map((peer) => (
					<span key={peer.clientId} style={PILL_STYLE} data-testid={`presence-peer-${peer.clientId}`}>
						{peer.name} ({peer.actorKind}, cursor {peer.cursorUtf16})
					</span>
				))}
			</div>

			{statusNote ? <p data-testid="markdown-status-note">{statusNote}</p> : null}

			<div style={SPLIT_STYLE}>
				<div>
					<h2>Editor</h2>
					<textarea
						ref={textareaRef}
						style={TEXTAREA_STYLE}
						data-testid="markdown-editor"
						value={currentText}
						readOnly={docState.role === "readonly"}
						onChange={(e) => handleTextChange(e.target.value)}
						onSelect={handleSelectionSync}
						onKeyUp={handleSelectionSync}
						onClick={handleSelectionSync}
						onFocus={() => setDocState((s) => setFocusState(s, true))}
						onBlur={() => setDocState((s) => setFocusState(s, false))}
						onCompositionStart={() => setDocState((s) => setCompositionState(s, true))}
						onCompositionEnd={() => setDocState((s) => setCompositionState(s, false))}
					/>
				</div>
				<MarkdownPreview nodes={previewNodes} />
			</div>

			{historyOpen ? (
				<MarkdownHistoryDrawer
					revisions={docState.revisions}
					currentText={currentText}
					compareRev={compareRev}
					role={docState.role}
					onCompare={setCompareRev}
					onRestore={handleRestore}
				/>
			) : null}

			<MarkdownCommentsSidebar
				comments={docState.comments}
				handoffMessages={docState.handoffMessages}
				commentBody={commentBody}
				onCommentBodyChange={setCommentBody}
				onAddComment={handleAddComment}
				onHandoff={handleHandoff}
			/>
		</section>
	);
}
